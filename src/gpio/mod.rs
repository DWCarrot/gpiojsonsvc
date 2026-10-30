//! Cross-chip GPIO operations with owned pin identifiers and event batches.
//!
//! A device holds immutable exact-name mappings. A created group owns every
//! acquired request; pins and single-use operation plans retain identifiers and
//! prepared batch data only. Dropping a group releases requests even when those values survive.
//!
//! Init callbacks run after all acquisitions succeed. Batch callbacks run once
//! per attachment; repeated puts are rejected without changing the plan. Chips execute in initialization
//! order and stop on the first failure; earlier writes remain applied. Callbacks
//! are synchronous, outside FFI borrows and mock-state locks, and may borrow local
//! data. An invalid builder append leaves its previous valid contents intact.
//!
//! The reactor exclusively borrows a group for `poll_events`, receives owned
//! bounded batches, and executes selected commands after dropping that borrow.
//! Production FFI state is Send without Sync; event polling needs no shared mutex.
//! Kernel overflow can still lose events. Output final writes belong to callers,
//! and no electrical state is promised after release.
use std::task::Context;
use std::task::Poll;

mod compiled;
mod init;
#[cfg(any(test, feature = "test-support"))]
pub mod mock;
mod offset_map;
pub mod sys;
mod types;
pub use types::Bias;
pub use types::Direction;
pub use types::Drive;
pub use types::EdgeDetection;
pub use types::EdgeEvent;
pub use types::EdgeKind;
pub use types::GPIOError;
pub use types::GPIOErrorKind;
pub use types::GPIOResult;
pub use types::InputOptions;
pub use types::OutputOptions;
pub use types::PinInfo;
pub use types::PinValue;
#[cfg(test)]
mod tests;

/// An owned identifier; cloning it never extends GPIO request lifetime.
pub trait GPIOPin:
    Clone + std::fmt::Debug + Eq + std::hash::Hash + Send + Sync + Unpin + 'static
{
    /// Whether the initialized mode permits reads. False after the group is dropped.
    /// This does not establish ownership or liveness.
    fn readable(&self) -> bool;

    /// Whether the initialized mode permits writes. False after the group is dropped.
    /// This does not establish ownership or liveness.
    fn writable(&self) -> bool;
}

pub trait InitOperation<A>: Sized {
    fn input(&mut self, name: &str, options: InputOptions, attach: A) -> GPIOResult<()>;

    fn output(&mut self, name: &str, options: OutputOptions, attach: A) -> GPIOResult<()>;
}

pub trait GetOperation<A>: Sized {
    type Pin: GPIOPin;
    type Group: GPIOGroup<Pin = Self::Pin>;

    /// Validate against the live group; reject repeated pins.
    /// No borrow of the group is retained. Rejected appends leave the plan intact.
    fn put(&mut self, group: &Self::Group, pin: &Self::Pin, attach: A) -> GPIOResult<()>;

    fn is_empty(&self) -> bool;
}

pub trait SetOperation<A>: Sized {
    type Pin: GPIOPin;
    type Group: GPIOGroup<Pin = Self::Pin>;

    /// Validate against the live group; reject repeated pins without changing the plan.
    /// Rejected attachments are dropped without callbacks. No group borrow is retained.
    fn put(
        &mut self,
        group: &Self::Group,
        pin: &Self::Pin,
        value: PinValue,
        attach: A,
    ) -> GPIOResult<()>;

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

pub trait GPIOGroup: Sized + Send + 'static {
    type Pin: GPIOPin;
    type Get<A>: GetOperation<A, Pin = Self::Pin, Group = Self>;
    type Set<A>: SetOperation<A, Pin = Self::Pin, Group = Self>;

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
