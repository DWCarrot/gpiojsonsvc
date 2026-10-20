//! Shared pure planning and callback fanout. Plans own no GPIO resources.
use super::compiled::*;
use super::*;
use std::collections::BTreeMap;
use std::collections::HashSet;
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
    pub(crate) fn finish(self, catalog: &Catalog) -> GPIOResult<(Arc<Layout>, Vec<A>)> {
        if self.catalog.id != catalog.id {
            return Err(GPIOError::new(GPIOErrorKind::WrongDevice, "init"));
        }
        if self.entries.is_empty() {
            return Err(GPIOError::new(GPIOErrorKind::InvalidArgument, "empty init"));
        }
        let mut layout = Layout {
            id: next_id()?,
            entries: Vec::new(),
            devices: Vec::new(),
            names: BTreeMap::new(),
        };
        let mut attachments = Vec::new();
        for (name, location, options, attach) in self.entries {
            let chip = match layout.devices.iter().position(|d| d == &location.device) {
                Some(i) => i,
                None => {
                    layout.devices.push(location.device.clone());
                    layout.devices.len() - 1
                }
            };
            layout.names.insert(name.clone(), layout.entries.len());
            layout.entries.push(Entry {
                name,
                location,
                chip,
                options,
            });
            attachments.push(attach);
        }
        Ok((Arc::new(layout), attachments))
    }
}
impl<P, A> InitOperation<A> for InitPlan<P, A> {
    fn input(&mut self, name: &str, options: InputOptions, attach: A) -> GPIOResult<()> {
        self.append(name, Options::Input(options), attach)
    }
    fn output(&mut self, name: &str, options: OutputOptions, attach: A) -> GPIOResult<()> {
        self.append(name, Options::Output(options), attach)
    }
}
pub struct GetPlan<P, A> {
    pub(crate) layout: Arc<Layout>,
    items: Vec<(usize, A)>,
    marker: PhantomData<P>,
}
pub struct SetPlan<P, A> {
    pub(crate) layout: Arc<Layout>,
    items: Vec<(usize, PinValue, A)>,
    marker: PhantomData<P>,
}
impl<P, A> GetPlan<P, A> {
    pub(crate) fn new(layout: Arc<Layout>) -> Self {
        Self {
            layout,
            items: Vec::new(),
            marker: PhantomData,
        }
    }
}
impl<P, A> SetPlan<P, A> {
    pub(crate) fn new(layout: Arc<Layout>) -> Self {
        Self {
            layout,
            items: Vec::new(),
            marker: PhantomData,
        }
    }
}
impl<P: PlanPin, A> GetOperation<A> for GetPlan<P, A> {
    type Pin = P;
    fn put(&mut self, pin: &P, attach: A) -> GPIOResult<()> {
        let slot = self.layout.check(pin, Some(false))?;
        self.items.push((slot, attach));
        Ok(())
    }
    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}
impl<P: PlanPin, A> SetOperation<A> for SetPlan<P, A> {
    type Pin = P;
    fn put(&mut self, pin: &P, value: PinValue, attach: A) -> GPIOResult<()> {
        let slot = self.layout.check(pin, Some(true))?;
        if self.items.iter().any(|(s, v, _)| *s == slot && *v != value) {
            return Err(GPIOError::new(GPIOErrorKind::ConflictingWrite, "set")
                .pin(&self.layout.entries[slot].name));
        }
        self.items.push((slot, value, attach));
        Ok(())
    }
    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}
fn owner(layout: &Layout, group: &Layout) -> GPIOResult<()> {
    if layout.id != group.id {
        Err(GPIOError::new(GPIOErrorKind::WrongGroup, "batch"))
    } else {
        Ok(())
    }
}
pub(crate) fn get<P, A, F, R>(
    group: &Layout,
    op: GetPlan<P, A>,
    mut read: R,
    mut callback: F,
) -> GPIOResult<()>
where
    F: FnMut(GPIOResult<PinValue>, A),
    R: FnMut(usize, &[usize]) -> GPIOResult<Vec<PinValue>>,
{
    owner(&op.layout, group)?;
    let mut chips: Vec<Vec<(usize, A)>> = (0..group.devices.len()).map(|_| Vec::new()).collect();
    for (slot, a) in op.items {
        chips[group.entries[slot].chip].push((slot, a));
    }
    for (chip, items) in chips.into_iter().enumerate() {
        if items.is_empty() {
            continue;
        }
        let mut seen = HashSet::new();
        let slots: Vec<_> = items
            .iter()
            .map(|e| e.0)
            .filter(|s| seen.insert(*s))
            .collect();
        let result = read(chip, &slots).and_then(|values| {
            if values.len() == slots.len() {
                Ok(values)
            } else {
                Err(GPIOError::new(GPIOErrorKind::Internal, "read length"))
            }
        });
        match result {
            Ok(values) => {
                for (slot, a) in items {
                    let index = slots.iter().position(|s| *s == slot).unwrap();
                    callback(Ok(values[index]), a);
                }
            }
            Err(error) => {
                for (_, a) in items {
                    callback(Err(error.clone()), a);
                }
                return Err(error);
            }
        }
    }
    Ok(())
}
pub(crate) fn set<P, A, F, W>(
    group: &Layout,
    op: SetPlan<P, A>,
    mut write: W,
    mut callback: F,
) -> GPIOResult<()>
where
    F: FnMut(GPIOResult<()>, A),
    W: FnMut(usize, &[(usize, PinValue)]) -> GPIOResult<()>,
{
    owner(&op.layout, group)?;
    let mut chips: Vec<Vec<(usize, PinValue, A)>> =
        (0..group.devices.len()).map(|_| Vec::new()).collect();
    for (slot, value, a) in op.items {
        chips[group.entries[slot].chip].push((slot, value, a));
    }
    for (chip, items) in chips.into_iter().enumerate() {
        if items.is_empty() {
            continue;
        }
        let mut seen = HashSet::new();
        let writes: Vec<_> = items
            .iter()
            .map(|(s, v, _)| (*s, *v))
            .filter(|(s, _)| seen.insert(*s))
            .collect();
        let result = write(chip, &writes);
        for (_, _, a) in items {
            callback(result.clone(), a);
        }
        result?;
    }
    Ok(())
}
