//! Cross-chip GPIO operations with owned pin identifiers and event batches.
//!
//! A device holds immutable exact-name mappings. A created group owns every
//! acquired request; pins and single-use operation plans retain identifiers and
//! layouts only. Dropping a group releases requests even when those values survive.
//!
//! Init callbacks run after all acquisitions succeed. Batch callbacks run once
//! per attachment, including repeated targets. Chips execute in initialization
//! order and stop on the first failure; earlier writes remain applied. Callbacks
//! are synchronous, outside FFI borrows and mock-state locks, and may borrow local
//! data. An invalid builder append leaves its previous valid contents intact.
//!
//! The reactor exclusively borrows a group for `poll_events`, receives owned
//! bounded batches, and executes selected commands after dropping that borrow.
//! Production FFI state is Send without Sync; event polling needs no shared mutex.
//! Kernel overflow can still lose events. Output final writes belong to callers,
//! and no electrical state is promised after release.
mod batch;
mod compiled;
mod interface;
#[cfg(any(test, feature = "test-support"))]
pub mod mock;
pub mod real;
mod sys;
mod types;
pub use interface::*;
pub use types::*;
#[cfg(test)]
mod tests;
