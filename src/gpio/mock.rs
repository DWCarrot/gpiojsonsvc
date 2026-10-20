//! In-memory GPIO for caller tests; no files, libgpiod stand-ins, or worker tasks.
use super::batch;
use super::batch::GetPlan;
use super::batch::InitPlan;
use super::batch::SetPlan;
use super::compiled::*;
use super::*;
use crate::config::GPIODPinSpec;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;
use std::time::Instant;
pin_type!(MockPin);
pub type MockInitOperation<A> = InitPlan<MockPin, A>;
pub type MockGetOperation<A> = GetPlan<MockPin, A>;
pub type MockSetOperation<A> = SetPlan<MockPin, A>;
pub struct MockFixture {
    pub chips: BTreeMap<PathBuf, Vec<PinValue>>,
}
#[derive(Debug, Clone)]
pub struct MockLineState {
    pub info: PinInfo,
    pub logical_value: Option<PinValue>,
    pub physical_value: Option<PinValue>,
}
#[derive(Debug, Clone)]
pub struct MockSnapshot {
    pub lines: BTreeMap<String, MockLineState>,
}
#[derive(Debug, Clone)]
pub struct MockOperation {
    pub sequence: u64,
    pub kind: MockOperationKind,
}
#[derive(Debug, Clone)]
pub enum MockOperationKind {
    Created {
        pins: Vec<MockPin>,
    },
    SetAttempt {
        writes: Vec<(MockPin, PinValue)>,
    },
    SetComplete {
        writes: Vec<(MockPin, PinValue)>,
        result: GPIOResult<()>,
    },
    Get {
        pins: Vec<MockPin>,
        result: GPIOResult<Vec<PinValue>>,
    },
    Inspect {
        names: Vec<String>,
        result: GPIOResult<Vec<PinInfo>>,
    },
    Dropped {
        pins: Vec<MockPin>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailurePoint {
    CreateChip(PathBuf),
    GetChip(PathBuf),
    SetChip(PathBuf),
    InspectChip(PathBuf),
    EventRead(MockPin),
}
pub type MockObserver = Box<dyn FnMut(MockOperation) + Send + 'static>;
struct Line {
    external: PinValue,
    output: Option<PinValue>,
    owner: Option<MockPin>,
    info: PinInfo,
}
struct Events {
    queue: VecDeque<EdgeEvent<MockPin>>,
    waker: Option<Waker>,
}
struct State {
    chips: HashSet<String>,
    lines: BTreeMap<PinLocation, Line>,
    events: BTreeMap<u64, Events>,
    failures: Vec<(FailurePoint, GPIOError)>,
    operations: Vec<MockOperation>,
    sequence: u64,
}
struct Shared {
    state: Mutex<State>,
    observer: Mutex<Option<MockObserver>>,
    started: Instant,
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn failure(state: &mut State, point: &FailurePoint) -> GPIOResult<()> {
    if let Some(index) = state.failures.iter().position(|(p, _)| p == point) {
        return Err(state.failures.remove(index).1);
    }
    Ok(())
}
impl Shared {
    fn record(&self, kind: MockOperationKind) {
        let op = {
            let mut state = lock(&self.state);
            state.sequence += 1;
            let op = MockOperation {
                sequence: state.sequence,
                kind,
            };
            state.operations.push(op.clone());
            op
        };
        if let Some(observer) = lock(&self.observer).as_mut() {
            observer(op);
        }
    }
}
#[derive(Clone)]
pub struct MockDevice {
    catalog: Arc<Catalog>,
    shared: Arc<Shared>,
}
#[derive(Clone)]
pub struct MockProbe {
    catalog: Arc<Catalog>,
    shared: Arc<Shared>,
}
pub struct MockGroup {
    layout: Arc<Layout>,
    shared: Arc<Shared>,
    acquired: Vec<usize>,
    created: bool,
    disabled: bool,
}
impl MockDevice {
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
fn get_line<'a>(state: &'a State, loc: &PinLocation) -> GPIOResult<&'a Line> {
    state.lines.get(loc).ok_or_else(|| {
        GPIOError::new(
            if state.chips.contains(&loc.device) {
                GPIOErrorKind::MissingLine
            } else {
                GPIOErrorKind::UnavailableDevice
            },
            "mock line",
        )
    })
}
fn invert(value: PinValue, active_low: bool) -> PinValue {
    if !active_low {
        value
    } else {
        match value {
            PinValue::Inactive => PinValue::Active,
            PinValue::Active => PinValue::Inactive,
        }
    }
}
fn observed(line: &Line, name: String) -> MockLineState {
    let mut info = line.info.clone();
    info.name = name;
    let logical_value = if info.direction == Direction::Output {
        line.output
    } else {
        Some(invert(line.external, info.active_low))
    };
    let physical_value = if info.direction == Direction::Output {
        line.output.map(|v| invert(v, info.active_low))
    } else {
        Some(line.external)
    };
    MockLineState {
        info,
        logical_value,
        physical_value,
    }
}
impl GPIODevice for MockDevice {
    type Pin = MockPin;
    type Group = MockGroup;
    type Init<A> = MockInitOperation<A>;
    fn new_init_op<A>(&self) -> Self::Init<A> {
        InitPlan::new(self.catalog.clone())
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
    ) -> GPIOResult<MockGroup>
    where
        F: FnMut(MockPin, A),
    {
        if consumer.contains('\0') {
            return Err(GPIOError::new(GPIOErrorKind::InvalidArgument, "consumer"));
        }
        let (layout, attachments) = op.finish(&self.catalog)?;
        let mut group = MockGroup {
            layout,
            shared: self.shared.clone(),
            acquired: Vec::new(),
            created: false,
            disabled: false,
        };
        for chip in 0..group.layout.devices.len() {
            {
                let mut state = lock(&self.shared.state);
                failure(
                    &mut state,
                    &FailurePoint::CreateChip(PathBuf::from(&group.layout.devices[chip])),
                )?;
                for e in group.layout.entries.iter().filter(|e| e.chip == chip) {
                    if get_line(&state, &e.location)?.owner.is_some() {
                        return Err(GPIOError::new(GPIOErrorKind::Busy, "create").pin(&e.name));
                    }
                }
                for (slot, e) in group
                    .layout
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.chip == chip)
                {
                    let line = state.lines.get_mut(&e.location).unwrap();
                    line.owner = Some(MockPin::from_identity(group.layout.id, slot));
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
                    group.acquired.push(slot);
                }
            }
        }
        lock(&self.shared.state).events.insert(
            group.layout.id,
            Events {
                queue: VecDeque::new(),
                waker: None,
            },
        );
        group.created = true;
        self.shared
            .record(MockOperationKind::Created { pins: group.pins() });
        for (slot, a) in attachments.into_iter().enumerate() {
            on_pin(MockPin::from_identity(group.layout.id, slot), a);
        }
        Ok(group)
    }
}
impl MockGroup {
    fn pins(&self) -> Vec<MockPin> {
        (0..self.layout.entries.len())
            .map(|s| MockPin::from_identity(self.layout.id, s))
            .collect()
    }
}
impl Drop for MockGroup {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.shared.state);
            for &slot in &self.acquired {
                let e = &self.layout.entries[slot];
                let line = state.lines.get_mut(&e.location).unwrap();
                line.owner = None;
                line.output = None;
                line.info.used = false;
                line.info.consumer = None;
                line.info.direction = Direction::Input;
                line.info.active_low = false;
                line.info.edge = None;
            }
            state.events.remove(&self.layout.id);
        }
        if self.created {
            self.shared
                .record(MockOperationKind::Dropped { pins: self.pins() });
        }
    }
}
impl GPIOGroup for MockGroup {
    type Pin = MockPin;
    type Get<A> = MockGetOperation<A>;
    type Set<A> = MockSetOperation<A>;
    fn pin(&self, name: &str) -> GPIOResult<MockPin> {
        self.layout.pin(name)
    }
    fn new_get_op<A>(&self) -> Self::Get<A> {
        GetPlan::new(self.layout.clone())
    }
    fn new_set_op<A>(&self) -> Self::Set<A> {
        SetPlan::new(self.layout.clone())
    }
    fn get(&self, pin: &MockPin) -> GPIOResult<PinValue> {
        let mut op = self.new_get_op();
        op.put(pin, ())?;
        let mut v = PinValue::Inactive;
        self.get_batch(op, |r, ()| {
            if let Ok(value) = r {
                v = value
            }
        })?;
        Ok(v)
    }
    fn set(&self, pin: &MockPin, value: PinValue) -> GPIOResult<()> {
        let mut op = self.new_set_op();
        op.put(pin, value, ())?;
        self.set_batch(op, |_, ()| {})
    }
    fn get_batch<A, F>(&self, op: Self::Get<A>, callback: F) -> GPIOResult<()>
    where
        F: FnMut(GPIOResult<PinValue>, A),
    {
        batch::get(
            &self.layout,
            op,
            |chip, slots| {
                let pins = slots
                    .iter()
                    .map(|&s| MockPin::from_identity(self.layout.id, s))
                    .collect();
                let result: GPIOResult<Vec<PinValue>> = (|| {
                    let mut state = lock(&self.shared.state);
                    failure(
                        &mut state,
                        &FailurePoint::GetChip(PathBuf::from(&self.layout.devices[chip])),
                    )?;
                    slots
                        .iter()
                        .map(|&slot| {
                            let e = &self.layout.entries[slot];
                            Ok(invert(
                                get_line(&state, &e.location)?.external,
                                e.options.active_low(),
                            ))
                        })
                        .collect()
                })();
                self.shared.record(MockOperationKind::Get {
                    pins,
                    result: result.clone(),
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
        batch::set(
            &self.layout,
            op,
            |chip, writes| {
                let writes_pins: Vec<_> = writes
                    .iter()
                    .map(|&(s, v)| (MockPin::from_identity(self.layout.id, s), v))
                    .collect();
                self.shared.record(MockOperationKind::SetAttempt {
                    writes: writes_pins.clone(),
                });
                let result = (|| {
                    let mut state = lock(&self.shared.state);
                    failure(
                        &mut state,
                        &FailurePoint::SetChip(PathBuf::from(&self.layout.devices[chip])),
                    )?;
                    for &(slot, value) in writes {
                        state
                            .lines
                            .get_mut(&self.layout.entries[slot].location)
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
    ) -> Poll<GPIOResult<Vec<EdgeEvent<MockPin>>>> {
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
        let events = state.events.get_mut(&self.layout.id).unwrap();
        if events.queue.is_empty() {
            events.waker = Some(cx.waker().clone());
            Poll::Pending
        } else {
            let count = limit.min(events.queue.len());
            Poll::Ready(Ok(events.queue.drain(..count).collect()))
        }
    }
}
impl MockProbe {
    pub fn snapshot(&self) -> MockSnapshot {
        let state = lock(&self.shared.state);
        MockSnapshot {
            lines: self
                .catalog
                .pins
                .iter()
                .filter_map(|(name, loc)| {
                    state
                        .lines
                        .get(loc)
                        .map(|l| (name.clone(), observed(l, name.clone())))
                })
                .collect(),
        }
    }
    pub fn take_operations(&self) -> Vec<MockOperation> {
        std::mem::take(&mut lock(&self.shared.state).operations)
    }
    pub fn set_input(&self, name: &str, physical: PinValue) -> GPIOResult<()> {
        let loc =
            self.catalog.pins.get(name).ok_or_else(|| {
                GPIOError::new(GPIOErrorKind::UnmappedPin, "inject input").pin(name)
            })?;
        let wake = {
            let mut state = lock(&self.shared.state);
            get_line(&state, loc)?;
            let line = state.lines.get_mut(loc).unwrap();
            let previous = line.external;
            line.external = physical;
            let owner = line.owner.clone();
            let info = line.info.clone();
            if previous == physical || info.direction != Direction::Input {
                None
            } else if let (Some(pin), Some(edge)) = (owner, info.edge) {
                let logical = invert(physical, info.active_low);
                let kind = if logical == PinValue::Active {
                    EdgeKind::Rising
                } else {
                    EdgeKind::Falling
                };
                if matches!(
                    (edge, kind),
                    (EdgeDetection::Both, _)
                        | (EdgeDetection::Rising, EdgeKind::Rising)
                        | (EdgeDetection::Falling, EdgeKind::Falling)
                ) {
                    let events = state.events.get_mut(&pin.group).unwrap();
                    events.queue.push_back(EdgeEvent {
                        pin,
                        kind,
                        timestamp_ns: self.shared.started.elapsed().as_nanos() as u64,
                    });
                    events.waker.take()
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(waker) = wake {
            waker.wake();
        }
        Ok(())
    }
    pub fn fail_next(&self, point: FailurePoint, error: GPIOError) -> GPIOResult<()> {
        let wake = {
            let mut state = lock(&self.shared.state);
            if let FailurePoint::EventRead(pin) = &point {
                let events = state.events.get_mut(&pin.group).ok_or_else(|| {
                    GPIOError::new(GPIOErrorKind::WrongGroup, "inject event failure")
                })?;
                let wake = events.waker.take();
                state.failures.push((point, error));
                wake
            } else {
                state.failures.push((point, error));
                None
            }
        };
        if let Some(waker) = wake {
            waker.wake();
        }
        Ok(())
    }
    pub fn set_observer(&self, observer: Option<MockObserver>) {
        *lock(&self.shared.observer) = observer;
    }
}
