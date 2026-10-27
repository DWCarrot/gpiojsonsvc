use super::state::SessionError;
use crate::gpio::*;
use crate::protocol::request::TargetSelector;
use crate::protocol::response::PinValuePayload;

fn pin_error(name: &str, error: GPIOError) -> SessionError<'_> {
    match error.kind {
        GPIOErrorKind::UnknownPin => SessionError::UnknownTarget { target: name },
        GPIOErrorKind::NotReadable => SessionError::TargetNotReadable { target: name },
        GPIOErrorKind::NotWritable => SessionError::TargetNotWritable { target: name },
        _ => SessionError::GPIO(error),
    }
}

pub fn compile_get_batch<'a, G: GPIOGroup, I: IntoIterator<Item = &'a str>>(
    group: &G,
    names: I,
) -> Result<G::Get<Vec<usize>>, SessionError<'a>> {
    let mut destinations: std::collections::HashMap<G::Pin, usize> =
        std::collections::HashMap::new();
    let mut targets: Vec<(G::Pin, Vec<usize>, &str)> = Vec::new();
    for (slot, name) in names.into_iter().enumerate() {
        crate::protocol::request::validate_pin_name(name)
            .map_err(SessionError::InvalidParameters)?;
        let pin = group.pin(name).map_err(|e| pin_error(name, e))?;
        if let Some(&index) = destinations.get(&pin) {
            targets[index].1.push(slot);
        } else {
            destinations.insert(pin.clone(), targets.len());
            targets.push((pin, vec![slot], name));
        }
    }
    let mut op = group.new_get_op();
    for (pin, slots, name) in targets {
        op.put(group, &pin, slots).map_err(|e| pin_error(name, e))?;
    }
    Ok(op)
}

pub fn compile_set_batch<'a, G: GPIOGroup, I: IntoIterator<Item = (&'a str, u8)>>(
    group: &G,
    writes: I,
) -> Result<G::Set<()>, SessionError<'a>> {
    let mut op = group.new_set_op();
    for (name, value) in writes {
        crate::protocol::request::validate_pin_name(name)
            .map_err(SessionError::InvalidParameters)?;
        if value > 1 {
            return Err(SessionError::InvalidParameters(format!(
                "pin `{name}` value must be 0 or 1"
            )));
        }
        let pin = group.pin(name).map_err(|e| pin_error(name, e))?;
        op.put(
            group,
            &pin,
            if value == 1 {
                PinValue::Active
            } else {
                PinValue::Inactive
            },
            (),
        )
        .map_err(|e| pin_error(name, e))?;
    }
    Ok(op)
}

#[derive(Debug, Clone, Copy)]
pub enum GetResultSize {
    Single,
    Multiple(usize),
}

impl From<&TargetSelector> for GetResultSize {
    fn from(t: &TargetSelector) -> Self {
        match t {
            TargetSelector::Single(_) => Self::Single,
            TargetSelector::Multiple(n) => Self::Multiple(n.len()),
        }
    }
}

pub fn apply_get_batch<G: GPIOGroup>(
    group: &G,
    op: G::Get<Vec<usize>>,
    size: GetResultSize,
) -> Result<PinValuePayload, SessionError<'static>> {
    let mut values = vec![
        0;
        match size {
            GetResultSize::Single => 1,
            GetResultSize::Multiple(n) => n,
        }
    ];
    group.get_batch(op, |r, slots| {
        if let Ok(v) = r {
            for slot in slots {
                values[slot] = if v == PinValue::Active { 1 } else { 0 };
            }
        }
    })?;
    Ok(match size {
        GetResultSize::Single => PinValuePayload::Value(values[0]),
        GetResultSize::Multiple(_) => PinValuePayload::Values(values),
    })
}

pub fn apply_set_batch<G: GPIOGroup>(
    group: &G,
    op: G::Set<()>,
) -> Result<(), SessionError<'static>> {
    group.set_batch(op, |_, ()| {})?;
    Ok(())
}
