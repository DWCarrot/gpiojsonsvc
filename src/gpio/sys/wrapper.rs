//! Libgpiod object methods, RAII ownership, and error conversion.
//! High-level GPIO values, options, metadata and event records belong to the parent sys module.

use crate::gpio::GPIOError;
use crate::gpio::GPIOErrorKind;
use crate::gpio::GPIOResult;
pub use libgpiod_sys as ffi;
use std::ffi::CStr;
use std::io;
use std::iter::FusedIterator;
use std::marker::PhantomData;
use std::ops::Range;
use std::os::fd::AsFd;
use std::os::fd::AsRawFd;
use std::os::fd::BorrowedFd;
use std::os::fd::RawFd;
use std::ptr::NonNull;

fn errno(op: &'static str) -> GPIOError {
    GPIOError::io(op, io::Error::last_os_error())
}

fn status(code: i32, op: &'static str) -> GPIOResult<()> {
    if code < 0 { Err(errno(op)) } else { Ok(()) }
}

macro_rules! owner {
    ($name:ident,$raw:ident,$free:ident) => {
        #[derive(Debug)]
        pub struct $name(NonNull<ffi::$raw>);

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

owner!(ChipInfo, gpiod_chip_info, gpiod_chip_info_free);

owner!(LineInfo, gpiod_line_info, gpiod_line_info_free);

owner!(LineSettings, gpiod_line_settings, gpiod_line_settings_free);

owner!(LineConfig, gpiod_line_config, gpiod_line_config_free);

owner!(
    RequestConfig,
    gpiod_request_config,
    gpiod_request_config_free
);

owner!(LineRequest, gpiod_line_request, gpiod_line_request_release);

owner!(
    EdgeEventBuffer,
    gpiod_edge_event_buffer,
    gpiod_edge_event_buffer_free
);

impl Chip {
    pub fn open(path: &CStr) -> GPIOResult<Self> {
        Self::take(unsafe { ffi::gpiod_chip_open(path.as_ptr()) }, "open chip")
    }

    pub fn info(&self) -> GPIOResult<ChipInfo> {
        ChipInfo::take(
            unsafe { ffi::gpiod_chip_get_info(self.0.as_ptr()) },
            "chip info",
        )
    }

    pub fn line_info(&self, offset: u32) -> GPIOResult<LineInfo> {
        LineInfo::take(
            unsafe { ffi::gpiod_chip_get_line_info(self.0.as_ptr(), offset) },
            "inspect line",
        )
    }

    pub fn request_lines(
        &self,
        request: &RequestConfig,
        lines: &LineConfig,
    ) -> GPIOResult<LineRequest> {
        LineRequest::take(
            unsafe {
                ffi::gpiod_chip_request_lines(self.0.as_ptr(), request.0.as_ptr(), lines.0.as_ptr())
            },
            "request lines",
        )
    }
}

impl ChipInfo {
    pub fn num_lines(&self) -> usize {
        unsafe { ffi::gpiod_chip_info_get_num_lines(self.0.as_ptr()) }
    }
}

impl LineInfo {
    pub fn direction(&self) -> ffi::gpiod_line_direction {
        unsafe { ffi::gpiod_line_info_get_direction(self.0.as_ptr()) }
    }

    pub fn is_used(&self) -> bool {
        unsafe { ffi::gpiod_line_info_is_used(self.0.as_ptr()) }
    }

    pub fn consumer(&self) -> Option<&CStr> {
        let ptr = unsafe { ffi::gpiod_line_info_get_consumer(self.0.as_ptr()) };
        // SAFETY: the C string, when present, is owned by this line-info object.
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { CStr::from_ptr(ptr) })
        }
    }

    pub fn is_active_low(&self) -> bool {
        unsafe { ffi::gpiod_line_info_is_active_low(self.0.as_ptr()) }
    }

    pub fn bias(&self) -> ffi::gpiod_line_bias {
        unsafe { ffi::gpiod_line_info_get_bias(self.0.as_ptr()) }
    }

    pub fn drive(&self) -> ffi::gpiod_line_drive {
        unsafe { ffi::gpiod_line_info_get_drive(self.0.as_ptr()) }
    }

    pub fn edge_detection(&self) -> ffi::gpiod_line_edge {
        unsafe { ffi::gpiod_line_info_get_edge_detection(self.0.as_ptr()) }
    }
}

impl LineSettings {
    pub fn new() -> GPIOResult<Self> {
        Self::take(unsafe { ffi::gpiod_line_settings_new() }, "new settings")
    }

    pub fn set_active_low(&mut self, value: bool) {
        unsafe { ffi::gpiod_line_settings_set_active_low(self.0.as_ptr(), value) }
    }

    pub fn set_direction(&mut self, value: ffi::gpiod_line_direction) -> GPIOResult<()> {
        status(
            unsafe { ffi::gpiod_line_settings_set_direction(self.0.as_ptr(), value) },
            "direction",
        )
    }

    pub fn set_bias(&mut self, value: ffi::gpiod_line_bias) -> GPIOResult<()> {
        status(
            unsafe { ffi::gpiod_line_settings_set_bias(self.0.as_ptr(), value) },
            "bias",
        )
    }

    pub fn set_drive(&mut self, value: ffi::gpiod_line_drive) -> GPIOResult<()> {
        status(
            unsafe { ffi::gpiod_line_settings_set_drive(self.0.as_ptr(), value) },
            "drive",
        )
    }

    pub fn set_edge_detection(&mut self, value: ffi::gpiod_line_edge) -> GPIOResult<()> {
        status(
            unsafe { ffi::gpiod_line_settings_set_edge_detection(self.0.as_ptr(), value) },
            "edge",
        )
    }

    pub fn set_event_clock(&mut self, value: ffi::gpiod_line_clock) -> GPIOResult<()> {
        status(
            unsafe { ffi::gpiod_line_settings_set_event_clock(self.0.as_ptr(), value) },
            "clock",
        )
    }

    pub fn set_output_value(&mut self, value: ffi::gpiod_line_value) -> GPIOResult<()> {
        status(
            unsafe { ffi::gpiod_line_settings_set_output_value(self.0.as_ptr(), value) },
            "initial value",
        )
    }
}

impl LineConfig {
    pub fn new() -> GPIOResult<Self> {
        Self::take(unsafe { ffi::gpiod_line_config_new() }, "new line config")
    }

    pub fn add_line_settings(
        &mut self,
        offsets: &[u32],
        settings: &LineSettings,
    ) -> GPIOResult<()> {
        status(
            unsafe {
                ffi::gpiod_line_config_add_line_settings(
                    self.0.as_ptr(),
                    offsets.as_ptr(),
                    offsets.len(),
                    settings.0.as_ptr(),
                )
            },
            "configure line",
        )
    }
}

impl RequestConfig {
    pub fn new() -> GPIOResult<Self> {
        Self::take(
            unsafe { ffi::gpiod_request_config_new() },
            "new request config",
        )
    }

    pub fn set_consumer(&mut self, consumer: &CStr) {
        unsafe { ffi::gpiod_request_config_set_consumer(self.0.as_ptr(), consumer.as_ptr()) }
    }
}

impl AsRawFd for LineRequest {
    fn as_raw_fd(&self) -> RawFd {
        unsafe { ffi::gpiod_line_request_get_fd(self.0.as_ptr()) }
    }
}

impl AsFd for LineRequest {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the returned borrow cannot outlive this owning request.
        unsafe { BorrowedFd::borrow_raw(self.as_raw_fd()) }
    }
}

impl LineRequest {
    pub fn get_values_subset(
        &self,
        offsets: &[u32],
        values: &mut [ffi::gpiod_line_value],
    ) -> GPIOResult<()> {
        // Slice validation is required for a safe wrapper around the raw pointers.
        if offsets.len() != values.len() {
            return Err(GPIOError::new(
                GPIOErrorKind::InvalidArgument,
                "get buffer length",
            ));
        }
        if offsets.is_empty() {
            return Ok(());
        }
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
        )
    }

    pub fn set_values_subset(
        &self,
        offsets: &[u32],
        values: &[ffi::gpiod_line_value],
    ) -> GPIOResult<()> {
        if offsets.len() != values.len() {
            return Err(GPIOError::new(
                GPIOErrorKind::InvalidArgument,
                "set buffer length",
            ));
        }
        if offsets.is_empty() {
            return Ok(());
        }
        status(
            unsafe {
                ffi::gpiod_line_request_set_values_subset(
                    self.0.as_ptr(),
                    offsets.len(),
                    offsets.as_ptr(),
                    values.as_ptr(),
                )
            },
            "set values",
        )
    }

    pub fn read_edge_events(
        &self,
        buffer: &mut EdgeEventBuffer,
        limit: usize,
    ) -> io::Result<usize> {
        if limit == 0 || limit > buffer.capacity() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "event buffer limit",
            ));
        }
        let count = unsafe {
            ffi::gpiod_line_request_read_edge_events(self.0.as_ptr(), buffer.0.as_ptr(), limit)
        };
        if count < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(count as usize)
        }
    }
}

impl EdgeEventBuffer {
    pub fn new(capacity: usize) -> GPIOResult<Self> {
        Self::take(
            unsafe { ffi::gpiod_edge_event_buffer_new(capacity) },
            "new edge buffer",
        )
    }

    pub fn capacity(&self) -> usize {
        unsafe { ffi::gpiod_edge_event_buffer_get_capacity(self.0.as_ptr()) }
    }

    /// Number of events populated by the most recent read.
    pub fn len(&self) -> usize {
        unsafe { ffi::gpiod_edge_event_buffer_get_num_events(self.0.as_ptr()) }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Iterate over the populated records, borrowing this buffer without copying.
    /// Errors from retrieving a record are returned as iterator items.
    ///
    /// Records remain tied to the buffer, even after the iterator is dropped:
    ///
    /// ```compile_fail
    /// use gpiojsonsvc::gpio::sys::wrapper::EdgeEventBuffer;
    /// let buffer = EdgeEventBuffer::new(16).unwrap();
    /// let event = buffer.iter().next();
    /// drop(buffer);
    /// drop(event); // The event may still borrow buffer.
    /// ```
    pub fn iter(&self) -> EdgeEventIter<'_> {
        EdgeEventIter {
            buffer: self,
            indices: 0..self.len(),
        }
    }

    pub fn event(&self, index: usize) -> GPIOResult<EdgeEvent<'_>> {
        if index >= self.len() {
            return Err(GPIOError::new(
                GPIOErrorKind::InvalidArgument,
                "event buffer index",
            ));
        }
        let ptr = NonNull::new(unsafe {
            ffi::gpiod_edge_event_buffer_get_event(self.0.as_ptr(), index as _)
        })
        .ok_or_else(|| errno("buffer event"))?;
        Ok(EdgeEvent {
            ptr,
            _buffer: PhantomData,
        })
    }
}

/// A borrowed, allocation-free iterator over the populated edge-event buffer.
pub struct EdgeEventIter<'a> {
    buffer: &'a EdgeEventBuffer,
    indices: Range<usize>,
}

impl<'a> Iterator for EdgeEventIter<'a> {
    type Item = EdgeEvent<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let index = self.indices.next()?;
        // assume index is valid because the range is bounded by the buffer length
        let ptr = NonNull::new(unsafe {
            ffi::gpiod_edge_event_buffer_get_event(self.buffer.0.as_ptr(), index as _)
        })?;
        Some(EdgeEvent {
            ptr,
            _buffer: PhantomData,
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.indices.size_hint()
    }
}

impl DoubleEndedIterator for EdgeEventIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        let index = self.indices.next_back()?;
        // assume index is valid because the range is bounded by the buffer length
        let ptr = NonNull::new(unsafe {
            ffi::gpiod_edge_event_buffer_get_event(self.buffer.0.as_ptr(), index as _)
        })?;
        Some(EdgeEvent {
            ptr,
            _buffer: PhantomData,
        })
    }
}

impl ExactSizeIterator for EdgeEventIter<'_> {}

impl FusedIterator for EdgeEventIter<'_> {}

impl<'a> IntoIterator for &'a EdgeEventBuffer {
    type Item = EdgeEvent<'a>;

    type IntoIter = EdgeEventIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// A record borrowed from EdgeEventBuffer; it cannot survive the next mutable buffer read.
pub struct EdgeEvent<'a> {
    ptr: NonNull<ffi::gpiod_edge_event>,
    _buffer: PhantomData<&'a EdgeEventBuffer>,
}

impl EdgeEvent<'_> {
    pub fn line_offset(&self) -> u32 {
        unsafe { ffi::gpiod_edge_event_get_line_offset(self.ptr.as_ptr()) }
    }

    pub fn event_type(&self) -> ffi::gpiod_edge_event_type {
        unsafe { ffi::gpiod_edge_event_get_event_type(self.ptr.as_ptr()) }
    }

    pub fn timestamp_ns(&self) -> u64 {
        unsafe { ffi::gpiod_edge_event_get_timestamp_ns(self.ptr.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::EdgeEventBuffer;

    #[test]
    fn unread_buffer_has_an_empty_exact_and_fused_iterator() {
        let buffer = EdgeEventBuffer::new(4).unwrap();
        assert!(buffer.is_empty());
        let mut events = (&buffer).into_iter();
        assert_eq!(events.len(), 0);
        assert_eq!(events.size_hint(), (0, Some(0)));
        assert!(events.next().is_none());
        assert!(events.next_back().is_none());
        assert!(events.next().is_none());
        assert_eq!(buffer.iter().count(), 0);
    }
}
