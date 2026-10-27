//! Private offset storage shared by chip ownership and prepared batches.
use std::collections::HashMap;

/// Hides the backing collection so offset storage can be optimized independently.
pub(super) struct PinOffsetMap<T> {
    inner: HashMap<u32, T>,
}

impl<T> Default for PinOffsetMap<T> {
    fn default() -> Self {
        Self {
            inner: HashMap::new(),
        }
    }
}

impl<T> PinOffsetMap<T> {
    pub(super) fn get(&self, offset: u32) -> Option<&T> {
        self.inner.get(&offset)
    }

    /// Insert a new offset; duplicate insertion is an internal invariant failure.
    pub(super) fn insert(&mut self, offset: u32, value: T) {
        assert!(self.inner.insert(offset, value).is_none());
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (u32, &T)> {
        self.inner.iter().map(|(&offset, value)| (offset, value))
    }
}
