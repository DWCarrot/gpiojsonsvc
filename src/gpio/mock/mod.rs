//! In-memory GPIO for caller tests; no files, libgpiod stand-ins, or worker tasks.
mod operation;
mod pin;
mod state;
pub use operation::MockGPIOGetOperation;
pub use operation::MockGPIOInitOperation;
pub use operation::MockGPIOSetOperation;
pub use pin::MockGPIOPin;
use state::Events;
pub use state::FailurePoint;
use state::Line;
pub use state::MockFixture;
pub use state::MockLineState;
pub use state::MockObserver;
pub use state::MockOperation;
pub use state::MockOperationKind;
pub use state::MockProbe;
pub use state::MockSnapshot;
use state::Shared;
use state::State;
use state::failure;
use state::get_line;
use state::invert;
use state::lock;
use state::observed;

use crate::config::GPIODPinSpec;
use crate::gpio::Bias;
use crate::gpio::Direction;
use crate::gpio::Drive;
use crate::gpio::EdgeEvent;
use crate::gpio::GPIODevice;
use crate::gpio::GPIOError;
use crate::gpio::GPIOErrorKind;
use crate::gpio::GPIOGroup;
use crate::gpio::GPIOResult;
use crate::gpio::GetOperation;
use crate::gpio::PinInfo;
use crate::gpio::PinValue;
use crate::gpio::SetOperation;
use crate::gpio::compiled::Catalog;
use crate::gpio::compiled::Options;
use crate::gpio::compiled::PinLocation;
use crate::gpio::compiled::next_id;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::task::Context;
use std::task::Poll;
use std::time::Instant;

#[derive(Clone)]
pub struct MockGPIODevice {
    catalog: Arc<Catalog>,
    shared: Arc<Shared>,
}

pub struct MockGPIOGroup {
    id: u64,
    chips: Vec<String>,
    inner: HashMap<Arc<str>, MockGroupEntry>,
    shared: Arc<Shared>,
    created: bool,
    disabled: bool,
}

struct MockGroupEntry {
    chip: usize,
    offset: u32,
    direction: Direction,
}

impl MockGPIODevice {
    pub fn new(
        pins: &BTreeMap<String, GPIODPinSpec>,
        fixture: MockFixture,
    ) -> GPIOResult<(Self, MockProbe)> {
        let catalog = Catalog::new(pins)?;
        let mut lines = BTreeMap::new();
        let mut chips = HashSet::new();
        for (device, levels) in fixture.chips {
            let device = device
                .to_str()
                .ok_or_else(|| GPIOError::new(GPIOErrorKind::InvalidArgument, "mock path"))?;
            chips.insert(device.to_owned());
            for (offset, external) in levels.into_iter().enumerate() {
                lines.insert(
                    PinLocation {
                        device: device.to_owned(),
                        offset: offset as u32,
                    },
                    Line {
                        external,
                        output: None,
                        owner: None,
                        info: PinInfo {
                            name: String::new(),
                            direction: Direction::Input,
                            used: false,
                            consumer: None,
                            active_low: false,
                            bias: None,
                            drive: Some(Drive::PushPull),
                            edge: None,
                        },
                    },
                );
            }
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                chips,
                lines,
                events: BTreeMap::new(),
                failures: Vec::new(),
                operations: Vec::new(),
                sequence: 0,
            }),
            observer: Mutex::new(None),
            started: Instant::now(),
        });
        Ok((
            Self {
                catalog: catalog.clone(),
                shared: shared.clone(),
            },
            MockProbe { catalog, shared },
        ))
    }
}

impl GPIODevice for MockGPIODevice {
    type Pin = MockGPIOPin;

    type Group = MockGPIOGroup;

    type Init<A> = MockGPIOInitOperation<A>;

    fn new_init_op<A>(&self) -> Self::Init<A> {
        MockGPIOInitOperation::new(self.catalog.clone())
    }

    fn validate_mappings(&self) -> GPIOResult<()> {
        let state = lock(&self.shared.state);
        for loc in self.catalog.pins.values() {
            get_line(&state, loc)?;
        }
        Ok(())
    }

    fn inspect(&self, names: &[&str]) -> GPIOResult<Vec<PinInfo>> {
        let result = (|| {
            let selected = self.catalog.selected(names)?;
            let mut state = lock(&self.shared.state);
            let mut seen = std::collections::HashSet::new();
            let mut result = Vec::new();
            for (name, loc) in selected {
                if seen.insert(loc.device.clone()) {
                    failure(
                        &mut state,
                        &FailurePoint::InspectChip(PathBuf::from(&loc.device)),
                    )?;
                }
                result.push(observed(get_line(&state, &loc)?, name).info);
            }
            Ok(result)
        })();
        self.shared.record(MockOperationKind::Inspect {
            names: names.iter().map(|s| s.to_string()).collect(),
            result: result.clone(),
        });
        result
    }

    fn create<A, F>(
        &self,
        op: Self::Init<A>,
        consumer: &str,
        mut on_pin: F,
    ) -> GPIOResult<MockGPIOGroup>
    where
        F: FnMut(MockGPIOPin, A),
    {
        if consumer.contains('\0') {
            return Err(GPIOError::new(GPIOErrorKind::InvalidArgument, "consumer"));
        }
        let init_chips = op.finish(&self.catalog)?;
        let mut group = MockGPIOGroup {
            id: next_id()?,
            chips: Vec::new(),
            inner: HashMap::new(),
            shared: self.shared.clone(),
            created: false,
            disabled: false,
        };
        let mut callbacks = Vec::new();
        for (chip, init) in init_chips.into_iter().enumerate() {
            group.chips.push(init.device);
            let mut state = lock(&self.shared.state);
            failure(
                &mut state,
                &FailurePoint::CreateChip(PathBuf::from(&group.chips[chip])),
            )?;
            for e in &init.lines {
                let location = group.location(chip, e.offset);
                if get_line(&state, &location)?.owner.is_some() {
                    return Err(GPIOError::new(GPIOErrorKind::Busy, "create").pin(&e.name));
                }
            }
            for e in init.lines {
                let location = group.location(chip, e.offset);
                let name: Arc<str> = Arc::from(e.name);
                let pin = MockGPIOPin {
                    direction: e.options.direction(),
                    name: Arc::downgrade(&name),
                };
                // Track the entry before mutating shared ownership, with no fallible gap.
                group.inner.insert(
                    name,
                    MockGroupEntry {
                        chip,
                        offset: e.offset,
                        direction: e.options.direction(),
                    },
                );
                let line = state.lines.get_mut(&location).unwrap();
                line.owner = Some((group.id, pin.clone()));
                line.info.used = true;
                line.info.consumer = Some(consumer.to_owned());
                line.info.direction = e.options.direction();
                line.info.active_low = e.options.active_low();
                line.info.edge = e.options.edge();
                match e.options {
                    Options::Input(o) => {
                        if let Some(bias) = o.bias.filter(|b| *b != Bias::AsIs) {
                            line.info.bias = Some(bias);
                        }
                        line.output = None;
                    }
                    Options::Output(o) => {
                        line.info.drive = Some(o.drive.unwrap_or(Drive::PushPull));
                        line.output = o.initial;
                    }
                }
                callbacks.push((pin, e.attach));
            }
        }
        lock(&self.shared.state).events.insert(
            group.id,
            Events {
                queue: VecDeque::new(),
                waker: None,
            },
        );
        group.created = true;
        self.shared
            .record(MockOperationKind::Created { pins: group.pins() });
        for (pin, attach) in callbacks {
            on_pin(pin, attach);
        }
        Ok(group)
    }
}

impl MockGPIOGroup {
    fn location(&self, chip: usize, offset: u32) -> PinLocation {
        PinLocation {
            device: self.chips[chip].clone(),
            offset,
        }
    }

    fn check_pin(&self, pin: &MockGPIOPin, direction: Direction) -> GPIOResult<&MockGroupEntry> {
        let name = pin
            .name
            .upgrade()
            .ok_or_else(|| GPIOError::new(GPIOErrorKind::WrongGroup, "pin"))?;
        let (key, entry) = self
            .inner
            .get_key_value(name.as_ref())
            .filter(|(key, _)| Arc::ptr_eq(key, &name))
            .ok_or_else(|| GPIOError::new(GPIOErrorKind::WrongGroup, "pin"))?;
        if entry.direction != direction {
            return Err(GPIOError::new(
                if direction == Direction::Input {
                    GPIOErrorKind::NotReadable
                } else {
                    GPIOErrorKind::NotWritable
                },
                "pin",
            )
            .pin(key));
        }
        Ok(entry)
    }

    fn pins(&self) -> Vec<MockGPIOPin> {
        self.inner
            .iter()
            .map(|(name, entry)| MockGPIOPin {
                direction: entry.direction,
                name: Arc::downgrade(name),
            })
            .collect()
    }
}

impl Drop for MockGPIOGroup {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.shared.state);
            for entry in self.inner.values() {
                let line = state
                    .lines
                    .get_mut(&self.location(entry.chip, entry.offset))
                    .unwrap();
                line.owner = None;
                line.output = None;
                line.info.used = false;
                line.info.consumer = None;
                line.info.direction = Direction::Input;
                line.info.active_low = false;
                line.info.edge = None;
            }
            state.events.remove(&self.id);
        }
        if self.created {
            self.shared
                .record(MockOperationKind::Dropped { pins: self.pins() });
        }
    }
}

impl GPIOGroup for MockGPIOGroup {
    type Pin = MockGPIOPin;
    type Get<A> = MockGPIOGetOperation<A>;
    type Set<A> = MockGPIOSetOperation<A>;

    fn pin(&self, name: &str) -> GPIOResult<MockGPIOPin> {
        self.inner
            .get_key_value(name)
            .map(|(name, entry)| MockGPIOPin {
                direction: entry.direction,
                name: Arc::downgrade(name),
            })
            .ok_or_else(|| GPIOError::new(GPIOErrorKind::UnknownPin, "lookup").pin(name))
    }

    fn new_get_op<A>(&self) -> Self::Get<A> {
        MockGPIOGetOperation::new(self.id, self.chips.len())
    }

    fn new_set_op<A>(&self) -> Self::Set<A> {
        MockGPIOSetOperation::new(self.id, self.chips.len())
    }

    fn get(&self, pin: &MockGPIOPin) -> GPIOResult<PinValue> {
        let mut op = self.new_get_op();
        op.put(self, pin, ())?;
        let mut v = PinValue::Inactive;
        self.get_batch(op, |r, ()| {
            if let Ok(value) = r {
                v = value
            }
        })?;
        Ok(v)
    }

    fn set(&self, pin: &MockGPIOPin, value: PinValue) -> GPIOResult<()> {
        let mut op = self.new_set_op();
        op.put(self, pin, value, ())?;
        self.set_batch(op, |_, ()| {})
    }

    fn get_batch<A, F>(&self, op: Self::Get<A>, callback: F) -> GPIOResult<()>
    where
        F: FnMut(GPIOResult<PinValue>, A),
    {
        operation::get(
            self.id,
            op,
            |chip, offsets, pins, values| {
                let result: GPIOResult<()> = (|| {
                    let mut state = lock(&self.shared.state);
                    failure(
                        &mut state,
                        &FailurePoint::GetChip(PathBuf::from(&self.chips[chip])),
                    )?;
                    for (&offset, value) in offsets.iter().zip(values.iter_mut()) {
                        let line = get_line(&state, &self.location(chip, offset))?;
                        *value = invert(line.external, line.info.active_low);
                    }
                    Ok(())
                })();
                self.shared.record(MockOperationKind::Get {
                    pins: pins.to_vec(),
                    result: result.clone().map(|()| values.to_vec()),
                });
                result
            },
            callback,
        )
    }

    fn set_batch<A, F>(&self, op: Self::Set<A>, callback: F) -> GPIOResult<()>
    where
        F: FnMut(GPIOResult<()>, A),
    {
        operation::set(
            self.id,
            op,
            |chip, offsets, pins, values| {
                let writes_pins: Vec<_> = pins
                    .iter()
                    .zip(values)
                    .map(|(pin, &v)| (pin.clone(), v))
                    .collect();
                self.shared.record(MockOperationKind::SetAttempt {
                    writes: writes_pins.clone(),
                });
                let result = (|| {
                    let mut state = lock(&self.shared.state);
                    failure(
                        &mut state,
                        &FailurePoint::SetChip(PathBuf::from(&self.chips[chip])),
                    )?;
                    for (&offset, &value) in offsets.iter().zip(values) {
                        state
                            .lines
                            .get_mut(&self.location(chip, offset))
                            .unwrap()
                            .output = Some(value);
                    }
                    Ok(())
                })();
                self.shared.record(MockOperationKind::SetComplete {
                    writes: writes_pins,
                    result: result.clone(),
                });
                result
            },
            callback,
        )
    }

    fn poll_events(
        &mut self,
        cx: &mut Context<'_>,
        limit: usize,
    ) -> Poll<GPIOResult<Vec<EdgeEvent<MockGPIOPin>>>> {
        if limit == 0 {
            return Poll::Ready(Err(GPIOError::new(
                GPIOErrorKind::InvalidArgument,
                "event limit",
            )));
        }
        if self.disabled {
            return Poll::Pending;
        }
        let mut state = lock(&self.shared.state);
        for pin in self.pins() {
            if let Err(error) = failure(&mut state, &FailurePoint::EventRead(pin)) {
                self.disabled = true;
                return Poll::Ready(Err(error));
            }
        }
        let events = state.events.get_mut(&self.id).unwrap();
        if events.queue.is_empty() {
            events.waker = Some(cx.waker().clone());
            Poll::Pending
        } else {
            let count = limit.min(events.queue.len());
            Poll::Ready(Ok(events.queue.drain(..count).collect()))
        }
    }
}

#[cfg(test)]
#[test]
fn group_drop_expires_names_despite_retained_plans_events_and_records() {
    use crate::gpio::EdgeKind;
    use crate::gpio::InitOperation;
    use crate::gpio::OutputOptions;

    let mappings = BTreeMap::from([(
        "OUT".to_owned(),
        GPIODPinSpec {
            id: 0,
            device: "chip".to_owned(),
            line: 0,
        },
    )]);
    let (device, probe) = MockGPIODevice::new(
        &mappings,
        MockFixture {
            chips: BTreeMap::from([(PathBuf::from("chip"), vec![PinValue::Inactive])]),
        },
    )
    .unwrap();
    let mut init = device.new_init_op();
    init.output("OUT", OutputOptions::default(), ()).unwrap();
    let group = device.create(init, "weak", |_, ()| {}).unwrap();
    let pin = group.pin("OUT").unwrap();
    let event = EdgeEvent {
        pin: pin.clone(),
        kind: EdgeKind::Rising,
        timestamp_ns: 0,
    };
    let mut plan = group.new_set_op();
    plan.put(&group, &pin, PinValue::Active, ()).unwrap();
    assert!(pin.name.upgrade().is_some());
    drop(group);
    assert!(pin.name.upgrade().is_none());
    assert_eq!(event.pin, pin);
    drop(plan);
    assert_eq!(probe.take_operations().len(), 2);
}
