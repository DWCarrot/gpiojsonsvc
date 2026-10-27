//! Observable mock state, input injection and operation recording.
use super::MockGPIOPin;
use crate::gpio::Direction;
use crate::gpio::EdgeDetection;
use crate::gpio::EdgeEvent;
use crate::gpio::EdgeKind;
use crate::gpio::GPIOError;
use crate::gpio::GPIOErrorKind;
use crate::gpio::GPIOResult;
use crate::gpio::PinInfo;
use crate::gpio::PinValue;
use crate::gpio::compiled::Catalog;
use crate::gpio::compiled::PinLocation;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::task::Waker;
use std::time::Instant;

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
        pins: Vec<MockGPIOPin>,
    },
    SetAttempt {
        writes: Vec<(MockGPIOPin, PinValue)>,
    },
    SetComplete {
        writes: Vec<(MockGPIOPin, PinValue)>,
        result: GPIOResult<()>,
    },
    Get {
        pins: Vec<MockGPIOPin>,
        result: GPIOResult<Vec<PinValue>>,
    },
    Inspect {
        names: Vec<String>,
        result: GPIOResult<Vec<PinInfo>>,
    },
    Dropped {
        pins: Vec<MockGPIOPin>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailurePoint {
    CreateChip(PathBuf),
    GetChip(PathBuf),
    SetChip(PathBuf),
    InspectChip(PathBuf),
    EventRead(MockGPIOPin),
}

pub type MockObserver = Box<dyn FnMut(MockOperation) + Send + 'static>;

pub(super) struct Line {
    pub(super) external: PinValue,
    pub(super) output: Option<PinValue>,
    pub(super) owner: Option<(u64, MockGPIOPin)>,
    pub(super) info: PinInfo,
}

pub(super) struct Events {
    pub(super) queue: VecDeque<EdgeEvent<MockGPIOPin>>,
    pub(super) waker: Option<Waker>,
}

pub(super) struct State {
    pub(super) chips: HashSet<String>,
    pub(super) lines: BTreeMap<PinLocation, Line>,
    pub(super) events: BTreeMap<u64, Events>,
    pub(super) failures: Vec<(FailurePoint, GPIOError)>,
    pub(super) operations: Vec<MockOperation>,
    pub(super) sequence: u64,
}

pub(super) struct Shared {
    pub(super) state: Mutex<State>,
    pub(super) observer: Mutex<Option<MockObserver>>,
    pub(super) started: Instant,
}

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn failure(state: &mut State, point: &FailurePoint) -> GPIOResult<()> {
    if let Some(index) = state.failures.iter().position(|(p, _)| p == point) {
        return Err(state.failures.remove(index).1);
    }
    Ok(())
}

impl Shared {
    pub(super) fn record(&self, kind: MockOperationKind) {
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
pub struct MockProbe {
    pub(super) catalog: Arc<Catalog>,
    pub(super) shared: Arc<Shared>,
}

pub(super) fn get_line<'a>(state: &'a State, loc: &PinLocation) -> GPIOResult<&'a Line> {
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

pub(super) fn invert(value: PinValue, active_low: bool) -> PinValue {
    if !active_low {
        value
    } else {
        match value {
            PinValue::Inactive => PinValue::Active,
            PinValue::Active => PinValue::Inactive,
        }
    }
}

pub(super) fn observed(line: &Line, name: String) -> MockLineState {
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
            } else if let (Some((group, pin)), Some(edge)) = (owner, info.edge) {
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
                    let events = state.events.get_mut(&group).unwrap();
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
                let group = state
                    .lines
                    .values()
                    .filter_map(|line| line.owner.as_ref())
                    .find_map(|(group, owner)| (owner == pin).then_some(*group))
                    .ok_or_else(|| {
                        GPIOError::new(GPIOErrorKind::WrongGroup, "inject event failure")
                    })?;
                let events = state.events.get_mut(&group).ok_or_else(|| {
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
