#![cfg(feature = "test-support")]
//! Exercises the supported mock facade from outside the service crate.
use gpiojsonsvc::config::GPIODPinSpec;
use gpiojsonsvc::gpio::GPIODevice;
use gpiojsonsvc::gpio::GPIOError;
use gpiojsonsvc::gpio::GPIOErrorKind;
use gpiojsonsvc::gpio::GPIOGroup;
use gpiojsonsvc::gpio::InitOperation;
use gpiojsonsvc::gpio::OutputOptions;
use gpiojsonsvc::gpio::PinValue;
use gpiojsonsvc::gpio::SetOperation;
use gpiojsonsvc::gpio::mock::FailurePoint;
use gpiojsonsvc::gpio::mock::MockFixture;
use gpiojsonsvc::gpio::mock::MockGPIODevice;
use gpiojsonsvc::gpio::mock::MockOperationKind;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;

#[test]
fn external_caller_can_build_operations_observe_and_inject_failure() {
    let pins = BTreeMap::from([(
        "OUT".into(),
        GPIODPinSpec {
            id: 26,
            device: "chip".into(),
            line: 0,
        },
    )]);
    let (device, probe) = MockGPIODevice::new(
        &pins,
        MockFixture {
            chips: BTreeMap::from([("chip".into(), vec![PinValue::Inactive])]),
        },
    )
    .unwrap();
    let notifications = Arc::new(Mutex::new(Vec::new()));
    let observer = notifications.clone();
    probe.set_observer(Some(Box::new(move |op| {
        observer.lock().unwrap().push(op.sequence)
    })));
    let borrowed = std::rc::Rc::new("caller attachment");
    let mut init = device.new_init_op();
    init.output("OUT", OutputOptions::default(), &borrowed)
        .unwrap();
    let group = device
        .create(init, "external", |_, a| {
            assert!(std::rc::Rc::ptr_eq(a, &borrowed))
        })
        .unwrap();
    let mut set = group.new_set_op();
    set.put(
        &group,
        &group.pin("OUT").unwrap(),
        PinValue::Active,
        "first",
    )
    .unwrap();
    assert_eq!(
        set.put(
            &group,
            &group.pin("OUT").unwrap(),
            PinValue::Inactive,
            "second",
        )
        .unwrap_err()
        .kind,
        GPIOErrorKind::DuplicatePin
    );
    let mut callbacks = Vec::new();
    group
        .set_batch(set, |r, a| {
            r.unwrap();
            callbacks.push(a);
        })
        .unwrap();
    assert_eq!(callbacks, vec!["first"]);
    probe
        .fail_next(
            FailurePoint::SetChip("chip".into()),
            GPIOError {
                kind: GPIOErrorKind::Io,
                operation: "injected",
                pin: None,
                source: None,
            },
        )
        .unwrap();
    assert!(
        group
            .set(&group.pin("OUT").unwrap(), PinValue::Inactive)
            .is_err()
    );
    assert_eq!(
        probe.snapshot().lines["OUT"].logical_value,
        Some(PinValue::Active)
    );
    drop(group);
    assert!(
        probe
            .take_operations()
            .iter()
            .any(|o| matches!(o.kind, MockOperationKind::Dropped { .. }))
    );
    assert!(!notifications.lock().unwrap().is_empty());
}
