use super::mock::*;
use super::*;
use crate::config::GPIODPinSpec;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::task::Context;
use std::task::Poll;
use std::task::Wake;
use std::task::Waker;

fn fixture() -> (MockGPIODevice, MockProbe) {
    let mappings = [
        ("A", "chip0", 0),
        ("B", "chip1", 1),
        ("IN", "chip0", 2),
        ("alias", "chip0", 0),
        ("opaque key", "chip0", 3),
    ]
    .into_iter()
    .map(|(name, device, line)| {
        (
            name.to_owned(),
            GPIODPinSpec {
                id: 99,
                device: device.into(),
                line,
            },
        )
    })
    .collect();
    MockGPIODevice::new(
        &mappings,
        MockFixture {
            chips: [
                ("chip0", vec![PinValue::Inactive; 4]),
                ("chip1", vec![PinValue::Inactive; 4]),
            ]
            .into_iter()
            .map(|(p, v)| (PathBuf::from(p), v))
            .collect(),
        },
    )
    .unwrap()
}

fn outputs(device: &MockGPIODevice) -> MockGPIOGroup {
    let mut op = device.new_init_op::<()>();
    op.output("A", OutputOptions::default(), ()).unwrap();
    op.output("B", OutputOptions::default(), ()).unwrap();
    device.create(op, "test", |_, ()| {}).unwrap()
}

fn injected() -> GPIOError {
    GPIOError::new(GPIOErrorKind::Io, "injected")
}

#[test]
fn exact_names_aliases_and_group_identity() {
    let (d, p) = fixture();
    let g = outputs(&d);
    assert_eq!(g.pin("alias").unwrap_err().kind, GPIOErrorKind::UnknownPin);
    assert!(g.pin("a").is_err());
    let pin = g.pin("A").unwrap();
    let mut stale = g.new_set_op();
    stale.put(&g, &pin, PinValue::Active, ()).unwrap();
    drop(g);
    let g = outputs(&d);
    assert_ne!(g.pin("A").unwrap(), pin);
    assert_eq!(
        g.set(&pin, PinValue::Active).unwrap_err().kind,
        GPIOErrorKind::WrongGroup
    );
    assert_eq!(
        g.set_batch(stale, |_, ()| panic!()).unwrap_err().kind,
        GPIOErrorKind::WrongGroup
    );
    assert_eq!(d.inspect(&["alias", "A", "alias"]).unwrap().len(), 2);
    assert!(p.snapshot().lines["A"].info.used);
}

#[test]
fn weak_mock_pins_and_plans_survive_release_without_reusing_identity() {
    use std::collections::HashMap;

    let (device, probe) = fixture();
    let group = outputs(&device);
    let pin = group.pin("A").unwrap();
    let lookup = HashMap::from([(pin.clone(), "original")]);
    let mut retained = group.new_set_op();
    retained.put(&group, &pin, PinValue::Active, ()).unwrap();
    drop(group);

    assert_eq!(lookup.get(&pin), Some(&"original"));
    assert!(!probe.snapshot().lines["A"].info.used);
    assert!(probe.take_operations().iter().any(|op| {
        matches!(&op.kind, MockOperationKind::Dropped { pins } if pins.contains(&pin))
    }));

    let replacement = outputs(&device);
    let new_pin = replacement.pin("A").unwrap();
    assert!(!lookup.contains_key(&new_pin));
    assert_eq!(
        replacement
            .set_batch(retained, |_, ()| panic!("foreign callback"))
            .unwrap_err()
            .kind,
        GPIOErrorKind::WrongGroup
    );
    assert_eq!(
        replacement
            .new_set_op()
            .put(&replacement, &pin, PinValue::Active, ())
            .unwrap_err()
            .kind,
        GPIOErrorKind::WrongGroup
    );
    assert_eq!(
        probe
            .fail_next(FailurePoint::EventRead(pin), injected())
            .unwrap_err()
            .kind,
        GPIOErrorKind::WrongGroup
    );
}

#[test]
fn failed_append_and_duplicate_write_preserve_plan() {
    let (d, p) = fixture();
    let g = outputs(&d);
    p.take_operations();
    let mut op = g.new_set_op();
    op.put(&g, &g.pin("A").unwrap(), PinValue::Active, 0)
        .unwrap();
    assert_eq!(
        op.put(&g, &g.pin("A").unwrap(), PinValue::Inactive, 1)
            .unwrap_err()
            .kind,
        GPIOErrorKind::DuplicatePin
    );
    let (other_device, _) = fixture();
    let other = outputs(&other_device);
    assert_eq!(
        op.put(&other, &other.pin("A").unwrap(), PinValue::Active, 2)
            .unwrap_err()
            .kind,
        GPIOErrorKind::WrongGroup
    );
    assert!(p.take_operations().is_empty());
    let mut called = Vec::new();
    g.set_batch(op, |r, a| {
        r.unwrap();
        called.push(a)
    })
    .unwrap();
    assert_eq!(called, vec![0]);
    assert_eq!(
        p.snapshot().lines["A"].logical_value,
        Some(PinValue::Active)
    );
}

#[test]
fn init_wrong_catalog_duplicate_and_empty_fail_before_acquisition() {
    let (d, p) = fixture();
    let (other, _) = fixture();
    let mut op = d.new_init_op();
    op.output("A", OutputOptions::default(), ()).unwrap();
    assert_eq!(
        op.output("alias", OutputOptions::default(), ())
            .unwrap_err()
            .kind,
        GPIOErrorKind::DuplicateLocation
    );
    assert!(other.create(op, "test", |_, ()| panic!()).is_err());
    assert!(
        d.create(d.new_init_op::<()>(), "test", |_, ()| panic!())
            .is_err()
    );
    assert!(p.take_operations().is_empty());
}

#[test]
fn later_chip_create_failure_releases_earlier_chip_without_callbacks() {
    let (d, p) = fixture();
    p.fail_next(FailurePoint::CreateChip("chip1".into()), injected())
        .unwrap();
    let mut op = d.new_init_op();
    for name in ["A", "B"] {
        op.output(name, OutputOptions::default(), ()).unwrap();
    }
    assert!(d.create(op, "test", |_, ()| panic!()).is_err());
    assert!(!p.snapshot().lines["A"].info.used);
    let _g = outputs(&d);
}

#[test]
fn batch_failure_reports_attachments_and_retains_earlier_writes() {
    let (d, p) = fixture();
    let g = outputs(&d);
    let mut op = g.new_set_op();
    for (name, a) in [("B", 3), ("A", 1)] {
        op.put(&g, &g.pin(name).unwrap(), PinValue::Active, a)
            .unwrap();
    }
    p.fail_next(FailurePoint::SetChip("chip1".into()), injected())
        .unwrap();
    let mut seen = Vec::new();
    assert!(g.set_batch(op, |r, a| seen.push((a, r.is_ok()))).is_err());
    assert_eq!(seen, vec![(1, true), (3, false)]);
    assert_eq!(
        p.snapshot().lines["A"].logical_value,
        Some(PinValue::Active)
    );
    assert_eq!(p.snapshot().lines["B"].logical_value, None);
}

#[test]
fn duplicate_get_is_rejected_and_non_send_attachments_work() {
    let (d, p) = fixture();
    let mut init = d.new_init_op();
    let rc = std::rc::Rc::new(5);
    init.input("IN", InputOptions::default(), &rc).unwrap();
    let g = d
        .create(init, "test", |_, a| assert!(std::rc::Rc::ptr_eq(a, &rc)))
        .unwrap();
    let mut op = g.new_get_op();
    op.put(&g, &g.pin("IN").unwrap(), &rc).unwrap();
    assert_eq!(
        op.put(&g, &g.pin("IN").unwrap(), &rc).unwrap_err().kind,
        GPIOErrorKind::DuplicatePin
    );
    let mut count = 0;
    g.get_batch(op, |r, a| {
        assert_eq!(r.unwrap(), PinValue::Inactive);
        assert_eq!(**a, 5);
        count += 1
    })
    .unwrap();
    assert_eq!(count, 1);
    let operations = p.take_operations();
    assert!(
        operations
            .iter()
            .any(|op| matches!(&op.kind,MockOperationKind::Get{pins,..} if pins.len()==1))
    );
    assert_eq!(
        g.set(&g.pin("IN").unwrap(), PinValue::Active)
            .unwrap_err()
            .kind,
        GPIOErrorKind::NotWritable
    );
}

#[test]
fn defaults_omitted_initial_inspection_and_drop_records() {
    let (d, p) = fixture();
    let g = outputs(&d);
    let s = p.snapshot();
    assert_eq!(s.lines["A"].logical_value, None);
    assert_eq!(s.lines["A"].info.drive, Some(Drive::PushPull));
    assert_eq!(
        d.inspect(&["A"]).unwrap()[0].consumer.as_deref(),
        Some("test")
    );
    g.set(&g.pin("A").unwrap(), PinValue::Active).unwrap();
    let pin = g.pin("A").unwrap();
    drop(g);
    let ops = p.take_operations();
    let set = ops
        .iter()
        .position(|o| {
            matches!(
                &o.kind,
                MockOperationKind::SetComplete { result: Ok(()), .. }
            )
        })
        .unwrap();
    let dropped = ops
        .iter()
        .position(|o| matches!(&o.kind,MockOperationKind::Dropped{pins} if pins.contains(&pin)))
        .unwrap();
    assert!(set < dropped);
}

struct WakeCount(AtomicUsize);

impl Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn event_wait_cancellation_bounded_owned_batches_polarity_and_failure() {
    let (d, p) = fixture();
    let mut op = d.new_init_op();
    op.input(
        "IN",
        InputOptions {
            active_low: true,
            edge: Some(EdgeDetection::Both),
            ..Default::default()
        },
        (),
    )
    .unwrap();
    let mut g = d.create(op, "events", |_, ()| {}).unwrap();
    let wake = Arc::new(WakeCount(AtomicUsize::new(0)));
    let waker = Waker::from(wake.clone());
    let mut cx = Context::from_waker(&waker);
    assert!(g.poll_events(&mut cx, 1).is_pending());
    p.set_input("IN", PinValue::Active).unwrap();
    p.set_input("IN", PinValue::Inactive).unwrap();
    assert!(wake.0.load(Ordering::SeqCst) > 0);
    let Poll::Ready(Ok(events)) = g.poll_events(&mut cx, 1) else {
        panic!()
    };
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, EdgeKind::Falling);
    let pin = events[0].pin.clone();
    let Poll::Ready(Ok(events)) = g.poll_events(&mut cx, 1) else {
        panic!()
    };
    assert_eq!(events[0].kind, EdgeKind::Rising);
    assert!(matches!(g.poll_events(&mut cx, 0), Poll::Ready(Err(_))));
    assert!(g.poll_events(&mut cx, 1).is_pending());
    p.fail_next(FailurePoint::EventRead(pin), injected())
        .unwrap();
    assert!(matches!(g.poll_events(&mut cx, 1), Poll::Ready(Err(_))));
    assert!(g.poll_events(&mut cx, 1).is_pending());
    assert!(g.get(&events[0].pin).is_ok());
}

#[test]
fn resolve_all_inspection_names_before_io_failure() {
    let (d, p) = fixture();
    p.fail_next(FailurePoint::InspectChip("chip0".into()), injected())
        .unwrap();
    assert_eq!(
        d.inspect(&["A", "missing"]).unwrap_err().kind,
        GPIOErrorKind::UnmappedPin
    );
    assert_eq!(d.inspect(&["A"]).unwrap_err().operation, "injected");
}

#[test]
fn empty_batches_wrong_modes_and_failed_get_callbacks() {
    let (d, p) = fixture();
    let g = outputs(&d);
    p.take_operations();
    g.get_batch(g.new_get_op::<()>(), |_, ()| panic!()).unwrap();
    g.set_batch(g.new_set_op::<()>(), |_, ()| panic!()).unwrap();
    assert!(p.take_operations().is_empty());
    assert_eq!(
        g.get(&g.pin("A").unwrap()).unwrap_err().kind,
        GPIOErrorKind::NotReadable
    );
    drop(g);
    let mut init = d.new_init_op();
    for name in ["IN", "B"] {
        init.input(name, InputOptions::default(), ()).unwrap();
    }
    let g = d.create(init, "get", |_, ()| {}).unwrap();
    p.fail_next(FailurePoint::GetChip("chip0".into()), injected())
        .unwrap();
    let mut op = g.new_get_op();
    op.put(&g, &g.pin("B").unwrap(), 2).unwrap();
    op.put(&g, &g.pin("IN").unwrap(), 0).unwrap();
    assert_eq!(
        op.put(&g, &g.pin("IN").unwrap(), 1).unwrap_err().kind,
        GPIOErrorKind::DuplicatePin
    );
    let mut seen = Vec::new();
    assert!(
        g.get_batch(op, |r, a| {
            assert!(r.is_err());
            seen.push(a);
        })
        .is_err()
    );
    assert_eq!(seen, vec![0]);
}

#[test]
fn observer_and_batch_callbacks_can_inspect_state_without_holding_state_lock() {
    let (d, p) = fixture();
    let g = outputs(&d);
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let collected = seen.clone();
    let observer_probe = p.clone();
    p.set_observer(Some(Box::new(move |op| {
        let _snapshot = observer_probe.snapshot();
        collected.lock().unwrap().push(op.sequence);
    }))); // clear below to release the retained probe
    let mut set = g.new_set_op();
    set.put(&g, &g.pin("A").unwrap(), PinValue::Active, ())
        .unwrap();
    let mut count = 0;
    g.set_batch(set, |r, ()| {
        r.unwrap();
        assert_eq!(
            p.snapshot().lines["A"].logical_value,
            Some(PinValue::Active)
        );
        count += 1;
    })
    .unwrap();
    assert_eq!(count, 1);
    drop(g);
    p.set_observer(None);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert!(seen.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn panic_in_init_callback_releases_requests_and_cloned_device_shares_catalog() {
    let (d, p) = fixture();
    let mut init = d.new_init_op();
    init.output("A", OutputOptions::default(), ()).unwrap();
    let other = d.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = other.create(init, "panic", |_, ()| panic!("callback"));
    }));
    assert!(result.is_err());
    assert!(!p.snapshot().lines["A"].info.used);
    let _g = outputs(&d);
}

#[test]
fn real_device_reports_errno_and_resolves_names_before_opening() {
    let map = std::collections::BTreeMap::from([(
        "A".into(),
        GPIODPinSpec {
            id: 0,
            device: "/no/such/gpiochip".into(),
            line: 0,
        },
    )]);
    let d = super::sys::SysGPIODevice::new(&map).unwrap();
    assert_eq!(
        d.inspect(&["A", "missing"]).unwrap_err().kind,
        GPIOErrorKind::UnmappedPin
    );
    let error = d.validate_mappings().unwrap_err();
    assert_eq!(error.kind, GPIOErrorKind::UnavailableDevice);
    assert_eq!(
        error.source.as_ref().unwrap().raw_os_error(),
        Some(nix::libc::ENOENT)
    );

    fn assert_send<T: Send>() {}
    assert_send::<super::sys::SysGPIOGroup>();
    assert_send::<super::sys::SysGPIOSetOperation<()>>();
}

#[test]
fn missing_mock_chip_and_offset_are_distinct_and_fixtures_stay_isolated() {
    let map = std::collections::BTreeMap::from([(
        "pin".into(),
        GPIODPinSpec {
            id: 0,
            device: "empty".into(),
            line: 0,
        },
    )]);
    let (d, _) = MockGPIODevice::new(
        &map,
        MockFixture {
            chips: std::collections::BTreeMap::new(),
        },
    )
    .unwrap();
    assert_eq!(
        d.validate_mappings().unwrap_err().kind,
        GPIOErrorKind::UnavailableDevice
    );
    let (d, _) = MockGPIODevice::new(
        &map,
        MockFixture {
            chips: std::collections::BTreeMap::from([("empty".into(), Vec::new())]),
        },
    )
    .unwrap();
    assert_eq!(
        d.validate_mappings().unwrap_err().kind,
        GPIOErrorKind::MissingLine
    );
    let (d, _) = fixture();
    let _g = outputs(&d);
    let (other, _) = fixture();
    let _independent = outputs(&other);
}

// This is a compile-time check of the borrowed event future as well as its owner.
#[allow(dead_code)]
fn real_poll_future_is_send(mut group: super::sys::SysGPIOGroup) {
    fn assert_send<T: Send>(_: T) {}
    assert_send(std::future::poll_fn(|cx| group.poll_events(cx, 16)));
}

#[test]
fn rejection_drops_new_attachments_and_preserves_both_plans() {
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Attachment {
        id: usize,
        dropped: Rc<RefCell<Vec<usize>>>,
    }

    impl Drop for Attachment {
        fn drop(&mut self) {
            self.dropped.borrow_mut().push(self.id);
        }
    }

    let (device, probe) = fixture();
    let mut init = device.new_init_op();
    init.input("IN", InputOptions::default(), ()).unwrap();
    init.output("A", OutputOptions::default(), ()).unwrap();
    let mut group = device.create(init, "replace", |_, ()| {}).unwrap();
    let (other_device, _) = fixture();
    let other = outputs(&other_device);
    let dropped = Rc::new(RefCell::new(Vec::new()));
    let attachment = |id| Attachment {
        id,
        dropped: dropped.clone(),
    };
    let input = group.pin("IN").unwrap();
    let output = group.pin("A").unwrap();
    let mut get = group.new_get_op();
    let mut set = group.new_set_op();
    get.put(&group, &input, attachment(0)).unwrap();
    assert_eq!(
        get.put(&group, &input, attachment(1)).unwrap_err().kind,
        GPIOErrorKind::DuplicatePin
    );
    set.put(&group, &output, PinValue::Inactive, attachment(2))
        .unwrap();
    assert_eq!(
        set.put(&group, &output, PinValue::Active, attachment(3))
            .unwrap_err()
            .kind,
        GPIOErrorKind::DuplicatePin
    );
    assert_eq!(
        set.put(&group, &output, PinValue::Active, attachment(4))
            .unwrap_err()
            .kind,
        GPIOErrorKind::DuplicatePin
    );
    assert_eq!(*dropped.borrow(), [1, 3, 4]);
    assert_eq!(
        get.put(&other, &input, attachment(5)).unwrap_err().kind,
        GPIOErrorKind::WrongGroup
    );
    assert_eq!(
        get.put(&group, &output, attachment(6)).unwrap_err().kind,
        GPIOErrorKind::NotReadable
    );
    assert_eq!(
        set.put(&other, &output, PinValue::Inactive, attachment(7))
            .unwrap_err()
            .kind,
        GPIOErrorKind::WrongGroup
    );
    assert_eq!(
        set.put(
            &group,
            &other.pin("A").unwrap(),
            PinValue::Inactive,
            attachment(8)
        )
        .unwrap_err()
        .kind,
        GPIOErrorKind::WrongGroup
    );
    assert_eq!(
        set.put(&group, &input, PinValue::Inactive, attachment(9))
            .unwrap_err()
            .kind,
        GPIOErrorKind::NotWritable
    );
    assert_eq!(*dropped.borrow(), [1, 3, 4, 5, 6, 7, 8, 9]);
    // Owned plans do not prevent mutable event polling.
    let mut cx = Context::from_waker(Waker::noop());
    assert!(group.poll_events(&mut cx, 1).is_pending());
    let mut seen = Vec::new();
    group
        .get_batch(get, |result, a| {
            result.unwrap();
            seen.push(a.id);
        })
        .unwrap();
    group
        .set_batch(set, |result, a| {
            result.unwrap();
            seen.push(a.id);
        })
        .unwrap();
    assert_eq!(seen, [0, 2]);
    assert_eq!(
        probe.snapshot().lines["A"].logical_value,
        Some(PinValue::Inactive)
    );
    assert_eq!(*dropped.borrow(), [1, 3, 4, 5, 6, 7, 8, 9, 0, 2]);
}

#[test]
fn capabilities_describe_initialized_modes_and_expire_after_release() {
    let (device, probe) = fixture();
    let mut init = device.new_init_op();
    init.input("IN", InputOptions::default(), ()).unwrap();
    init.input(
        "B",
        InputOptions {
            edge: Some(EdgeDetection::Both),
            ..Default::default()
        },
        (),
    )
    .unwrap();
    init.output("A", OutputOptions::default(), ()).unwrap();
    let group = device.create(init, "capabilities", |_, ()| {}).unwrap();
    let input = group.pin("IN").unwrap();
    let trigger = group.pin("B").unwrap();
    let output = group.pin("A").unwrap();
    for pin in [&input, &trigger] {
        assert!(pin.readable());
        assert!(!pin.writable());
    }
    assert!(!output.readable());
    assert!(output.writable());
    drop(group);
    assert!(!probe.snapshot().lines["A"].info.used);
    for pin in [&input, &trigger] {
        assert!(!pin.readable());
        assert!(!pin.writable());
    }
    assert!(!output.readable());
    assert!(!output.writable());
}
