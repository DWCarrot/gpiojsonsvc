use super::initialized::SessionConfig;
use super::state::SessionError;
use crate::gpio::Direction;
use crate::gpio::GPIODevice;
use crate::protocol::request::TargetSelector;
use crate::protocol::response::GpioDirection;
use crate::protocol::response::GpioPinInfo;
use crate::protocol::response::QueryResultPayload;
use std::collections::BTreeMap;

pub fn collect_gpio_info<'a, D: GPIODevice>(
    device: &D,
    config: &'a dyn SessionConfig,
    pin: Option<&'a TargetSelector>,
) -> Result<QueryResultPayload, SessionError<'a>> {
    let names: Vec<_> = match pin {
        Some(pin) => pin.as_slice().iter().map(String::as_str).collect(),
        None => config.gpiod_pins().keys().map(String::as_str).collect(),
    };
    for &name in &names {
        if config.resolve_gpiod_pin(name).is_none() {
            return Err(SessionError::UnmappedPin { pin: name });
        }
    }
    let mut pins = BTreeMap::new();
    for info in device.inspect(&names)? {
        let spec = config.resolve_gpiod_pin(&info.name).ok_or_else(|| {
            SessionError::InvalidParameters(format!("device returned unknown pin `{}`", info.name))
        })?;
        pins.insert(
            info.name,
            GpioPinInfo {
                id: spec.id,
                is_used: info.used,
                consumer: info.consumer,
                direction: match info.direction {
                    Direction::Input => GpioDirection::Input,
                    Direction::Output => GpioDirection::Output,
                },
            },
        );
    }
    Ok(QueryResultPayload::Gpio { pins })
}
