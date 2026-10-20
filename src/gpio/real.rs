//! Production GPIO: one group owns all live libgpiod requests.
use super::batch;
use super::batch::GetPlan;
use super::batch::InitPlan;
use super::batch::SetPlan;
use super::compiled::*;
use super::sys;
use super::*;
use crate::config::GPIODPinSpec;
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
pin_type!(RealPin);
pub type RealInitOperation<A> = InitPlan<RealPin, A>;
pub type RealGetOperation<A> = GetPlan<RealPin, A>;
pub type RealSetOperation<A> = SetPlan<RealPin, A>;
#[derive(Clone, Debug)]
pub struct RealDevice {
    catalog: Arc<Catalog>,
}
enum Request {
    Plain(sys::Request),
    Edges(AsyncFd<sys::Request>),
}
impl Request {
    fn inner(&self) -> &sys::Request {
        match self {
            Self::Plain(r) => r,
            Self::Edges(r) => r.get_ref(),
        }
    }
}
pub struct RealGroup {
    layout: Arc<Layout>,
    requests: Vec<Request>,
    buffer: sys::Buffer,
    cursor: usize,
    pending_error: Option<GPIOError>,
    disabled: bool,
}
impl RealDevice {
    pub fn new(pins: &BTreeMap<String, GPIODPinSpec>) -> GPIOResult<Self> {
        Ok(Self {
            catalog: Catalog::new(pins)?,
        })
    }
}
impl GPIODevice for RealDevice {
    type Pin = RealPin;
    type Group = RealGroup;
    type Init<A> = RealInitOperation<A>;
    fn new_init_op<A>(&self) -> Self::Init<A> {
        InitPlan::new(self.catalog.clone())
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
                    sys::Chip::open(&loc.device).map_err(|e| e.pin(&name))?,
                );
            }
            let chip = &chips[&loc.device];
            chip.check_offset(loc.offset).map_err(|e| e.pin(&name))?;
            let info = match infos.entry(loc.clone()) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(e) => {
                    e.insert(chip.info(&name, loc.offset).map_err(|e| e.pin(&name))?)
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
    ) -> GPIOResult<RealGroup>
    where
        F: FnMut(RealPin, A),
    {
        if consumer.contains('\0') {
            return Err(GPIOError::new(GPIOErrorKind::InvalidArgument, "consumer"));
        }
        let (layout, attachments) = op.finish(&self.catalog)?;
        let mut requests = Vec::new();
        let buffer = sys::Buffer::new()?;
        for (index, device) in layout.devices.iter().enumerate() {
            let entries: Vec<_> = layout.entries.iter().filter(|e| e.chip == index).collect();
            let name = &entries[0].name;
            let chip = sys::Chip::open(device).map_err(|e| e.pin(name))?;
            let lines: Vec<_> = entries
                .iter()
                .map(|e| (e.location.offset, e.options))
                .collect();
            let request = chip.request(consumer, &lines).map_err(|e| e.pin(name))?;
            if entries.iter().any(|e| e.options.edge().is_some()) {
                tokio::runtime::Handle::try_current().map_err(|_| {
                    GPIOError::new(GPIOErrorKind::RuntimeUnavailable, "event runtime")
                })?;
                request.nonblocking()?;
                requests.push(Request::Edges(
                    AsyncFd::with_interest(request, Interest::READABLE)
                        .map_err(|e| GPIOError::io("register events", e))?,
                ));
            } else {
                requests.push(Request::Plain(request));
            }
        }
        let group = RealGroup {
            layout,
            requests,
            buffer,
            cursor: 0,
            pending_error: None,
            disabled: false,
        };
        for (slot, a) in attachments.into_iter().enumerate() {
            on_pin(RealPin::from_identity(group.layout.id, slot), a);
        }
        Ok(group)
    }
}
impl GPIOGroup for RealGroup {
    type Pin = RealPin;
    type Get<A> = RealGetOperation<A>;
    type Set<A> = RealSetOperation<A>;
    fn pin(&self, name: &str) -> GPIOResult<RealPin> {
        self.layout.pin(name)
    }
    fn new_get_op<A>(&self) -> Self::Get<A> {
        GetPlan::new(self.layout.clone())
    }
    fn new_set_op<A>(&self) -> Self::Set<A> {
        SetPlan::new(self.layout.clone())
    }
    fn get(&self, pin: &RealPin) -> GPIOResult<PinValue> {
        let mut op = self.new_get_op();
        op.put(pin, ())?;
        let mut value = PinValue::Inactive;
        self.get_batch(op, |r, ()| {
            if let Ok(v) = r {
                value = v
            }
        })?;
        Ok(value)
    }
    fn set(&self, pin: &RealPin, value: PinValue) -> GPIOResult<()> {
        let mut op = self.new_set_op();
        op.put(pin, value, ())?;
        self.set_batch(op, |_, ()| {})
    }
    fn get_batch<A, F>(&self, op: Self::Get<A>, callback: F) -> GPIOResult<()>
    where
        F: FnMut(GPIOResult<PinValue>, A),
    {
        batch::get(
            &self.layout,
            op,
            |chip, slots| {
                let offsets: Vec<_> = slots
                    .iter()
                    .map(|&s| self.layout.entries[s].location.offset)
                    .collect();
                self.requests[chip].inner().get(&offsets)
            },
            callback,
        )
    }
    fn set_batch<A, F>(&self, op: Self::Set<A>, callback: F) -> GPIOResult<()>
    where
        F: FnMut(GPIOResult<()>, A),
    {
        batch::set(
            &self.layout,
            op,
            |chip, writes| {
                let offsets: Vec<_> = writes
                    .iter()
                    .map(|&(s, _)| self.layout.entries[s].location.offset)
                    .collect();
                let values: Vec<_> = writes.iter().map(|&(_, v)| v).collect();
                self.requests[chip].inner().set(&offsets, &values)
            },
            callback,
        )
    }
    fn poll_events(
        &mut self,
        cx: &mut Context<'_>,
        limit: usize,
    ) -> Poll<GPIOResult<Vec<EdgeEvent<RealPin>>>> {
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
        let n = self.requests.len();
        let mut retry = false;
        for turn in 0..n {
            let chip = (self.cursor + turn) % n;
            let Request::Edges(fd) = &mut self.requests[chip] else {
                continue;
            };
            // One bounded read per chip per turn. Cached readiness is retained
            // until a real WouldBlock, including when this batch fills.
            let result = match fd.poll_read_ready_mut(cx) {
                Poll::Pending => continue,
                Poll::Ready(Err(e)) => Err(e),
                Poll::Ready(Ok(mut guard)) => match guard.try_io(|fd| {
                    fd.get_ref()
                        .read(&mut self.buffer, (limit - events.len()).min(16))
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
                Ok(raw) => {
                    for (offset, kind, timestamp_ns) in raw {
                        let slot = self
                            .layout
                            .entries
                            .iter()
                            .position(|e| e.chip == chip && e.location.offset == offset);
                        let Some(slot) = slot else {
                            self.pending_error =
                                Some(GPIOError::new(GPIOErrorKind::Internal, "event offset"));
                            break;
                        };
                        events.push(EdgeEvent {
                            pin: RealPin::from_identity(self.layout.id, slot),
                            kind,
                            timestamp_ns,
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
