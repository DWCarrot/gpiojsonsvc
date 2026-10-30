use crate::gpio::Direction;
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

impl GPIOPin for SysGPIOPin {
    fn readable(&self) -> bool {
        self.inner
            .upgrade()
            .is_some_and(|inner| inner.direction == Direction::Input)
    }

    fn writable(&self) -> bool {
        self.inner
            .upgrade()
            .is_some_and(|inner| inner.direction == Direction::Output)
    }
}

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

#[derive(Debug)]
pub(super) struct PinInner {
    pub(super) name: String,
    pub(super) direction: Direction,
}

#[cfg(test)]
mod tests {
    use super::PinInner;
    use super::SysGPIOPin;
    use crate::gpio::Direction;
    use crate::gpio::GPIOPin;
    use std::sync::Arc;

    #[test]
    fn capabilities_follow_inner_direction_and_expire_with_owner() {
        for direction in [Direction::Input, Direction::Output] {
            let inner = Arc::new(PinInner {
                name: "pin".into(),
                direction,
            });
            let pin = SysGPIOPin {
                slot: 0,
                offset: 0,
                inner: Arc::downgrade(&inner),
            };
            assert_eq!(pin.readable(), direction == Direction::Input);
            assert_eq!(pin.writable(), direction == Direction::Output);
            drop(inner);
            assert!(!pin.readable());
            assert!(!pin.writable());
        }
    }
}
