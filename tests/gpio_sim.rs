mod support;
use gpiojsonsvc::gpio::real::RealDevice;
use gpiojsonsvc::gpio::*;
use libtest_mimic::Arguments;
use libtest_mimic::Trial;
use std::task::Context;
use std::task::Poll;
use std::time::Duration;
fn main() {
    let trials: Vec<Trial> = vec![
        support::simulator("cross_chip_initial_set_metadata_and_release", false, |f| {
            let d = RealDevice::new(&f.mappings()).unwrap();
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
            op.put(&g.pin("B").unwrap(), PinValue::Active, 2).unwrap();
            op.put(&g.pin("A").unwrap(), PinValue::Inactive, 1).unwrap();
            g.set_batch(op, |r, _| r.unwrap()).unwrap();
            assert_eq!(f.value(0, 1), "0");
            assert_eq!(f.value(1, 1), "1");
            let mut conflict = d.new_init_op();
            conflict.output("A", OutputOptions::default(), ()).unwrap();
            assert!(
                matches!(d.create(conflict,"busy",|_,()|{}),Err(e) if e.kind==GPIOErrorKind::Busy)
            );
            let mut retained = g.new_set_op();
            retained.put(&pins[0].0, PinValue::Inactive, ()).unwrap();
            drop(g);
            assert!(!d.inspect(&["A"]).unwrap()[0].used);
            let _ = (pins, retained);
        }),
        support::simulator("partial_acquisition_failure_and_bounds", false, |f| {
            let d = RealDevice::new(&f.mappings()).unwrap();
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
            let d = RealDevice::new(&mappings).unwrap();
            assert_eq!(
                d.validate_mappings().unwrap_err().kind,
                GPIOErrorKind::MissingLine
            );
        }),
        support::simulator("active_low_and_omitted_initial_then_set", false, |f| {
            let d = RealDevice::new(&f.mappings()).unwrap();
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
            let d = RealDevice::new(&f.mappings()).unwrap();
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
            for slot in 0..2 {
                read.put(&g.pin("IN").unwrap(), slot).unwrap();
            }
            let mut values = vec![PinValue::Inactive; 2];
            g.get_batch(read, |r, s| values[s] = r.unwrap()).unwrap();
            assert_eq!(values, vec![PinValue::Active; 2]);
        }),
        support::simulator(
            "edges_bounded_cancelled_waits_stale_readiness_and_release",
            true,
            |f| {
                support::runtime().block_on(async {
                    f.input(0, 0, false);
                    f.input(1, 0, false);
                    let d = RealDevice::new(&f.mappings()).unwrap();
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
                let d = RealDevice::new(&f.mappings()).unwrap();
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
