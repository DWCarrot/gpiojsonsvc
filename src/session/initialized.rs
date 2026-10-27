use super::state::SessionError;
use crate::config::GPIODPinSpec;
use crate::config::GpioConsumer;
use crate::config::ServiceConfig;
use crate::gpio::*;
use crate::protocol::common::ArrayMap;
use crate::protocol::request::BiasMode;
use crate::protocol::request::DriveMode;
use crate::protocol::request::EdgeMode;
use crate::protocol::request::PinConfigRequest;
use crate::protocol::request::PinSelector;
use std::collections::BTreeMap;
use std::collections::HashMap;

pub trait SessionConfig: Send + Sync {
    fn resolve_gpiod_pin(&self, pin: &str) -> Option<&GPIODPinSpec>;

    fn gpiod_pins(&self) -> &BTreeMap<String, GPIODPinSpec>;

    /// Render `service.gpio-consumer` for `session_id`.
    ///
    /// Test pin-map implementations use the default template `svc_{id}`.
    fn render_gpio_consumer(&self, session_id: u64) -> String {
        GpioConsumer::default().render(session_id)
    }
}

impl SessionConfig for ServiceConfig {
    fn gpiod_pins(&self) -> &BTreeMap<String, GPIODPinSpec> {
        ServiceConfig::gpiod_pins(self)
    }

    fn resolve_gpiod_pin(&self, pin: &str) -> Option<&GPIODPinSpec> {
        ServiceConfig::resolve_gpiod_pin(self, pin)
    }

    fn render_gpio_consumer(&self, session_id: u64) -> String {
        self.gpio_consumer.render(session_id)
    }
}

impl SessionConfig for BTreeMap<String, GPIODPinSpec> {
    fn gpiod_pins(&self) -> &BTreeMap<String, GPIODPinSpec> {
        self
    }

    fn resolve_gpiod_pin(&self, pin: &str) -> Option<&GPIODPinSpec> {
        self.get(pin)
    }
}

pub struct InitializedSession<D: GPIODevice> {
    pub init_request_id: String,
    pub group: D::Group,
    pub pin_names: HashMap<D::Pin, String>,
    pub final_set: Option<<D::Group as GPIOGroup>::Set<()>>,
}

impl<D: GPIODevice> InitializedSession<D> {
    pub fn initialize<'a>(
        init_request_id: String,
        request: &'a ArrayMap<PinSelector, PinConfigRequest>,
        device: &D,
        consumer: &str,
    ) -> Result<Self, SessionError<'a>> {
        if request.is_empty() {
            return Err(SessionError::InvalidParameters(
                "init target must not be empty".into(),
            ));
        }
        let mut op = device.new_init_op();
        for (selector, config) in request {
            config.validate().map_err(SessionError::InvalidParameters)?;
            for name in selector.iter() {
                let final_value = if let PinConfigRequest::Output { final_value, .. } = config {
                    final_value.map(|v| {
                        if v == 1 {
                            PinValue::Active
                        } else {
                            PinValue::Inactive
                        }
                    })
                } else {
                    None
                };
                let attach = (name.to_owned(), final_value);
                let result = match config {
                    PinConfigRequest::Input { bias } => op.input(
                        name,
                        InputOptions {
                            bias: bias.map(|b| match b {
                                BiasMode::AsIs => Bias::AsIs,
                                BiasMode::Disabled => Bias::Disabled,
                                BiasMode::PullUp => Bias::PullUp,
                                BiasMode::PullDown => Bias::PullDown,
                            }),
                            ..Default::default()
                        },
                        attach,
                    ),
                    PinConfigRequest::Trigger { edge } => op.input(
                        name,
                        InputOptions {
                            edge: Some(match edge {
                                EdgeMode::Rising => EdgeDetection::Rising,
                                EdgeMode::Falling => EdgeDetection::Falling,
                                EdgeMode::Both => EdgeDetection::Both,
                            }),
                            ..Default::default()
                        },
                        attach,
                    ),
                    PinConfigRequest::Output {
                        drive,
                        initial_value,
                        ..
                    } => op.output(
                        name,
                        OutputOptions {
                            drive: drive.map(|d| match d {
                                DriveMode::PushPull => Drive::PushPull,
                                DriveMode::OpenDrain => Drive::OpenDrain,
                                DriveMode::OpenSource => Drive::OpenSource,
                            }),
                            initial: initial_value.map(|v| {
                                if v == 1 {
                                    PinValue::Active
                                } else {
                                    PinValue::Inactive
                                }
                            }),
                            ..Default::default()
                        },
                        attach,
                    ),
                };
                result.map_err(|e| match e.kind {
                    GPIOErrorKind::UnmappedPin => SessionError::UnmappedPin { pin: name },
                    GPIOErrorKind::DuplicateLocation => {
                        SessionError::DuplicatePhysicalLocation { pin: name }
                    }
                    _ => SessionError::GPIO(e),
                })?;
            }
        }
        let mut pin_names = HashMap::new();
        let mut finals = Vec::new();
        let group = device.create(op, consumer, |pin, (name, final_value)| {
            pin_names.insert(pin.clone(), name);
            if let Some(value) = final_value {
                finals.push((pin, value));
            }
        })?;
        let mut final_set = group.new_set_op();
        for (pin, value) in finals {
            final_set.put(&group, &pin, value, ())?;
        }
        Ok(Self {
            init_request_id,
            group,
            pin_names,
            final_set: Some(final_set),
        })
    }

    pub fn close(mut self) -> Result<(), SessionError<'static>> {
        if let Some(op) = self.final_set.take() {
            self.group.set_batch(op, |_, ()| {})?;
        }
        Ok(())
    }
}
