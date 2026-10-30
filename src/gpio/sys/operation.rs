//! Backend-specific plans own prepared data and weak identities, never resources.
use super::SysGPIOGroup;
use super::SysGPIOPin;
use super::wrapper::ffi;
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

pub struct SysGPIOInitOperation<A> {
    inner: InitPlan<SysGPIOPin, A>,
}

impl<A> SysGPIOInitOperation<A> {
    pub(super) fn new(catalog: Arc<Catalog>) -> Self {
        Self {
            inner: InitPlan::new(catalog),
        }
    }

    pub(super) fn finish(self, catalog: &Catalog) -> GPIOResult<Vec<InitChip<A>>> {
        self.inner.finish(catalog)
    }
}

impl<A> InitOperation<A> for SysGPIOInitOperation<A> {
    fn input(&mut self, name: &str, options: InputOptions, attach: A) -> GPIOResult<()> {
        self.inner.input(name, options, attach)
    }

    fn output(&mut self, name: &str, options: OutputOptions, attach: A) -> GPIOResult<()> {
        self.inner.output(name, options, attach)
    }
}

// Encode during set construction; decode directly from the prepared read buffer.
pub(super) fn encode(value: PinValue) -> ffi::gpiod_line_value {
    match value {
        PinValue::Inactive => ffi::gpiod_line_value_GPIOD_LINE_VALUE_INACTIVE,
        PinValue::Active => ffi::gpiod_line_value_GPIOD_LINE_VALUE_ACTIVE,
    }
}

pub(super) fn decode(value: ffi::gpiod_line_value) -> GPIOResult<PinValue> {
    match value {
        ffi::gpiod_line_value_GPIOD_LINE_VALUE_INACTIVE => Ok(PinValue::Inactive),
        ffi::gpiod_line_value_GPIOD_LINE_VALUE_ACTIVE => Ok(PinValue::Active),
        _ => Err(GPIOError::new(GPIOErrorKind::Internal, "invalid FFI value")),
    }
}

struct ChipBatch<A> {
    indices: PinOffsetMap<usize>,
    offsets: Vec<u32>,
    values: Vec<ffi::gpiod_line_value>,
    attachments: Vec<A>,
}

impl<A> ChipBatch<A> {
    fn new() -> Self {
        Self {
            indices: PinOffsetMap::default(),
            offsets: Vec::new(),
            values: Vec::new(),
            attachments: Vec::new(),
        }
    }

    fn put(&mut self, offset: u32, value: ffi::gpiod_line_value, attach: A) -> GPIOResult<()> {
        if self.indices.get(offset).is_some() {
            return Err(GPIOError::new(GPIOErrorKind::DuplicatePin, "batch"));
        }
        self.indices.insert(offset, self.offsets.len());
        self.offsets.push(offset);
        self.values.push(value);
        self.attachments.push(attach);
        Ok(())
    }
}

pub struct SysGPIOGetOperation<A> {
    group_id: u64,
    chips: Vec<ChipBatch<A>>,
}

impl<A> SysGPIOGetOperation<A> {
    pub(super) fn new(group_id: u64, chip_count: usize) -> Self {
        Self {
            group_id,
            chips: (0..chip_count).map(|_| ChipBatch::new()).collect(),
        }
    }
}

impl<A> GetOperation<A> for SysGPIOGetOperation<A> {
    type Pin = SysGPIOPin;
    type Group = SysGPIOGroup;

    fn put(&mut self, group: &Self::Group, pin: &Self::Pin, attach: A) -> GPIOResult<()> {
        owner(self.group_id, group.id)?;
        group.check_pin(pin, Direction::Input)?;
        self.chips[pin.slot].put(pin.offset, encode(PinValue::Inactive), attach)?;
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.chips.iter().all(|chip| chip.attachments.is_empty())
    }
}

pub struct SysGPIOSetOperation<A> {
    group_id: u64,
    chips: Vec<ChipBatch<A>>,
}

impl<A> SysGPIOSetOperation<A> {
    pub(super) fn new(group_id: u64, chip_count: usize) -> Self {
        Self {
            group_id,
            chips: (0..chip_count).map(|_| ChipBatch::new()).collect(),
        }
    }
}

impl<A> SetOperation<A> for SysGPIOSetOperation<A> {
    type Pin = SysGPIOPin;
    type Group = SysGPIOGroup;

    fn put(
        &mut self,
        group: &Self::Group,
        pin: &Self::Pin,
        value: PinValue,
        attach: A,
    ) -> GPIOResult<()> {
        owner(self.group_id, group.id)?;
        group.check_pin(pin, Direction::Output)?;
        self.chips[pin.slot].put(pin.offset, encode(value), attach)?;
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
    op: SysGPIOGetOperation<A>,
    mut read: R,
    mut callback: F,
) -> GPIOResult<()>
where
    F: FnMut(GPIOResult<PinValue>, A),
    R: FnMut(usize, &[u32], &mut [ffi::gpiod_line_value]) -> GPIOResult<()>,
{
    owner(op.group_id, group_id)?;
    for (chip, mut prepared) in op.chips.into_iter().enumerate() {
        if prepared.values.is_empty() {
            continue;
        }
        let result = read(chip, &prepared.offsets, &mut prepared.values).and_then(|()| {
            prepared
                .values
                .iter()
                .try_for_each(|&value| decode(value).map(|_| ()))
        });
        for (value, attach) in prepared.values.into_iter().zip(prepared.attachments) {
            let value = match &result {
                Ok(()) => decode(value),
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
    op: SysGPIOSetOperation<A>,
    mut write: W,
    mut callback: F,
) -> GPIOResult<()>
where
    F: FnMut(GPIOResult<()>, A),
    W: FnMut(usize, &[u32], &[ffi::gpiod_line_value]) -> GPIOResult<()>,
{
    owner(op.group_id, group_id)?;
    for (chip, prepared) in op.chips.into_iter().enumerate() {
        if prepared.values.is_empty() {
            continue;
        }
        let result = write(chip, &prepared.offsets, &prepared.values);
        for attach in prepared.attachments {
            callback(result.clone(), attach);
        }
        result?;
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn invalid_native_read_fails_whole_chip_and_duplicate_preserves_attachment() {
    let mut op = SysGPIOGetOperation::new(1, 2);
    op.chips[0]
        .put(0, encode(PinValue::Inactive), "original")
        .unwrap();
    op.chips[0]
        .put(2, encode(PinValue::Inactive), "other")
        .unwrap();
    assert_eq!(
        op.chips[0]
            .put(0, encode(PinValue::Active), "duplicate")
            .unwrap_err()
            .kind,
        GPIOErrorKind::DuplicatePin
    );
    op.chips[1]
        .put(1, encode(PinValue::Inactive), "later chip")
        .unwrap();
    let mut seen = Vec::new();
    let error = get(
        1,
        op,
        |chip, offsets, values| {
            assert_eq!(chip, 0, "later chips must not execute after a failed read");
            assert_eq!(offsets, &[0, 2]);
            values.copy_from_slice(&[
                encode(PinValue::Active),
                ffi::gpiod_line_value_GPIOD_LINE_VALUE_ERROR,
            ]);
            Ok(())
        },
        |result, attach| {
            assert_eq!(result.unwrap_err().kind, GPIOErrorKind::Internal);
            seen.push(attach);
        },
    )
    .unwrap_err();
    assert_eq!(error.kind, GPIOErrorKind::Internal);
    assert_eq!(seen, ["original", "other"]);
}
