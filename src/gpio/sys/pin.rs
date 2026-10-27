use crate::gpio::GPIOPin;
use std::hash::Hash;
use std::hash::Hasher;
use std::sync::Weak;

/// A weak allocation identity that never retains a GPIO request.
#[derive(Debug, Clone)]
pub struct SysGPIOPin {
    pub(super) slot: usize,
    pub(super) offset: u32,
    pub(super) inner: Weak<PinInner>,
}

impl GPIOPin for SysGPIOPin {}

impl PartialEq for SysGPIOPin {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for SysGPIOPin {}

impl Hash for SysGPIOPin {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Hash only allocation identity, including after the strong owner dies.
        (self.inner.as_ptr() as *const ()).hash(state);
    }
}

use crate::gpio::Direction;

#[derive(Debug)]
pub(super) struct PinInner {
    pub(super) name: String,
    pub(super) direction: Direction,
}
