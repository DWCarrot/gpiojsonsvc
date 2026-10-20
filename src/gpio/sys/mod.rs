//! Private concrete libgpiod owners. No backend traits or shared FFI objects.
use super::compiled::Options;
use super::*;
use libgpiod_sys as ffi;
use std::ffi::CString;
use std::io;
use std::os::fd::AsRawFd;
use std::os::fd::RawFd;
use std::ptr::NonNull;

fn errno(op: &'static str) -> GPIOError {
    GPIOError::io(op, io::Error::last_os_error())
}
fn status(code: i32, op: &'static str) -> GPIOResult<()> {
    if code < 0 { Err(errno(op)) } else { Ok(()) }
}
fn string(s: &str) -> GPIOResult<CString> {
    CString::new(s).map_err(|_| GPIOError::new(GPIOErrorKind::InvalidArgument, "NUL in string"))
}
macro_rules! owner {
    ($name:ident,$raw:ident,$free:ident) => {
        #[derive(Debug)]
        pub(super) struct $name(NonNull<ffi::$raw>);
        // SAFETY: this wrapper uniquely owns the C object. libgpiod permits
        // sequential access from different threads; it is deliberately !Sync.
        unsafe impl Send for $name {}
        impl Drop for $name {
            fn drop(&mut self) {
                unsafe { ffi::$free(self.0.as_ptr()) }
            }
        }
        impl $name {
            fn take(ptr: *mut ffi::$raw, op: &'static str) -> GPIOResult<Self> {
                NonNull::new(ptr).map(Self).ok_or_else(|| errno(op))
            }
        }
    };
}
owner!(Chip, gpiod_chip, gpiod_chip_close);
owner!(Info, gpiod_line_info, gpiod_line_info_free);
owner!(Settings, gpiod_line_settings, gpiod_line_settings_free);
owner!(Config, gpiod_line_config, gpiod_line_config_free);
owner!(
    RequestConfig,
    gpiod_request_config,
    gpiod_request_config_free
);
owner!(Request, gpiod_line_request, gpiod_line_request_release);
owner!(
    Buffer,
    gpiod_edge_event_buffer,
    gpiod_edge_event_buffer_free
);
impl Chip {
    pub fn open(path: &str) -> GPIOResult<Self> {
        let path = string(path)?;
        Self::take(unsafe { ffi::gpiod_chip_open(path.as_ptr()) }, "open chip")
    }
    pub fn info(&self, name: &str, offset: u32) -> GPIOResult<PinInfo> {
        let info = Info::take(
            unsafe { ffi::gpiod_chip_get_line_info(self.0.as_ptr(), offset) },
            "inspect line",
        )?;
        let p = info.0.as_ptr();
        unsafe {
            let consumer = ffi::gpiod_line_info_get_consumer(p);
            let direction = match ffi::gpiod_line_info_get_direction(p) {
                ffi::gpiod_line_direction_GPIOD_LINE_DIRECTION_INPUT => Direction::Input,
                ffi::gpiod_line_direction_GPIOD_LINE_DIRECTION_OUTPUT => Direction::Output,
                _ => return Err(GPIOError::new(GPIOErrorKind::Internal, "line direction")),
            };
            Ok(PinInfo {
                name: name.to_owned(),
                direction,
                used: ffi::gpiod_line_info_is_used(p),
                consumer: if consumer.is_null() {
                    None
                } else {
                    Some(
                        std::ffi::CStr::from_ptr(consumer)
                            .to_string_lossy()
                            .into_owned(),
                    )
                },
                active_low: ffi::gpiod_line_info_is_active_low(p),
                bias: match ffi::gpiod_line_info_get_bias(p) {
                    ffi::gpiod_line_bias_GPIOD_LINE_BIAS_DISABLED => Some(Bias::Disabled),
                    ffi::gpiod_line_bias_GPIOD_LINE_BIAS_PULL_UP => Some(Bias::PullUp),
                    ffi::gpiod_line_bias_GPIOD_LINE_BIAS_PULL_DOWN => Some(Bias::PullDown),
                    _ => None,
                },
                drive: Some(match ffi::gpiod_line_info_get_drive(p) {
                    ffi::gpiod_line_drive_GPIOD_LINE_DRIVE_OPEN_DRAIN => Drive::OpenDrain,
                    ffi::gpiod_line_drive_GPIOD_LINE_DRIVE_OPEN_SOURCE => Drive::OpenSource,
                    _ => Drive::PushPull,
                }),
                edge: match ffi::gpiod_line_info_get_edge_detection(p) {
                    ffi::gpiod_line_edge_GPIOD_LINE_EDGE_RISING => Some(EdgeDetection::Rising),
                    ffi::gpiod_line_edge_GPIOD_LINE_EDGE_FALLING => Some(EdgeDetection::Falling),
                    ffi::gpiod_line_edge_GPIOD_LINE_EDGE_BOTH => Some(EdgeDetection::Both),
                    _ => None,
                },
            })
        }
    }
    pub fn check_offset(&self, offset: u32) -> GPIOResult<()> {
        let info = unsafe { ffi::gpiod_chip_get_info(self.0.as_ptr()) };
        if info.is_null() {
            return Err(errno("chip info"));
        }
        let count = unsafe { ffi::gpiod_chip_info_get_num_lines(info) };
        unsafe { ffi::gpiod_chip_info_free(info) };
        if offset as usize >= count {
            Err(GPIOError::new(GPIOErrorKind::MissingLine, "line bounds"))
        } else {
            Ok(())
        }
    }
    pub fn request(&self, consumer: &str, lines: &[(u32, Options)]) -> GPIOResult<Request> {
        let config = Config::take(unsafe { ffi::gpiod_line_config_new() }, "new line config")?;
        for &(offset, options) in lines {
            self.check_offset(offset)?;
            let settings =
                Settings::take(unsafe { ffi::gpiod_line_settings_new() }, "new settings")?;
            let p = settings.0.as_ptr();
            unsafe {
                ffi::gpiod_line_settings_set_active_low(p, options.active_low());
                match options {
                    Options::Input(o) => {
                        status(
                            ffi::gpiod_line_settings_set_direction(
                                p,
                                ffi::gpiod_line_direction_GPIOD_LINE_DIRECTION_INPUT,
                            ),
                            "input direction",
                        )?;
                        let bias = match o.bias.unwrap_or(Bias::AsIs) {
                            Bias::AsIs => ffi::gpiod_line_bias_GPIOD_LINE_BIAS_AS_IS,
                            Bias::Disabled => ffi::gpiod_line_bias_GPIOD_LINE_BIAS_DISABLED,
                            Bias::PullUp => ffi::gpiod_line_bias_GPIOD_LINE_BIAS_PULL_UP,
                            Bias::PullDown => ffi::gpiod_line_bias_GPIOD_LINE_BIAS_PULL_DOWN,
                        };
                        status(ffi::gpiod_line_settings_set_bias(p, bias), "bias")?;
                        let edge = match o.edge {
                            None => ffi::gpiod_line_edge_GPIOD_LINE_EDGE_NONE,
                            Some(EdgeDetection::Rising) => {
                                ffi::gpiod_line_edge_GPIOD_LINE_EDGE_RISING
                            }
                            Some(EdgeDetection::Falling) => {
                                ffi::gpiod_line_edge_GPIOD_LINE_EDGE_FALLING
                            }
                            Some(EdgeDetection::Both) => ffi::gpiod_line_edge_GPIOD_LINE_EDGE_BOTH,
                        };
                        status(ffi::gpiod_line_settings_set_edge_detection(p, edge), "edge")?;
                        status(
                            ffi::gpiod_line_settings_set_event_clock(
                                p,
                                ffi::gpiod_line_clock_GPIOD_LINE_CLOCK_MONOTONIC,
                            ),
                            "clock",
                        )?;
                    }
                    Options::Output(o) => {
                        status(
                            ffi::gpiod_line_settings_set_direction(
                                p,
                                ffi::gpiod_line_direction_GPIOD_LINE_DIRECTION_OUTPUT,
                            ),
                            "output direction",
                        )?;
                        let drive = match o.drive.unwrap_or(Drive::PushPull) {
                            Drive::PushPull => ffi::gpiod_line_drive_GPIOD_LINE_DRIVE_PUSH_PULL,
                            Drive::OpenDrain => ffi::gpiod_line_drive_GPIOD_LINE_DRIVE_OPEN_DRAIN,
                            Drive::OpenSource => ffi::gpiod_line_drive_GPIOD_LINE_DRIVE_OPEN_SOURCE,
                        };
                        status(ffi::gpiod_line_settings_set_drive(p, drive), "drive")?;
                        if let Some(value) = o.initial {
                            status(
                                ffi::gpiod_line_settings_set_output_value(p, to_raw(value)),
                                "initial value",
                            )?;
                        }
                    }
                }
                status(
                    ffi::gpiod_line_config_add_line_settings(config.0.as_ptr(), &offset, 1, p),
                    "configure line",
                )?;
            }
        }
        let config_request = RequestConfig::take(
            unsafe { ffi::gpiod_request_config_new() },
            "new request config",
        )?;
        let consumer = string(consumer)?;
        unsafe {
            ffi::gpiod_request_config_set_consumer(config_request.0.as_ptr(), consumer.as_ptr())
        };
        Request::take(
            unsafe {
                ffi::gpiod_chip_request_lines(
                    self.0.as_ptr(),
                    config_request.0.as_ptr(),
                    config.0.as_ptr(),
                )
            },
            "request lines",
        )
    }
}
fn to_raw(v: PinValue) -> i32 {
    match v {
        PinValue::Inactive => 0,
        PinValue::Active => 1,
    }
}
impl AsRawFd for Request {
    fn as_raw_fd(&self) -> RawFd {
        unsafe { ffi::gpiod_line_request_get_fd(self.0.as_ptr()) }
    }
}
impl Request {
    pub fn get(&self, offsets: &[u32]) -> GPIOResult<Vec<PinValue>> {
        let mut values = vec![0; offsets.len()];
        status(
            unsafe {
                ffi::gpiod_line_request_get_values_subset(
                    self.0.as_ptr(),
                    offsets.len(),
                    offsets.as_ptr(),
                    values.as_mut_ptr(),
                )
            },
            "get values",
        )?;
        values
            .into_iter()
            .map(|v| match v {
                0 => Ok(PinValue::Inactive),
                1 => Ok(PinValue::Active),
                _ => Err(GPIOError::new(GPIOErrorKind::Internal, "invalid FFI value")),
            })
            .collect()
    }
    pub fn set(&self, offsets: &[u32], values: &[PinValue]) -> GPIOResult<()> {
        let raw: Vec<_> = values.iter().copied().map(to_raw).collect();
        status(
            unsafe {
                ffi::gpiod_line_request_set_values_subset(
                    self.0.as_ptr(),
                    offsets.len(),
                    offsets.as_ptr(),
                    raw.as_ptr(),
                )
            },
            "set values",
        )
    }
    pub fn nonblocking(&self) -> GPIOResult<()> {
        use nix::fcntl::FcntlArg;
        use nix::fcntl::OFlag;
        use nix::fcntl::fcntl;
        let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(self.as_raw_fd()) };
        let flags =
            fcntl(fd, FcntlArg::F_GETFL).map_err(|e| GPIOError::io("get fd flags", e.into()))?;
        fcntl(
            fd,
            FcntlArg::F_SETFL(OFlag::from_bits_retain(flags) | OFlag::O_NONBLOCK),
        )
        .map_err(|e| GPIOError::io("nonblocking fd", e.into()))?;
        Ok(())
    }
    pub fn read(&self, buffer: &mut Buffer, limit: usize) -> io::Result<Vec<(u32, EdgeKind, u64)>> {
        let count = unsafe {
            ffi::gpiod_line_request_read_edge_events(
                self.0.as_ptr(),
                buffer.0.as_ptr(),
                limit.min(16),
            )
        };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "GPIO event request ended",
            ));
        }
        let mut result = Vec::new();
        for i in 0..count {
            let p = unsafe { ffi::gpiod_edge_event_buffer_get_event(buffer.0.as_ptr(), i as _) };
            if p.is_null() {
                return Err(io::Error::last_os_error());
            }
            unsafe {
                result.push((
                    ffi::gpiod_edge_event_get_line_offset(p),
                    match ffi::gpiod_edge_event_get_event_type(p) {
                        ffi::gpiod_edge_event_type_GPIOD_EDGE_EVENT_RISING_EDGE => EdgeKind::Rising,
                        _ => EdgeKind::Falling,
                    },
                    ffi::gpiod_edge_event_get_timestamp_ns(p),
                ));
            }
        }
        Ok(result)
    }
}
impl Buffer {
    pub fn new() -> GPIOResult<Self> {
        Self::take(
            unsafe { ffi::gpiod_edge_event_buffer_new(16) },
            "new edge buffer",
        )
    }
}
