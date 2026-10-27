//! Production GPIO: one group owns all live libgpiod requests.
mod operation;
mod pin;
pub mod wrapper;
use crate::gpio::offset_map::PinOffsetMap;
pub use operation::SysGPIOGetOperation;
pub use operation::SysGPIOInitOperation;
pub use operation::SysGPIOSetOperation;
use pin::PinInner;
pub use pin::SysGPIOPin;

use self::wrapper as sys;
use self::wrapper::ffi;
use crate::config::GPIODPinSpec;
use crate::gpio::Bias;
use crate::gpio::Direction;
use crate::gpio::Drive;
use crate::gpio::EdgeDetection;
use crate::gpio::EdgeEvent;
use crate::gpio::EdgeKind;
use crate::gpio::GPIODevice;
use crate::gpio::GPIOError;
use crate::gpio::GPIOErrorKind;
use crate::gpio::GPIOGroup;
use crate::gpio::GPIOResult;
use crate::gpio::PinInfo;
use crate::gpio::PinValue;
use crate::gpio::compiled::Catalog;
use crate::gpio::compiled::Options;
use crate::gpio::compiled::next_id;
use std::collections::BTreeMap;
use std::ffi::CString;
use std::io;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

fn cstring(value: &str) -> GPIOResult<CString> {
    CString::new(value).map_err(|_| GPIOError::new(GPIOErrorKind::InvalidArgument, "NUL in string"))
}

fn open_chip(path: &str) -> GPIOResult<sys::Chip> {
    sys::Chip::open(&cstring(path)?)
}

fn check_offset(chip: &sys::Chip, offset: u32) -> GPIOResult<()> {
    if offset as usize >= chip.info()?.num_lines() {
        Err(GPIOError::new(GPIOErrorKind::MissingLine, "line bounds"))
    } else {
        Ok(())
    }
}

fn pin_info(name: &str, info: &sys::LineInfo) -> GPIOResult<PinInfo> {
    let direction = match info.direction() {
        ffi::gpiod_line_direction_GPIOD_LINE_DIRECTION_INPUT => Direction::Input,
        ffi::gpiod_line_direction_GPIOD_LINE_DIRECTION_OUTPUT => Direction::Output,
        _ => return Err(GPIOError::new(GPIOErrorKind::Internal, "line direction")),
    };
    Ok(PinInfo {
        name: name.to_owned(),
        direction,
        used: info.is_used(),
        consumer: info.consumer().map(|s| s.to_string_lossy().into_owned()),
        active_low: info.is_active_low(),
        bias: match info.bias() {
            ffi::gpiod_line_bias_GPIOD_LINE_BIAS_DISABLED => Some(Bias::Disabled),
            ffi::gpiod_line_bias_GPIOD_LINE_BIAS_PULL_UP => Some(Bias::PullUp),
            ffi::gpiod_line_bias_GPIOD_LINE_BIAS_PULL_DOWN => Some(Bias::PullDown),
            _ => None,
        },
        drive: Some(match info.drive() {
            ffi::gpiod_line_drive_GPIOD_LINE_DRIVE_OPEN_DRAIN => Drive::OpenDrain,
            ffi::gpiod_line_drive_GPIOD_LINE_DRIVE_OPEN_SOURCE => Drive::OpenSource,
            _ => Drive::PushPull,
        }),
        edge: match info.edge_detection() {
            ffi::gpiod_line_edge_GPIOD_LINE_EDGE_RISING => Some(EdgeDetection::Rising),
            ffi::gpiod_line_edge_GPIOD_LINE_EDGE_FALLING => Some(EdgeDetection::Falling),
            ffi::gpiod_line_edge_GPIOD_LINE_EDGE_BOTH => Some(EdgeDetection::Both),
            _ => None,
        },
    })
}

fn line_settings(options: Options) -> GPIOResult<sys::LineSettings> {
    let mut settings = sys::LineSettings::new()?;
    settings.set_active_low(options.active_low());
    match options {
        Options::Input(o) => {
            settings.set_direction(ffi::gpiod_line_direction_GPIOD_LINE_DIRECTION_INPUT)?;
            settings.set_bias(match o.bias.unwrap_or(Bias::AsIs) {
                Bias::AsIs => ffi::gpiod_line_bias_GPIOD_LINE_BIAS_AS_IS,
                Bias::Disabled => ffi::gpiod_line_bias_GPIOD_LINE_BIAS_DISABLED,
                Bias::PullUp => ffi::gpiod_line_bias_GPIOD_LINE_BIAS_PULL_UP,
                Bias::PullDown => ffi::gpiod_line_bias_GPIOD_LINE_BIAS_PULL_DOWN,
            })?;
            settings.set_edge_detection(match o.edge {
                None => ffi::gpiod_line_edge_GPIOD_LINE_EDGE_NONE,
                Some(EdgeDetection::Rising) => ffi::gpiod_line_edge_GPIOD_LINE_EDGE_RISING,
                Some(EdgeDetection::Falling) => ffi::gpiod_line_edge_GPIOD_LINE_EDGE_FALLING,
                Some(EdgeDetection::Both) => ffi::gpiod_line_edge_GPIOD_LINE_EDGE_BOTH,
            })?;
            settings.set_event_clock(ffi::gpiod_line_clock_GPIOD_LINE_CLOCK_MONOTONIC)?;
        }
        Options::Output(o) => {
            settings.set_direction(ffi::gpiod_line_direction_GPIOD_LINE_DIRECTION_OUTPUT)?;
            settings.set_drive(match o.drive.unwrap_or(Drive::PushPull) {
                Drive::PushPull => ffi::gpiod_line_drive_GPIOD_LINE_DRIVE_PUSH_PULL,
                Drive::OpenDrain => ffi::gpiod_line_drive_GPIOD_LINE_DRIVE_OPEN_DRAIN,
                Drive::OpenSource => ffi::gpiod_line_drive_GPIOD_LINE_DRIVE_OPEN_SOURCE,
            })?;
            if let Some(value) = o.initial {
                settings.set_output_value(operation::encode(value))?;
            }
        }
    }
    Ok(settings)
}

fn make_nonblocking(request: &sys::LineRequest) -> GPIOResult<()> {
    use nix::fcntl::FcntlArg;
    use nix::fcntl::OFlag;
    use nix::fcntl::fcntl;
    let flags =
        fcntl(request, FcntlArg::F_GETFL).map_err(|e| GPIOError::io("get fd flags", e.into()))?;
    fcntl(
        request,
        FcntlArg::F_SETFL(OFlag::from_bits_retain(flags) | OFlag::O_NONBLOCK),
    )
    .map_err(|e| GPIOError::io("nonblocking fd", e.into()))?;
    Ok(())
}

#[derive(Clone, Debug)]
pub struct SysGPIODevice {
    catalog: Arc<Catalog>,
}

enum Request {
    Plain(sys::LineRequest),
    Edges(AsyncFd<sys::LineRequest>),
}

impl Request {
    fn inner(&self) -> &sys::LineRequest {
        match self {
            Self::Plain(r) => r,
            Self::Edges(r) => r.get_ref(),
        }
    }
}

struct ChipInner {
    request: Request,
    event_buffer: Option<sys::EdgeEventBuffer>,
    pins: PinOffsetMap<Arc<PinInner>>,
}

pub struct SysGPIOGroup {
    id: u64,
    chips: Vec<ChipInner>,
    cursor: usize,
    pending_error: Option<GPIOError>,
    disabled: bool,
}

impl SysGPIODevice {
    pub fn new(pins: &BTreeMap<String, GPIODPinSpec>) -> GPIOResult<Self> {
        Ok(Self {
            catalog: Catalog::new(pins)?,
        })
    }
}

impl GPIODevice for SysGPIODevice {
    type Pin = SysGPIOPin;
    type Group = SysGPIOGroup;
    type Init<A> = SysGPIOInitOperation<A>;

    fn new_init_op<A>(&self) -> Self::Init<A> {
        SysGPIOInitOperation::new(self.catalog.clone())
    }

    fn validate_mappings(&self) -> GPIOResult<()> {
        let names: Vec<_> = self.catalog.pins.keys().map(String::as_str).collect();
        self.inspect(&names).map(|_| ())
    }

    fn inspect(&self, names: &[&str]) -> GPIOResult<Vec<PinInfo>> {
        let selected = self.catalog.selected(names)?;
        let mut chips = BTreeMap::new();
        let mut infos = BTreeMap::new();
        let mut result = Vec::new();
        for (name, loc) in selected {
            if !chips.contains_key(&loc.device) {
                chips.insert(
                    loc.device.clone(),
                    open_chip(&loc.device).map_err(|e| e.pin(&name))?,
                );
            }
            let chip = &chips[&loc.device];
            check_offset(chip, loc.offset).map_err(|e| e.pin(&name))?;
            let info = match infos.entry(loc.clone()) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(e) => {
                    let info = chip.line_info(loc.offset).map_err(|e| e.pin(&name))?;
                    e.insert(pin_info(&name, &info).map_err(|e| e.pin(&name))?)
                }
            };
            let mut info = info.clone();
            info.name = name;
            result.push(info);
        }
        Ok(result)
    }

    fn create<A, F>(
        &self,
        op: Self::Init<A>,
        consumer: &str,
        mut on_pin: F,
    ) -> GPIOResult<SysGPIOGroup>
    where
        F: FnMut(SysGPIOPin, A),
    {
        let consumer = cstring(consumer)?;
        let init_chips = op.finish(&self.catalog)?;
        let id = next_id()?;
        let mut chips = Vec::new();
        let mut callbacks = Vec::new();
        let mut config_request = sys::RequestConfig::new()?;
        config_request.set_consumer(&consumer);
        for (slot, init) in init_chips.into_iter().enumerate() {
            let name = &init.lines[0].name;
            let chip = open_chip(&init.device).map_err(|e| e.pin(name))?;
            let mut config_lines = sys::LineConfig::new()?;
            for entry in &init.lines {
                check_offset(&chip, entry.offset).map_err(|e| e.pin(&entry.name))?;
                let settings = line_settings(entry.options).map_err(|e| e.pin(&entry.name))?;
                config_lines
                    .add_line_settings(&[entry.offset], &settings)
                    .map_err(|e| e.pin(&entry.name))?;
            }
            let request = chip
                .request_lines(&config_request, &config_lines)
                .map_err(|e| e.pin(name))?;
            let has_edges = init.lines.iter().any(|e| e.options.edge().is_some());
            let request = if has_edges {
                tokio::runtime::Handle::try_current().map_err(|_| {
                    GPIOError::new(GPIOErrorKind::RuntimeUnavailable, "event runtime")
                })?;
                make_nonblocking(&request)?;
                Request::Edges(
                    AsyncFd::with_interest(request, Interest::READABLE)
                        .map_err(|e| GPIOError::io("register events", e))?,
                )
            } else {
                Request::Plain(request)
            };
            let mut pins = PinOffsetMap::default();
            for entry in init.lines {
                let inner = Arc::new(PinInner {
                    name: entry.name,
                    direction: entry.options.direction(),
                });
                callbacks.push((
                    SysGPIOPin {
                        slot,
                        offset: entry.offset,
                        inner: Arc::downgrade(&inner),
                    },
                    entry.attach,
                ));
                pins.insert(entry.offset, inner);
            }
            chips.push(ChipInner {
                request,
                pins,
                event_buffer: if has_edges {
                    Some(sys::EdgeEventBuffer::new(16)?)
                } else {
                    None
                },
            });
        }
        let group = SysGPIOGroup {
            id,
            chips,
            cursor: 0,
            pending_error: None,
            disabled: false,
        };
        for (pin, attach) in callbacks {
            on_pin(pin, attach);
        }
        Ok(group)
    }
}

impl GPIOGroup for SysGPIOGroup {
    type Pin = SysGPIOPin;

    type Get<A> = SysGPIOGetOperation<A>;

    type Set<A> = SysGPIOSetOperation<A>;

    fn pin(&self, name: &str) -> GPIOResult<SysGPIOPin> {
        for (slot, chip) in self.chips.iter().enumerate() {
            for (offset, inner) in chip.pins.iter() {
                if inner.name == name {
                    return Ok(SysGPIOPin {
                        slot,
                        offset,
                        inner: Arc::downgrade(inner),
                    });
                }
            }
        }
        Err(GPIOError::new(GPIOErrorKind::UnknownPin, "lookup").pin(name))
    }

    fn new_get_op<A>(&self) -> Self::Get<A> {
        SysGPIOGetOperation::new(self.id, self.chips.len())
    }

    fn new_set_op<A>(&self) -> Self::Set<A> {
        SysGPIOSetOperation::new(self.id, self.chips.len())
    }

    fn get(&self, pin: &SysGPIOPin) -> GPIOResult<PinValue> {
        self.check_pin(pin, Direction::Input)?;
        let mut values = [ffi::gpiod_line_value_GPIOD_LINE_VALUE_ERROR];
        self.chips[pin.slot]
            .request
            .inner()
            .get_values_subset(&[pin.offset], &mut values)?;
        operation::decode(values[0])
    }

    fn set(&self, pin: &SysGPIOPin, value: PinValue) -> GPIOResult<()> {
        self.check_pin(pin, Direction::Output)?;
        self.chips[pin.slot]
            .request
            .inner()
            .set_values_subset(&[pin.offset], &[operation::encode(value)])
    }

    fn get_batch<A, F>(&self, op: Self::Get<A>, callback: F) -> GPIOResult<()>
    where
        F: FnMut(GPIOResult<PinValue>, A),
    {
        operation::get(
            self.id,
            op,
            |chip, offsets, values| {
                self.chips[chip]
                    .request
                    .inner()
                    .get_values_subset(offsets, values)
            },
            callback,
        )
    }

    fn set_batch<A, F>(&self, op: Self::Set<A>, callback: F) -> GPIOResult<()>
    where
        F: FnMut(GPIOResult<()>, A),
    {
        operation::set(
            self.id,
            op,
            |chip, offsets, values| {
                self.chips[chip]
                    .request
                    .inner()
                    .set_values_subset(offsets, values)
            },
            callback,
        )
    }

    fn poll_events(
        &mut self,
        cx: &mut Context<'_>,
        limit: usize,
    ) -> Poll<GPIOResult<Vec<EdgeEvent<SysGPIOPin>>>> {
        if limit == 0 {
            return Poll::Ready(Err(GPIOError::new(
                GPIOErrorKind::InvalidArgument,
                "event limit",
            )));
        }
        if self.disabled {
            return Poll::Pending;
        }
        if let Some(error) = self.pending_error.take() {
            self.disabled = true;
            return Poll::Ready(Err(error));
        }
        let mut events = Vec::new();
        let n = self.chips.len();
        let mut retry = false;
        for turn in 0..n {
            let chip = (self.cursor + turn) % n;
            let ChipInner {
                request,
                event_buffer,
                pins,
            } = &mut self.chips[chip];
            let Request::Edges(fd) = request else {
                continue;
            };
            let buffer = event_buffer.as_mut().expect("edge request has a buffer");
            // One bounded read per chip per turn. Cached readiness is retained
            // until a real WouldBlock, including when this batch fills.
            let result = match fd.poll_read_ready_mut(cx) {
                Poll::Pending => continue,
                Poll::Ready(Err(e)) => Err(e),
                Poll::Ready(Ok(mut guard)) => match guard.try_io(|fd| {
                    fd.get_ref()
                        .read_edge_events(buffer, (limit - events.len()).min(16))
                }) {
                    Err(_) => {
                        // Re-register after clearing stale readiness; a race may
                        // make it ready again, in which case schedule another turn.
                        match fd.poll_read_ready_mut(cx) {
                            Poll::Pending => {}
                            Poll::Ready(Ok(_)) => retry = true,
                            Poll::Ready(Err(error)) => {
                                self.pending_error = Some(GPIOError::io("poll events", error));
                                break;
                            }
                        }
                        continue;
                    }
                    Ok(result) => result,
                },
            };
            match result {
                Ok(0) => {
                    self.pending_error = Some(GPIOError::io(
                        "read events",
                        io::Error::new(io::ErrorKind::UnexpectedEof, "GPIO event request ended"),
                    ));
                }
                Ok(count) => {
                    for raw in buffer.iter().take(count) {
                        let offset = raw.line_offset();
                        let kind = match raw.event_type() {
                            ffi::gpiod_edge_event_type_GPIOD_EDGE_EVENT_RISING_EDGE => {
                                EdgeKind::Rising
                            }
                            ffi::gpiod_edge_event_type_GPIOD_EDGE_EVENT_FALLING_EDGE => {
                                EdgeKind::Falling
                            }
                            _ => {
                                self.pending_error =
                                    Some(GPIOError::new(GPIOErrorKind::Internal, "event kind"));
                                break;
                            }
                        };
                        let Some(inner) = pins.get(offset) else {
                            self.pending_error =
                                Some(GPIOError::new(GPIOErrorKind::Internal, "event offset"));
                            break;
                        };
                        events.push(EdgeEvent {
                            pin: SysGPIOPin {
                                slot: chip,
                                offset,
                                inner: Arc::downgrade(inner),
                            },
                            kind,
                            timestamp_ns: raw.timestamp_ns(),
                        });
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    retry = true;
                }
                Err(e) => {
                    self.pending_error = Some(GPIOError::io("read events", e));
                }
            }
            if self.pending_error.is_some() || events.len() >= limit {
                self.cursor = (chip + 1) % n;
                break;
            }
        }
        if !events.is_empty() {
            return Poll::Ready(Ok(events));
        }
        if let Some(error) = self.pending_error.take() {
            self.disabled = true;
            return Poll::Ready(Err(error));
        }
        self.cursor = (self.cursor + 1) % n;
        if retry {
            cx.waker().wake_by_ref();
        }
        Poll::Pending
    }
}

impl SysGPIOGroup {
    fn check_pin(&self, pin: &SysGPIOPin, direction: Direction) -> GPIOResult<()> {
        let inner = self
            .chips
            .get(pin.slot)
            .and_then(|chip| chip.pins.get(pin.offset))
            .filter(|inner| std::sync::Weak::ptr_eq(&Arc::downgrade(inner), &pin.inner))
            .ok_or_else(|| GPIOError::new(GPIOErrorKind::WrongGroup, "pin"))?;
        if inner.direction != direction {
            let kind = if direction == Direction::Input {
                GPIOErrorKind::NotReadable
            } else {
                GPIOErrorKind::NotWritable
            };
            return Err(GPIOError::new(kind, "pin").pin(&inner.name));
        }
        Ok(())
    }
}
