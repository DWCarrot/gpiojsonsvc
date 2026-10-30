use super::state::SessionError;
use crate::gpio::GPIOError;
use crate::gpio::GPIOErrorKind;
use crate::gpio::GPIOGroup;
use crate::gpio::GPIOPin;
use crate::gpio::GetOperation;
use crate::gpio::PinValue;
use crate::gpio::SetOperation;
use crate::protocol::request::TargetSelector;
use crate::protocol::request::validate_pin_name;
use crate::protocol::response::PinValuePayload;

fn pin_error(name: &str, error: GPIOError) -> SessionError<'_> {
    match error.kind {
        GPIOErrorKind::UnknownPin => SessionError::UnknownTarget { target: name },
        GPIOErrorKind::NotReadable => SessionError::TargetNotReadable { target: name },
        GPIOErrorKind::NotWritable => SessionError::TargetNotWritable { target: name },
        GPIOErrorKind::DuplicatePin => {
            SessionError::InvalidParameters(format!("duplicate pin `{name}`"))
        }
        _ => SessionError::GPIO(error),
    }
}

pub fn execute_get<'a, G: GPIOGroup>(
    group: &G,
    target: &'a TargetSelector,
) -> Result<PinValuePayload, SessionError<'a>> {
    let names = target.as_slice();
    if let [name] = names {
        validate_pin_name(name).map_err(SessionError::InvalidParameters)?;
        let pin = group.pin(name).map_err(|e| pin_error(name, e))?;
        if !pin.readable() {
            return Err(SessionError::TargetNotReadable { target: name });
        }
        let value = u8::from(group.get(&pin).map_err(|e| pin_error(name, e))? == PinValue::Active);
        return Ok(match target {
            TargetSelector::Single(_) => PinValuePayload::Value(value),
            TargetSelector::Multiple(_) => PinValuePayload::Values(vec![value]),
        });
    }
    if names.is_empty() {
        return Err(SessionError::InvalidParameters(
            "target list must not be empty".into(),
        ));
    }
    let mut values = vec![0; names.len()];
    let mut op = group.new_get_op();
    for (slot, name) in names.iter().enumerate() {
        validate_pin_name(name).map_err(SessionError::InvalidParameters)?;
        let pin = group.pin(name).map_err(|e| pin_error(name, e))?;
        op.put(group, &pin, slot).map_err(|e| pin_error(name, e))?;
    }
    group.get_batch(op, |result, slot| {
        if let Ok(value) = result {
            values[slot] = u8::from(value == PinValue::Active);
        }
    })?;
    Ok(PinValuePayload::Values(values))
}

pub enum PreparedSet<S: SetOperation<()>> {
    Single(S::Pin, PinValue),
    Batch(S),
}

fn prepare_write<'a, G: GPIOGroup>(
    group: &G,
    name: &'a str,
    value: u8,
) -> Result<(G::Pin, PinValue), SessionError<'a>> {
    validate_pin_name(name).map_err(SessionError::InvalidParameters)?;
    if value > 1 {
        return Err(SessionError::InvalidParameters(format!(
            "pin `{name}` value must be 0 or 1"
        )));
    }
    let pin = group.pin(name).map_err(|e| pin_error(name, e))?;
    if !pin.writable() {
        return Err(SessionError::TargetNotWritable { target: name });
    }
    Ok((
        pin,
        if value == 1 {
            PinValue::Active
        } else {
            PinValue::Inactive
        },
    ))
}

pub fn prepare_set<'a, G: GPIOGroup, I: IntoIterator<Item = (&'a str, u8)>>(
    group: &G,
    writes: I,
) -> Result<PreparedSet<G::Set<()>>, SessionError<'a>> {
    let mut writes = writes.into_iter().peekable();
    let Some((name, value)) = writes.next() else {
        return Err(SessionError::InvalidParameters(
            "set target must not be empty".into(),
        ));
    };
    let (pin, value) = prepare_write(group, name, value)?;
    if writes.peek().is_none() {
        return Ok(PreparedSet::Single(pin, value));
    }
    let mut op = group.new_set_op();
    op.put(group, &pin, value, ())
        .map_err(|e| pin_error(name, e))?;
    for (name, value) in writes {
        let (pin, value) = prepare_write(group, name, value)?;
        op.put(group, &pin, value, ())
            .map_err(|e| pin_error(name, e))?;
    }
    Ok(PreparedSet::Batch(op))
}

pub fn apply_set<G: GPIOGroup>(
    group: &G,
    op: PreparedSet<G::Set<()>>,
) -> Result<(), SessionError<'static>> {
    match op {
        PreparedSet::Single(pin, value) => group.set(&pin, value)?,
        PreparedSet::Batch(op) => group.set_batch(op, |_, ()| {})?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::apply_set;
    use super::execute_get;
    use super::prepare_set;
    use crate::config::GPIODPinSpec;
    use crate::gpio::EdgeEvent;
    use crate::gpio::GPIODevice;
    use crate::gpio::GPIOGroup;
    use crate::gpio::GPIOResult;
    use crate::gpio::GetOperation;
    use crate::gpio::InitOperation;
    use crate::gpio::InputOptions;
    use crate::gpio::OutputOptions;
    use crate::gpio::PinValue;
    use crate::gpio::SetOperation;
    use crate::gpio::mock::MockFixture;
    use crate::gpio::mock::MockGPIODevice;
    use crate::gpio::mock::MockGPIOGroup;
    use crate::gpio::mock::MockGPIOPin;
    use crate::protocol::request::TargetSelector;
    use crate::protocol::response::PinValuePayload;
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::marker::PhantomData;
    use std::task::Context;
    use std::task::Poll;

    // Fails if a one-pin session operation even constructs a batch wrapper.
    struct SingleOnlyGroup {
        inner: MockGPIOGroup,
        reads: Cell<usize>,
        writes: Cell<usize>,
    }

    struct NoBatch<A>(PhantomData<A>);

    impl<A> GetOperation<A> for NoBatch<A> {
        type Pin = MockGPIOPin;
        type Group = SingleOnlyGroup;

        fn put(&mut self, _: &SingleOnlyGroup, _: &MockGPIOPin, _: A) -> GPIOResult<()> {
            panic!("unexpected get builder")
        }

        fn is_empty(&self) -> bool {
            true
        }
    }

    impl<A> SetOperation<A> for NoBatch<A> {
        type Pin = MockGPIOPin;
        type Group = SingleOnlyGroup;

        fn put(
            &mut self,
            _: &SingleOnlyGroup,
            _: &MockGPIOPin,
            _: PinValue,
            _: A,
        ) -> GPIOResult<()> {
            panic!("unexpected set builder")
        }

        fn is_empty(&self) -> bool {
            true
        }
    }

    impl GPIOGroup for SingleOnlyGroup {
        type Pin = MockGPIOPin;
        type Get<A> = NoBatch<A>;
        type Set<A> = NoBatch<A>;

        fn pin(&self, name: &str) -> GPIOResult<Self::Pin> {
            self.inner.pin(name)
        }

        fn new_get_op<A>(&self) -> Self::Get<A> {
            panic!("single get must not construct a batch")
        }

        fn new_set_op<A>(&self) -> Self::Set<A> {
            panic!("single set must not construct a batch")
        }

        fn get(&self, pin: &Self::Pin) -> GPIOResult<PinValue> {
            self.reads.set(self.reads.get() + 1);
            self.inner.get(pin)
        }

        fn set(&self, pin: &Self::Pin, value: PinValue) -> GPIOResult<()> {
            self.writes.set(self.writes.get() + 1);
            self.inner.set(pin, value)
        }

        fn get_batch<A, F>(&self, _: Self::Get<A>, _: F) -> GPIOResult<()>
        where
            F: FnMut(GPIOResult<PinValue>, A),
        {
            panic!("unexpected batch get")
        }

        fn set_batch<A, F>(&self, _: Self::Set<A>, _: F) -> GPIOResult<()>
        where
            F: FnMut(GPIOResult<()>, A),
        {
            panic!("unexpected batch set")
        }

        fn poll_events(
            &mut self,
            cx: &mut Context<'_>,
            limit: usize,
        ) -> Poll<GPIOResult<Vec<EdgeEvent<Self::Pin>>>> {
            self.inner.poll_events(cx, limit)
        }
    }

    #[test]
    fn single_requests_and_sequence_steps_do_not_construct_batches() {
        use super::super::sequence::PendingSetSequence;
        use crate::protocol::request::SetStepRequest;
        use tokio::time::Instant;

        let mappings = ["IN", "OUT"]
            .into_iter()
            .enumerate()
            .map(|(line, name)| {
                (
                    name.to_owned(),
                    GPIODPinSpec {
                        id: line as u32,
                        device: "chip".into(),
                        line: line as u32,
                    },
                )
            })
            .collect();
        let (device, _) = MockGPIODevice::new(
            &mappings,
            MockFixture {
                chips: BTreeMap::from([("chip".into(), vec![PinValue::Active; 2])]),
            },
        )
        .unwrap();
        let mut init = device.new_init_op();
        init.input("IN", InputOptions::default(), ()).unwrap();
        init.output("OUT", OutputOptions::default(), ()).unwrap();
        let group = SingleOnlyGroup {
            inner: device.create(init, "single", |_, ()| {}).unwrap(),
            reads: Cell::new(0),
            writes: Cell::new(0),
        };
        assert!(matches!(
            execute_get(&group, &TargetSelector::Single("IN".into())).unwrap(),
            PinValuePayload::Value(1)
        ));
        assert!(
            matches!(execute_get(&group, &TargetSelector::Multiple(vec!["IN".into()])).unwrap(), PinValuePayload::Values(v) if v == [1])
        );
        let op = prepare_set(&group, [("OUT", 1)]).unwrap();
        assert_eq!(group.writes.get(), 0);
        apply_set(&group, op).unwrap();
        let steps: Vec<SetStepRequest> =
            serde_json::from_str(r#"[{"OUT":0},{"lag":1,"OUT":1}]"#).unwrap();
        let compiled = PendingSetSequence::compile_steps(&group, &steps).unwrap();
        assert_eq!(group.writes.get(), 1);
        let mut pending = PendingSetSequence::start(0, "sequence".into(), compiled, Instant::now());
        while let Some(op) = pending.take_operation() {
            apply_set(&group, op).unwrap();
        }
        assert_eq!(group.reads.get(), 2);
        assert_eq!(group.writes.get(), 3);
    }
}
