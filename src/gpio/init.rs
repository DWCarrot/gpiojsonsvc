//! Shared pure initialization compiler; backend operation types own this data.
use crate::gpio::GPIOError;
use crate::gpio::GPIOErrorKind;
use crate::gpio::GPIOResult;
use crate::gpio::InitOperation;
use crate::gpio::InputOptions;
use crate::gpio::OutputOptions;
use crate::gpio::compiled::Catalog;
use crate::gpio::compiled::Options;
use crate::gpio::compiled::PinLocation;
use std::marker::PhantomData;
use std::sync::Arc;

pub struct InitPlan<P, A> {
    pub(crate) catalog: Arc<Catalog>,
    entries: Vec<(String, PinLocation, Options, A)>,
    marker: PhantomData<P>,
}

impl<P, A> InitPlan<P, A> {
    pub(crate) fn new(catalog: Arc<Catalog>) -> Self {
        Self {
            catalog,
            entries: Vec::new(),
            marker: PhantomData,
        }
    }

    fn append(&mut self, name: &str, options: Options, attach: A) -> GPIOResult<()> {
        let location = self
            .catalog
            .pins
            .get(name)
            .ok_or_else(|| GPIOError::new(GPIOErrorKind::UnmappedPin, "init").pin(name))?;
        if self.entries.iter().any(|e| &e.1 == location) {
            return Err(GPIOError::new(GPIOErrorKind::DuplicateLocation, "init").pin(name));
        }
        self.entries
            .push((name.to_owned(), location.clone(), options, attach));
        Ok(())
    }

    pub(crate) fn finish(self, catalog: &Catalog) -> GPIOResult<Vec<InitChip<A>>> {
        if self.catalog.id != catalog.id {
            return Err(GPIOError::new(GPIOErrorKind::WrongDevice, "init"));
        }
        if self.entries.is_empty() {
            return Err(GPIOError::new(GPIOErrorKind::InvalidArgument, "empty init"));
        }
        let mut chips: Vec<InitChip<A>> = Vec::new();
        for (name, location, options, attach) in self.entries {
            let index = match chips.iter().position(|chip| chip.device == location.device) {
                Some(index) => index,
                None => {
                    chips.push(InitChip {
                        device: location.device,
                        lines: Vec::new(),
                    });
                    chips.len() - 1
                }
            };
            chips[index].lines.push(InitLine {
                name,
                offset: location.offset,
                options,
                attach,
            });
        }
        Ok(chips)
    }
}

pub(crate) struct InitChip<A> {
    pub device: String,
    pub lines: Vec<InitLine<A>>,
}

pub(crate) struct InitLine<A> {
    pub name: String,
    pub offset: u32,
    pub options: Options,
    pub attach: A,
}

impl<P, A> InitOperation<A> for InitPlan<P, A> {
    fn input(&mut self, name: &str, options: InputOptions, attach: A) -> GPIOResult<()> {
        self.append(name, Options::Input(options), attach)
    }

    fn output(&mut self, name: &str, options: OutputOptions, attach: A) -> GPIOResult<()> {
        self.append(name, Options::Output(options), attach)
    }
}
