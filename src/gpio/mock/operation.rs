//! Backend-specific plans own prepared data and weak identities, never resources.
use super::MockGPIOGroup;
use super::MockGPIOPin;
use crate::gpio::Direction;
use crate::gpio::GPIOError;
use crate::gpio::GPIOErrorKind;
use crate::gpio::GPIOResult;
use crate::gpio::GetOperation;
use crate::gpio::InitOperation;
use crate::gpio::InputOptions;
use crate::gpio::OutputOptions;
use crate::gpio::PinValue;
use crate::gpio::SetOperation;
use crate::gpio::compiled::Catalog;
use crate::gpio::init::InitChip;
use crate::gpio::init::InitPlan;
use crate::gpio::offset_map::PinOffsetMap;
use std::sync::Arc;

pub struct MockGPIOInitOperation<A> {
    inner: InitPlan<MockGPIOPin, A>,
}

impl<A> MockGPIOInitOperation<A> {
    pub(super) fn new(catalog: Arc<Catalog>) -> Self {
        Self {
            inner: InitPlan::new(catalog),
        }
    }

    pub(super) fn finish(self, catalog: &Catalog) -> GPIOResult<Vec<InitChip<A>>> {
        self.inner.finish(catalog)
    }
}

impl<A> InitOperation<A> for MockGPIOInitOperation<A> {
    fn input(&mut self, name: &str, options: InputOptions, attach: A) -> GPIOResult<()> {
        self.inner.input(name, options, attach)
    }

    fn output(&mut self, name: &str, options: OutputOptions, attach: A) -> GPIOResult<()> {
        self.inner.output(name, options, attach)
    }
}

struct ChipBatch<A> {
    indices: PinOffsetMap<usize>,
    offsets: Vec<u32>,
    values: Vec<PinValue>,
    pins: Vec<MockGPIOPin>,
    attachments: Vec<A>,
}

impl<A> ChipBatch<A> {
    fn new() -> Self {
        Self {
            indices: PinOffsetMap::default(),
            offsets: Vec::new(),
            values: Vec::new(),
            attachments: Vec::new(),
            pins: Vec::new(),
        }
    }

    fn put(
        &mut self,
        offset: u32,
        value: PinValue,
        attach: A,
        pin: &MockGPIOPin,
    ) -> GPIOResult<()> {
        if self.indices.get(offset).is_some() {
            return Err(GPIOError::new(GPIOErrorKind::DuplicatePin, "batch"));
        }
        self.indices.insert(offset, self.offsets.len());
        self.offsets.push(offset);
        self.values.push(value);
        self.attachments.push(attach);
        self.pins.push(pin.clone());
        Ok(())
    }
}

pub struct MockGPIOGetOperation<A> {
    group_id: u64,
    chips: Vec<ChipBatch<A>>,
}

impl<A> MockGPIOGetOperation<A> {
    pub(super) fn new(group_id: u64, chip_count: usize) -> Self {
        Self {
            group_id,
            chips: (0..chip_count).map(|_| ChipBatch::new()).collect(),
        }
    }
}

impl<A> GetOperation<A> for MockGPIOGetOperation<A> {
    type Pin = MockGPIOPin;
    type Group = MockGPIOGroup;

    fn put(&mut self, group: &Self::Group, pin: &Self::Pin, attach: A) -> GPIOResult<()> {
        owner(self.group_id, group.id)?;
        let entry = group.check_pin(pin, Direction::Input)?;
        self.chips[entry.chip].put(entry.offset, PinValue::Inactive, attach, pin)?;
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.chips.iter().all(|chip| chip.attachments.is_empty())
    }
}

pub struct MockGPIOSetOperation<A> {
    group_id: u64,
    chips: Vec<ChipBatch<A>>,
}

impl<A> MockGPIOSetOperation<A> {
    pub(super) fn new(group_id: u64, chip_count: usize) -> Self {
        Self {
            group_id,
            chips: (0..chip_count).map(|_| ChipBatch::new()).collect(),
        }
    }
}

impl<A> SetOperation<A> for MockGPIOSetOperation<A> {
    type Pin = MockGPIOPin;
    type Group = MockGPIOGroup;

    fn put(
        &mut self,
        group: &Self::Group,
        pin: &Self::Pin,
        value: PinValue,
        attach: A,
    ) -> GPIOResult<()> {
        owner(self.group_id, group.id)?;
        let entry = group.check_pin(pin, Direction::Output)?;
        self.chips[entry.chip].put(entry.offset, value, attach, pin)?;
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.chips.iter().all(|chip| chip.attachments.is_empty())
    }
}

fn owner(plan: u64, group: u64) -> GPIOResult<()> {
    if plan == group {
        Ok(())
    } else {
        Err(GPIOError::new(GPIOErrorKind::WrongGroup, "batch"))
    }
}

pub(super) fn get<A, F, R>(
    group_id: u64,
    op: MockGPIOGetOperation<A>,
    mut read: R,
    mut callback: F,
) -> GPIOResult<()>
where
    F: FnMut(GPIOResult<PinValue>, A),
    R: FnMut(usize, &[u32], &[MockGPIOPin], &mut [PinValue]) -> GPIOResult<()>,
{
    owner(op.group_id, group_id)?;
    for (chip, mut prepared) in op.chips.into_iter().enumerate() {
        if prepared.values.is_empty() {
            continue;
        }
        let result = read(
            chip,
            &prepared.offsets,
            &prepared.pins,
            &mut prepared.values,
        );
        for (value, attach) in prepared.values.into_iter().zip(prepared.attachments) {
            let value = match &result {
                Ok(()) => Ok(value),
                Err(error) => Err(error.clone()),
            };
            callback(value, attach);
        }
        result?;
    }
    Ok(())
}

pub(super) fn set<A, F, W>(
    group_id: u64,
    op: MockGPIOSetOperation<A>,
    mut write: W,
    mut callback: F,
) -> GPIOResult<()>
where
    F: FnMut(GPIOResult<()>, A),
    W: FnMut(usize, &[u32], &[MockGPIOPin], &[PinValue]) -> GPIOResult<()>,
{
    owner(op.group_id, group_id)?;
    for (chip, prepared) in op.chips.into_iter().enumerate() {
        if prepared.values.is_empty() {
            continue;
        }
        let result = write(chip, &prepared.offsets, &prepared.pins, &prepared.values);
        for attach in prepared.attachments {
            callback(result.clone(), attach);
        }
        result?;
    }
    Ok(())
}
