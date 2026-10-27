use crate::gpio::GPIOPin;
use std::hash::Hash;
use std::hash::Hasher;
use std::sync::Weak;

/// A weak allocation identity that never retains a GPIO request.
#[derive(Debug, Clone)]
pub struct MockGPIOPin {
    pub(super) name: Weak<str>,
}

impl GPIOPin for MockGPIOPin {}

impl PartialEq for MockGPIOPin {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.name, &other.name)
    }
}

impl Eq for MockGPIOPin {}

impl Hash for MockGPIOPin {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Hash only allocation identity, including after the strong owner dies.
        (self.name.as_ptr() as *const ()).hash(state);
    }
}
