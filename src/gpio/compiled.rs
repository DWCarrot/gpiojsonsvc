//! Private device catalog and initialization options; never owns a line request.
use crate::config::GPIODPinSpec;
use crate::gpio::Direction;
use crate::gpio::EdgeDetection;
use crate::gpio::GPIOError;
use crate::gpio::GPIOErrorKind;
use crate::gpio::GPIOResult;
use crate::gpio::InputOptions;
use crate::gpio::OutputOptions;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_id() -> GPIOResult<u64> {
    NEXT_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| GPIOError::new(GPIOErrorKind::Internal, "identity exhausted"))
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PinLocation {
    pub device: String,
    pub offset: u32,
}

#[derive(Debug)]
pub(crate) struct Catalog {
    pub id: u64,
    pub pins: BTreeMap<String, PinLocation>,
}

impl Catalog {
    pub fn new(pins: &BTreeMap<String, GPIODPinSpec>) -> GPIOResult<Arc<Self>> {
        let mut resolved = BTreeMap::new();
        for (name, spec) in pins {
            if name.is_empty()
                || name.contains('\0')
                || spec.device.is_empty()
                || spec.device.contains('\0')
            {
                return Err(GPIOError::new(GPIOErrorKind::InvalidArgument, "mapping").pin(name));
            }
            resolved.insert(
                name.clone(),
                PinLocation {
                    device: spec.device.clone(),
                    offset: spec.line,
                },
            );
        }
        Ok(Arc::new(Self {
            id: next_id()?,
            pins: resolved,
        }))
    }

    pub fn selected(&self, names: &[&str]) -> GPIOResult<Vec<(String, PinLocation)>> {
        let mut seen = HashSet::new();
        let mut selected = Vec::new();
        for &name in names {
            let location = self
                .pins
                .get(name)
                .ok_or_else(|| GPIOError::new(GPIOErrorKind::UnmappedPin, "inspect").pin(name))?;
            if seen.insert(name) {
                selected.push((name.to_owned(), location.clone()));
            }
        }
        Ok(selected)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Options {
    Input(InputOptions),
    Output(OutputOptions),
}

impl Options {
    pub fn direction(self) -> Direction {
        match self {
            Self::Input(_) => Direction::Input,
            Self::Output(_) => Direction::Output,
        }
    }

    pub fn active_low(self) -> bool {
        match self {
            Self::Input(o) => o.active_low,
            Self::Output(o) => o.active_low,
        }
    }

    pub fn edge(self) -> Option<EdgeDetection> {
        match self {
            Self::Input(o) => o.edge,
            _ => None,
        }
    }
}
