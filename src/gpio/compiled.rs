//! Private catalog/layout data; never owns a line request.
use super::*;
use crate::config::GPIODPinSpec;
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
#[derive(Debug)]
pub(crate) struct Entry {
    pub name: String,
    pub location: PinLocation,
    pub chip: usize,
    pub options: Options,
}
#[derive(Debug)]
pub(crate) struct Layout {
    pub id: u64,
    pub entries: Vec<Entry>,
    pub devices: Vec<String>,
    pub names: BTreeMap<String, usize>,
}
impl Layout {
    pub fn check<P: PlanPin>(&self, pin: &P, writing: Option<bool>) -> GPIOResult<usize> {
        let (id, slot) = pin.identity();
        if id != self.id || slot >= self.entries.len() {
            return Err(GPIOError::new(GPIOErrorKind::WrongGroup, "pin"));
        }
        let e = &self.entries[slot];
        let kind = match writing {
            Some(true) if e.options.direction() != Direction::Output => {
                Some(GPIOErrorKind::NotWritable)
            }
            Some(false) if e.options.direction() != Direction::Input => {
                Some(GPIOErrorKind::NotReadable)
            }
            _ => None,
        };
        if let Some(kind) = kind {
            return Err(GPIOError::new(kind, "pin").pin(&e.name));
        }
        Ok(slot)
    }
    pub fn pin<P: PlanPin>(&self, name: &str) -> GPIOResult<P> {
        self.names
            .get(name)
            .map(|&slot| P::from_identity(self.id, slot))
            .ok_or_else(|| GPIOError::new(GPIOErrorKind::UnknownPin, "lookup").pin(name))
    }
}
pub(crate) trait PlanPin: GPIOPin {
    fn from_identity(group: u64, slot: usize) -> Self;
    fn identity(&self) -> (u64, usize);
}
macro_rules! pin_type {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub struct $name {
            group: u64,
            slot: usize,
        }
        impl crate::gpio::GPIOPin for $name {}
        impl crate::gpio::compiled::PlanPin for $name {
            fn from_identity(group: u64, slot: usize) -> Self {
                Self { group, slot }
            }
            fn identity(&self) -> (u64, usize) {
                (self.group, self.slot)
            }
        }
    };
}
pub(crate) use pin_type;
