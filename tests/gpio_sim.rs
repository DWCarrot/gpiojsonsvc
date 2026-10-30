#[path = "support/allocations.rs"]
mod allocations;
mod support;
use gpiojsonsvc::gpio::sys::SysGPIODevice;
use gpiojsonsvc::gpio::*;
use libtest_mimic::Arguments;
use libtest_mimic::Trial;
use std::task::Context;
use std::task::Poll;
use std::time::Duration;

fn main() {
    let trials: Vec<Trial> = vec![
        support::simulator(
            "prepared_value_batches_execute_without_allocating",
            false,
            |f| {
                let device = SysGPIODevice::new(&f.mappings()).unwrap();
                let mut init = device.new_init_op();
                for name in ["IN2", "IN"] {
                    init.input(name, InputOptions::default(), ()).unwrap();
                }
                for name in ["A", "last", "B"] {
                    init.output(
                        name,
                        OutputOptions {
                            initial: Some(PinValue::Inactive),
                            ..Default::default()
                        },
                        (),
                    )
                    .unwrap();
                }
                let group = device.create(init, "prepared", |_, ()| {}).unwrap();
                let mut set = group.new_set_op();
                set.put(&group, &group.pin("B").unwrap(), PinValue::Active, ())
                    .unwrap();
                set.put(&group, &group.pin("last").unwrap(), PinValue::Active, ())
                    .unwrap();
                assert_eq!(
                    set.put(&group, &group.pin("B").unwrap(), PinValue::Inactive, ())
                        .unwrap_err()
                        .kind,
                    GPIOErrorKind::DuplicatePin
                );
                set.put(&group, &group.pin("A").unwrap(), PinValue::Inactive, ())
                    .unwrap();
                let mut callbacks = 0;
                let (result, count) = allocations::during(|| {
                    group.set_batch(set, |r, ()| {
                        r.unwrap();
                        callbacks += 1;
                    })
                });
                result.unwrap();
                assert_eq!(count, 0, "prepared set allocated during execution");
                assert_eq!(callbacks, 3);
                assert_eq!(f.value(0, 1), "0");
                assert_eq!(f.value(0, 7), "1");
                assert_eq!(f.value(1, 1), "1");

                let expected = [f.value(1, 0), f.value(0, 0)].map(|v| {
                    if v == "1" {
                        PinValue::Active
                    } else {
                        PinValue::Inactive
                    }
                });
                let mut get = group.new_get_op();
                for (index, name) in ["IN2", "IN"].into_iter().enumerate() {
                    get.put(&group, &group.pin(name).unwrap(), index).unwrap();
                }
                let mut values = [PinValue::Inactive; 2];
                let mut callbacks = [0; 2];
                let (result, count) = allocations::during(|| {
                    group.get_batch(get, |r, index| {
                        values[index] = r.unwrap();
                        callbacks[index] += 1;
                    })
                });
                result.unwrap();
                assert_eq!(count, 0, "prepared get allocated during execution");
                assert_eq!(values, expected);
                assert_eq!(callbacks, [1, 1]);

                let output = group.pin("A").unwrap();
                let input = group.pin("IN").unwrap();
                assert!(output.writable() && !output.readable());
                assert!(input.readable() && !input.writable());
                let (result, count) = allocations::during(|| {
                    group.set(&output, PinValue::Active)?;
                    group.get(&input)
                });
                assert_eq!(result.unwrap(), expected[1]);
                assert_eq!(count, 0, "single-pin get/set allocated during execution");
                drop(group);
                assert!(!output.writable() && !output.readable());
                assert!(!input.readable() && !input.writable());
            },
        ),
        support::simulator("cross_chip_initial_set_metadata_and_release", false, |f| {
            let d = SysGPIODevice::new(&f.mappings()).unwrap();
            let mut init = d.new_init_op();
            for name in ["A", "B"] {
                init.output(
                    name,
                    OutputOptions {
                        initial: Some(PinValue::Inactive),
                        ..Default::default()
                    },
                    name,
                )
                .unwrap();
            }
            let mut pins = Vec::new();
            let g = d
                .create(init, "sim_test", |p, name| pins.push((p, name)))
                .unwrap();
            assert_eq!(f.value(0, 1), "0");
            assert_eq!(f.value(1, 1), "0");
            let info = d.inspect(&["A", "alias", "B", "A"]).unwrap();
            assert_eq!(info.len(), 3);
            assert!(
                info.iter()
                    .all(|i| i.used && i.consumer.as_deref() == Some("sim_test"))
            );
            let mut op = g.new_set_op();
            op.put(&g, &g.pin("B").unwrap(), PinValue::Active, 2)
                .unwrap();
            op.put(&g, &g.pin("A").unwrap(), PinValue::Inactive, 1)
                .unwrap();
            g.set_batch(op, |r, _| r.unwrap()).unwrap();
            assert_eq!(f.value(0, 1), "0");
            assert_eq!(f.value(1, 1), "1");
            let mut conflict = d.new_init_op();
            conflict.output("A", OutputOptions::default(), ()).unwrap();
            assert!(
                matches!(d.create(conflict,"busy",|_,()|{}),Err(e) if e.kind==GPIOErrorKind::Busy)
            );
            let mut retained = g.new_set_op();
            retained
                .put(&g, &pins[0].0, PinValue::Inactive, ())
                .unwrap();
            assert_eq!(g.pin("alias").unwrap_err().kind, GPIOErrorKind::UnknownPin);
            assert_eq!(g.pin("A").unwrap(), pins[0].0);
            let lookup = std::collections::HashMap::from([(pins[0].0.clone(), "old")]);
            drop(g);
            assert!(!d.inspect(&["A"]).unwrap()[0].used);
            assert_eq!(lookup.get(&pins[0].0), Some(&"old"));
            let mut init = d.new_init_op();
            init.output("A", OutputOptions::default(), ()).unwrap();
            let replacement = d.create(init, "replacement", |_, ()| {}).unwrap();
            assert!(!lookup.contains_key(&replacement.pin("A").unwrap()));
            assert_eq!(
                replacement
                    .set(&pins[0].0, PinValue::Active)
                    .unwrap_err()
                    .kind,
                GPIOErrorKind::WrongGroup
            );
            assert_eq!(
                replacement
                    .new_set_op()
                    .put(&replacement, &pins[0].0, PinValue::Active, ())
                    .unwrap_err()
                    .kind,
                GPIOErrorKind::WrongGroup
            );
            assert_eq!(
                replacement
                    .set_batch(retained, |_, ()| panic!("foreign callback"))
                    .unwrap_err()
                    .kind,
                GPIOErrorKind::WrongGroup
            );
        }),
        support::simulator("partial_acquisition_failure_and_bounds", false, |f| {
            let d = SysGPIODevice::new(&f.mappings()).unwrap();
            let mut hold = d.new_init_op();
            hold.output("B", OutputOptions::default(), ()).unwrap();
            let hold = d.create(hold, "hold", |_, ()| {}).unwrap();
            let mut op = d.new_init_op();
            for name in ["A", "B"] {
                op.output(name, OutputOptions::default(), ()).unwrap();
            }
            assert!(
                d.create(op, "fail", |_, ()| panic!("premature callback"))
                    .is_err()
            );
            assert!(!d.inspect(&["A"]).unwrap()[0].used);
            drop(hold);
            let mut mappings = f.mappings();
            mappings.get_mut("A").unwrap().line = 99;
            let d = SysGPIODevice::new(&mappings).unwrap();
            assert_eq!(
                d.validate_mappings().unwrap_err().kind,
                GPIOErrorKind::MissingLine
            );
        }),
        support::simulator("active_low_and_omitted_initial_then_set", false, |f| {
            let d = SysGPIODevice::new(&f.mappings()).unwrap();
            let mut op = d.new_init_op();
            op.output(
                "A",
                OutputOptions {
                    active_low: true,
                    ..Default::default()
                },
                (),
            )
            .unwrap();
            let g = d.create(op, "low", |_, ()| {}).unwrap();
            g.set(&g.pin("A").unwrap(), PinValue::Active).unwrap();
            assert_eq!(f.value(0, 1), "0");
            g.set(&g.pin("A").unwrap(), PinValue::Inactive).unwrap();
            assert_eq!(f.value(0, 1), "1");
        }),
        support::simulator("input_bias_active_low_and_duplicate_reads", true, |f| {
            let d = SysGPIODevice::new(&f.mappings()).unwrap();
            let mut op = d.new_init_op();
            op.input(
                "IN",
                InputOptions {
                    bias: Some(Bias::PullUp),
                    active_low: true,
                    ..Default::default()
                },
                (),
            )
            .unwrap();
            op.input(
                "IN2",
                InputOptions {
                    bias: Some(Bias::PullDown),
                    ..Default::default()
                },
                (),
            )
            .unwrap();
            let g = d.create(op, "input", |_, ()| {}).unwrap();
            assert_eq!(g.get(&g.pin("IN").unwrap()).unwrap(), PinValue::Inactive);
            assert_eq!(g.get(&g.pin("IN2").unwrap()).unwrap(), PinValue::Inactive);
            f.input(0, 0, false);
            let mut read = g.new_get_op();
            read.put(&g, &g.pin("IN").unwrap(), 0).unwrap();
            assert_eq!(
                read.put(&g, &g.pin("IN").unwrap(), 1).unwrap_err().kind,
                GPIOErrorKind::DuplicatePin
            );
            let mut values = vec![PinValue::Inactive; 2];
            g.get_batch(read, |r, s| values[s] = r.unwrap()).unwrap();
            assert_eq!(values, vec![PinValue::Active, PinValue::Inactive]);
        }),
        support::simulator(
            "edges_bounded_cancelled_waits_stale_readiness_and_release",
            true,
            |f| {
                support::runtime().block_on(async {
                    f.input(0, 0, false);
                    f.input(1, 0, false);
                    let d = SysGPIODevice::new(&f.mappings()).unwrap();
                    let mut op = d.new_init_op();
                    for name in ["IN", "IN2"] {
                        op.input(
                            name,
                            InputOptions {
                                edge: Some(EdgeDetection::Both),
                                ..Default::default()
                            },
                            (),
                        )
                        .unwrap();
                    }
                    let mut g = d.create(op, "edge", |_, ()| {}).unwrap();
                    assert!(
                        tokio::time::timeout(
                            Duration::from_millis(20),
                            std::future::poll_fn(|cx| g.poll_events(cx, 1))
                        )
                        .await
                        .is_err()
                    );
                    f.input(0, 0, true);
                    f.input(1, 0, true);
                    let mut pins = std::collections::HashSet::new();
                    for _ in 0..2 {
                        let events = tokio::time::timeout(
                            Duration::from_secs(2),
                            std::future::poll_fn(|cx| g.poll_events(cx, 1)),
                        )
                        .await
                        .unwrap()
                        .unwrap();
                        assert_eq!(events.len(), 1);
                        assert_eq!(events[0].kind, EdgeKind::Rising);
                        pins.insert(events[0].pin.clone());
                    }
                    assert_eq!(pins.len(), 2);
                    assert!(
                        tokio::time::timeout(
                            Duration::from_millis(20),
                            std::future::poll_fn(|cx| g.poll_events(cx, 1))
                        )
                        .await
                        .is_err()
                    );
                    let waker = futures::task::noop_waker();
                    let mut cx = Context::from_waker(&waker);
                    assert!(matches!(g.poll_events(&mut cx, 0), Poll::Ready(Err(_))));
                    drop(g);
                    assert!(d.inspect(&["IN", "IN2"]).unwrap().iter().all(|i| !i.used));
                });
            },
        ),
        support::simulator("edge_filtering_and_no_edge_group_pending", true, |f| {
            support::runtime().block_on(async {
                f.input(0, 0, false);
                let d = SysGPIODevice::new(&f.mappings()).unwrap();
                let mut op = d.new_init_op();
                op.input(
                    "IN",
                    InputOptions {
                        edge: Some(EdgeDetection::Rising),
                        ..Default::default()
                    },
                    (),
                )
                .unwrap();
                let mut g = d.create(op, "rising", |_, ()| {}).unwrap();
                f.input(0, 0, true);
                let events = tokio::time::timeout(
                    Duration::from_secs(2),
                    std::future::poll_fn(|cx| g.poll_events(cx, 16)),
                )
                .await
                .unwrap()
                .unwrap();
                assert_eq!(events[0].kind, EdgeKind::Rising);
                f.input(0, 0, false);
                assert!(
                    tokio::time::timeout(
                        Duration::from_millis(20),
                        std::future::poll_fn(|cx| g.poll_events(cx, 16))
                    )
                    .await
                    .is_err()
                );
                drop(g);
                let mut init = d.new_init_op();
                init.input("IN", InputOptions::default(), ()).unwrap();
                let mut g = d.create(init, "plain", |_, ()| {}).unwrap();
                assert!(
                    tokio::time::timeout(
                        Duration::from_millis(20),
                        std::future::poll_fn(|cx| g.poll_events(cx, 16))
                    )
                    .await
                    .is_err()
                );
            });
        }),
    ];
    libtest_mimic::run(&Arguments::from_args(), trials).exit();
}
