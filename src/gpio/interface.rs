use super::*;
use std::task::Context;
use std::task::Poll;

pub trait InitOperation<A>: Sized {
    fn input(&mut self, name: &str, options: InputOptions, attach: A) -> GPIOResult<()>;

    fn output(&mut self, name: &str, options: OutputOptions, attach: A) -> GPIOResult<()>;
}

pub trait GetOperation<A>: Sized {
    type Pin: GPIOPin;

    fn put(&mut self, pin: &Self::Pin, attach: A) -> GPIOResult<()>;
    fn is_empty(&self) -> bool;
}

pub trait SetOperation<A>: Sized {
    type Pin: GPIOPin;

    fn put(&mut self, pin: &Self::Pin, value: PinValue, attach: A) -> GPIOResult<()>;
    fn is_empty(&self) -> bool;
}

pub trait GPIODevice: Send + Sync + 'static {
    type Pin: GPIOPin;
    type Group: GPIOGroup<Pin = Self::Pin>;
    type Init<A>: InitOperation<A>;

    fn new_init_op<A>(&self) -> Self::Init<A>;

    fn create<A, F>(&self, op: Self::Init<A>, consumer: &str, on_pin: F) -> GPIOResult<Self::Group>
    where
        F: FnMut(Self::Pin, A);

    fn validate_mappings(&self) -> GPIOResult<()>;

    fn inspect(&self, names: &[&str]) -> GPIOResult<Vec<PinInfo>>;
}

pub trait GPIOGroup: Send + 'static {
    type Pin: GPIOPin;
    type Get<A>: GetOperation<A, Pin = Self::Pin>;
    type Set<A>: SetOperation<A, Pin = Self::Pin>;

    fn pin(&self, name: &str) -> GPIOResult<Self::Pin>;

    fn new_get_op<A>(&self) -> Self::Get<A>;
    fn new_set_op<A>(&self) -> Self::Set<A>;

    fn get(&self, pin: &Self::Pin) -> GPIOResult<PinValue>;
    fn set(&self, pin: &Self::Pin, value: PinValue) -> GPIOResult<()>;

    fn get_batch<A, F>(&self, op: Self::Get<A>, on_pin: F) -> GPIOResult<()>
    where
        F: FnMut(GPIOResult<PinValue>, A);

    fn set_batch<A, F>(&self, op: Self::Set<A>, on_pin: F) -> GPIOResult<()>
    where
        F: FnMut(GPIOResult<()>, A);

    /// Nonblocking, cancellation-safe delivery of 1..=limit owned events.
    ///
    /// Zero limit returns InvalidArgument. With no events, registers a wake and
    /// returns Pending; with no edge-enabled pins, stays Pending without waking.
    /// Stale readiness is handled internally. After reporting a terminal error
    /// once, stays Pending; value operations remain usable. Event timestamps
    /// use the monotonic clock and ordering is local to each underlying request.
    fn poll_events(
        &mut self,
        cx: &mut Context<'_>,
        limit: usize,
    ) -> Poll<GPIOResult<Vec<EdgeEvent<Self::Pin>>>>;
}
