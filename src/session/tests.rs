use super::*;
use crate::config::GPIODPinSpec;
use crate::gpio::mock::*;
use crate::gpio::*;
use crate::protocol::request::RequestMessage;
use crate::protocol::response::ResponseMessage;
use crate::system_event::SystemEvent;
use futures::Sink;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

#[derive(Debug)]
struct SinkError;

impl std::fmt::Display for SinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "test response receiver closed")
    }
}

impl std::error::Error for SinkError {}

impl crate::transport::ConnectionError for SinkError {
    fn is_protocol_error(&self) -> bool {
        false
    }

    fn is_transport_error(&self) -> bool {
        true
    }

    fn try_into_io_error(self) -> Result<std::io::Error, Self> {
        Ok(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
    }
}

struct TestSink(mpsc::UnboundedSender<ResponseMessage>);

impl Sink<ResponseMessage> for TestSink {
    type Error = SinkError;

    fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SinkError>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, r: ResponseMessage) -> Result<(), SinkError> {
        self.0.send(r).map_err(|_| SinkError)
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SinkError>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SinkError>> {
        Poll::Ready(Ok(()))
    }
}

fn fixture() -> (
    Arc<MockGPIODevice>,
    MockProbe,
    Arc<BTreeMap<String, GPIODPinSpec>>,
) {
    let pins: BTreeMap<_, _> = [
        ("IN", "c0", 0, 99),
        ("IN2", "c1", 0, 11),
        ("A", "c0", 1, 26),
        ("B", "c1", 1, 27),
        ("alias", "c0", 1, 28),
    ]
    .into_iter()
    .map(|(n, d, l, id)| {
        (
            n.into(),
            GPIODPinSpec {
                id,
                device: d.into(),
                line: l,
            },
        )
    })
    .collect();
    let (d, p) = MockGPIODevice::new(
        &pins,
        MockFixture {
            chips: [
                ("c0".into(), vec![PinValue::Inactive; 4]),
                ("c1".into(), vec![PinValue::Active; 4]),
            ]
            .into_iter()
            .collect(),
        },
    )
    .unwrap();
    (Arc::new(d), p, Arc::new(pins))
}

struct Harness {
    handle: SessionHandle,
    responses: mpsc::UnboundedReceiver<ResponseMessage>,
    join: JoinHandle<()>,
    events: SystemEvent,
    probe: MockProbe,
}

impl Harness {
    fn start(d: Arc<MockGPIODevice>, p: MockProbe, c: Arc<BTreeMap<String, GPIODPinSpec>>) -> Self {
        let (tx, responses) = mpsc::unbounded_channel();
        let events = SystemEvent::new();
        let (handle, join) = SessionReactor::spawn_with_events(
            7,
            d,
            c,
            TestSink(tx),
            "test://gpio".into(),
            events.clone(),
        );
        Self {
            handle,
            responses,
            join,
            events,
            probe: p,
        }
    }

    fn new() -> Self {
        let (d, p, c) = fixture();
        Self::start(d, p, c)
    }

    async fn send(&self, request: Value) {
        self.handle
            .sender()
            .send(ReactorCommand::InboundRequest(
                serde_json::from_value::<RequestMessage>(request).unwrap(),
            ))
            .await
            .unwrap();
    }

    async fn recv(&mut self) -> Value {
        serde_json::to_value(
            tokio::time::timeout(Duration::from_secs(2), self.responses.recv())
                .await
                .expect("response timeout")
                .expect("response channel ended"),
        )
        .unwrap()
    }

    async fn rpc(&mut self, request: Value) -> Value {
        let id = request["id"].clone();
        self.send(request).await;
        let r = self.recv().await;
        assert_eq!(r["id"], id);
        r
    }

    async fn init(&mut self) -> Value {
        self.rpc(json!({"id":"init","action":"init","target":{"A|B":{"mode":"output","initial":0,"final":1},"IN|IN2":{"mode":"input"}}})).await
    }

    async fn close(self, command: ReactorCommand) {
        let _ = self.handle.sender().send(command).await;
        tokio::time::timeout(Duration::from_secs(2), self.join)
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn init_get_immediate_set_and_query_round_trip() {
    let mut h = Harness::new();
    assert_eq!(
        h.rpc(json!({"id":"pre","action":"get","target":"IN"}))
            .await["status"],
        "error"
    );
    assert_eq!(h.init().await["status"], "ok");
    let r = h
        .rpc(json!({"id":"get","action":"get","target":["IN2","IN"]}))
        .await;
    assert_eq!(r["value"], json!([1, 0]));
    assert_eq!(
        h.rpc(json!({"id":"set","action":"set","target":{"B":1,"A":0}}))
            .await["status"],
        "ok"
    );
    assert_eq!(
        h.probe.snapshot().lines["B"].logical_value,
        Some(PinValue::Active)
    );
    let r = h
        .rpc(json!({"id":"query","action":"query","target":"gpio","pin":["A","alias","A"]}))
        .await;
    assert_eq!(r["pins"].as_object().unwrap().len(), 2);
    assert_eq!(r["pins"]["A"]["id"], 26);
    assert_eq!(r["pins"]["A"]["consumer"], "svc_7");
    assert_eq!(h.init().await["status"], "error");
    h.close(ReactorCommand::TransportClosed).await;
}

#[tokio::test]
async fn wrong_modes_combined_names_and_uninitialized_aliases_are_rejected() {
    let mut h = Harness::new();
    h.init().await;
    for request in [
        json!({"id":"1","action":"get","target":"A"}),
        json!({"id":"2","action":"set","target":{"IN":1}}),
        json!({"id":"3","action":"set","target":{"alias":1}}),
    ] {
        assert_eq!(h.rpc(request).await["status"], "error");
    }
    let request = serde_json::from_value::<RequestMessage>(
        json!({"id":"4","action":"get","target":"IN|IN2"}),
    );
    assert!(request.is_err());
    h.close(ReactorCommand::Shutdown).await;
}

#[tokio::test]
async fn overlapping_init_and_unmapped_names_do_not_acquire_lines() {
    let mut h = Harness::new();
    for target in [
        json!({"A|B":{"mode":"output"},"alias":{"mode":"output"}}),
        json!({"missing":{"mode":"input"}}),
    ] {
        assert_eq!(
            h.rpc(json!({"id":"bad","action":"init","target":target}))
                .await["status"],
            "error"
        );
        assert!(!h.probe.snapshot().lines["A"].info.used);
    }
    assert_eq!(h.init().await["status"], "ok");
    h.close(ReactorCommand::Shutdown).await;
}

#[tokio::test]
async fn complete_sequence_is_validated_before_first_write() {
    let mut h = Harness::new();
    h.init().await;
    h.probe.take_operations();
    assert_eq!(
        h.rpc(json!({"id":"bad","action":"set","target":[{"A":1},{"lag":10,"missing":0}]}))
            .await["status"],
        "error"
    );
    assert!(
        !h.probe
            .take_operations()
            .iter()
            .any(|o| matches!(o.kind, MockOperationKind::SetAttempt { .. }))
    );
    h.close(ReactorCommand::Shutdown).await;
}

#[tokio::test]
async fn sequence_order_query_get_and_set_in_progress() {
    let mut h = Harness::new();
    h.init().await;
    h.probe.take_operations();
    h.send(json!({"id":"steps","action":"set","target":[{"A":1},{"lag":150,"A":0,"B":1}]}))
        .await;
    let r = h
        .rpc(json!({"id":"during","action":"query","target":"gpio"}))
        .await;
    assert_eq!(r["status"], "query_result");
    assert_eq!(
        h.rpc(json!({"id":"read","action":"get","target":"IN"}))
            .await["status"],
        "get_result"
    );
    assert_eq!(
        h.rpc(json!({"id":"busy","action":"set","target":{"A":0}}))
            .await["status"],
        "error"
    );
    let done = h.recv().await;
    assert_eq!(done["id"], "steps");
    assert_eq!(done["status"], "ok");
    let a = h
        .probe
        .take_operations()
        .into_iter()
        .filter_map(|o| match o.kind {
            MockOperationKind::SetComplete {
                writes,
                result: Ok(()),
            } => Some(writes),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(a.len(), 3);
    assert_eq!(a[0][0].1, PinValue::Active);
    assert_eq!(a[1][0].1, PinValue::Inactive);
    h.close(ReactorCommand::Shutdown).await;
}

#[tokio::test]
async fn disconnect_cancels_pending_sequence_and_sets_finals_before_drop() {
    let mut h = Harness::new();
    h.init().await;
    h.probe.take_operations();
    h.send(json!({"id":"steps","action":"set","target":[{"A":1},{"lag":60000,"A":0}]}))
        .await;
    h.rpc(json!({"id":"barrier","action":"get","target":"IN"}))
        .await;
    let p = h.probe.clone();
    h.close(ReactorCommand::TransportClosed).await;
    assert_finals_before_drop(&p);
}

fn assert_finals_before_drop(p: &MockProbe) {
    let ops = p.take_operations();
    let drop_at = ops
        .iter()
        .position(|o| matches!(o.kind, MockOperationKind::Dropped { .. }))
        .unwrap();
    let complete: Vec<_> = ops[..drop_at]
        .iter()
        .filter_map(|o| match &o.kind {
            MockOperationKind::SetComplete {
                writes,
                result: Ok(()),
            } => Some(writes),
            _ => None,
        })
        .collect();
    assert!(complete.len() >= 2);
    assert!(
        complete[complete.len() - 2..]
            .iter()
            .all(|writes| writes[0].1 == PinValue::Active)
    );
    assert!(!p.snapshot().lines["A"].info.used);
}

#[tokio::test]
async fn service_shutdown_applies_finals_before_release() {
    let mut h = Harness::new();
    h.init().await;
    h.probe.take_operations();
    let p = h.probe.clone();
    h.events.emit(SystemEvent::SHUTDOWN);
    tokio::time::timeout(Duration::from_secs(2), h.join)
        .await
        .unwrap()
        .unwrap();
    assert_finals_before_drop(&p);
}

#[tokio::test]
async fn final_write_failure_still_releases_group() {
    let mut h = Harness::new();
    h.init().await;
    let p = h.probe.clone();
    p.fail_next(
        FailurePoint::SetChip("c0".into()),
        GPIOError::new(GPIOErrorKind::Io, "final failure"),
    )
    .unwrap();
    h.close(ReactorCommand::Shutdown).await;
    assert!(!p.snapshot().lines["A"].info.used);
    assert!(
        p.take_operations()
            .iter()
            .any(|o| matches!(o.kind, MockOperationKind::Dropped { .. }))
    );
}

#[tokio::test]
async fn trigger_event_preserves_init_id_and_commands_continue_after_event_error() {
    let mut h = Harness::new();
    assert_eq!(h.rpc(json!({"id":"trigger","action":"init","target":{"IN":{"mode":"trigger","edge":"both"},"A":{"mode":"output","initial":0}}})).await["status"],"ok");
    h.probe.set_input("IN", PinValue::Active).unwrap();
    let r = h.recv().await;
    assert_eq!(r["id"], "trigger");
    assert_eq!(r["status"], "event");
    assert_eq!(r["event"]["target"], "IN");
    let pin = h
        .probe
        .take_operations()
        .into_iter()
        .find_map(|o| match o.kind {
            MockOperationKind::Created { pins } => Some(pins[0].clone()),
            _ => None,
        })
        .unwrap();
    h.probe
        .fail_next(
            FailurePoint::EventRead(pin),
            GPIOError::new(GPIOErrorKind::Io, "event failure"),
        )
        .unwrap();
    assert_eq!(
        h.rpc(json!({"id":"set","action":"set","target":{"A":1}}))
            .await["status"],
        "ok"
    );
    h.close(ReactorCommand::Shutdown).await;
}

#[tokio::test]
async fn shared_device_exclusivity_query_and_reacquisition() {
    let (d, p, c) = fixture();
    let mut first = Harness::start(d.clone(), p.clone(), c.clone());
    first.init().await;
    let mut second = Harness::start(d, p.clone(), c);
    assert_eq!(second.init().await["status"], "error");
    let r = second
        .rpc(json!({"id":"query","action":"query","target":"gpio","pin":"A"}))
        .await;
    assert_eq!(r["pins"]["A"]["is_used"], true);
    first.close(ReactorCommand::Shutdown).await;
    assert_eq!(second.init().await["status"], "ok");
    second.close(ReactorCommand::Shutdown).await;
}

#[tokio::test]
async fn omitted_initial_then_explicit_set_and_no_final_write() {
    let mut h = Harness::new();
    assert_eq!(
        h.rpc(json!({"id":"init","action":"init","target":{"A":{"mode":"output"}}}))
            .await["status"],
        "ok"
    );
    assert_eq!(h.probe.snapshot().lines["A"].logical_value, None);
    assert_eq!(
        h.rpc(json!({"id":"set","action":"set","target":{"A":1}}))
            .await["status"],
        "ok"
    );
    assert_eq!(
        h.probe.snapshot().lines["A"].logical_value,
        Some(PinValue::Active)
    );
    h.probe.take_operations();
    let p = h.probe.clone();
    h.close(ReactorCommand::Shutdown).await;
    assert!(
        !p.take_operations()
            .iter()
            .any(|o| matches!(o.kind, MockOperationKind::SetAttempt { .. }))
    );
}

#[tokio::test]
async fn channel_closure_and_response_failure_end_reactor() {
    let h = Harness::new();
    drop(h.handle);
    tokio::time::timeout(Duration::from_secs(2), h.join)
        .await
        .unwrap()
        .unwrap();
    let mut h = Harness::new();
    h.init().await;
    let p = h.probe.clone();
    h.responses.close();
    h.send(json!({"id":"write","action":"get","target":"IN"}))
        .await;
    tokio::time::timeout(Duration::from_secs(2), h.join)
        .await
        .unwrap()
        .unwrap();
    assert!(!p.snapshot().lines["A"].info.used);
}

#[test]
fn init_uses_custom_consumer_and_rejects_invalid_parameters_before_io() {
    let (d, p, _c) = fixture();
    let request:RequestMessage=serde_json::from_value(json!({"id":"custom","action":"init","target":{"A|B":{"mode":"output","initial":1,"final":0}}})).unwrap();
    let crate::protocol::request::RequestPayload::Init { target } = request.payload else {
        panic!()
    };
    let session =
        InitializedSession::initialize("custom".into(), &target, &*d, "custom_consumer").unwrap();
    let snapshot = p.snapshot();
    for name in ["A", "B"] {
        assert_eq!(
            snapshot.lines[name].info.consumer.as_deref(),
            Some("custom_consumer")
        );
        assert_eq!(snapshot.lines[name].logical_value, Some(PinValue::Active));
    }
    session.close().unwrap();
    assert!(!p.snapshot().lines["A"].info.used);
    // Direct adapters must validate even when a caller bypasses JSON decoding.
    let invalid = crate::protocol::common::ArrayMap::from([(
        crate::protocol::request::PinSelector::parse("A".to_owned()).unwrap(),
        crate::protocol::request::PinConfigRequest::Output {
            drive: None,
            initial_value: Some(2),
            final_value: None,
        },
    )]);
    p.take_operations();
    assert!(InitializedSession::initialize("bad".into(), &invalid, &*d, "custom").is_err());
    assert!(p.take_operations().is_empty());
}

#[tokio::test]
async fn stale_sequence_wakes_are_ignored_without_replies() {
    let mut h = Harness::new();
    h.handle
        .sender()
        .send(ReactorCommand::ScheduledWake { token: 99 })
        .await
        .unwrap();
    h.init().await;
    h.send(json!({"id":"sequence","action":"set","target":[{"A":1},{"lag":80,"A":0}]}))
        .await;
    h.handle
        .sender()
        .send(ReactorCommand::ScheduledWake { token: u64::MAX })
        .await
        .unwrap();
    assert_eq!(
        h.rpc(json!({"id":"barrier","action":"query","target":"gpio"}))
            .await["status"],
        "query_result"
    );
    assert_eq!(h.recv().await["id"], "sequence");
    h.close(ReactorCommand::Shutdown).await;
}

#[tokio::test]
async fn duplicate_get_fails_before_io_and_single_get_preserves_shape() {
    let mut h = Harness::new();
    h.init().await;
    h.probe.take_operations();
    let response = h
        .rpc(json!({"id":"duplicate","action":"get","target":["IN2","IN","IN2"]}))
        .await;
    assert_eq!(response["status"], "error");
    assert!(h.probe.take_operations().is_empty());
    for (target, expected) in [(json!("IN2"), json!(1)), (json!(["IN2"]), json!([1]))] {
        let response = h
            .rpc(json!({"id":"single","action":"get","target":target}))
            .await;
        assert_eq!(response["value"], expected);
    }
    h.close(ReactorCommand::TransportClosed).await;
}

#[tokio::test]
async fn unreadable_later_chip_returns_error_without_partial_values() {
    let mut h = Harness::new();
    h.init().await;
    h.probe
        .fail_next(
            FailurePoint::GetChip("c1".into()),
            GPIOError::new(GPIOErrorKind::Io, "read failure"),
        )
        .unwrap();
    let response = h
        .rpc(json!({"id":"failed","action":"get","target":["IN","IN2"]}))
        .await;
    assert_eq!(response["status"], "error");
    assert!(response.get("value").is_none());
    h.close(ReactorCommand::TransportClosed).await;
}

#[tokio::test]
async fn later_single_pin_wrong_mode_prevents_all_sequence_writes() {
    let mut h = Harness::new();
    h.init().await;
    h.probe.take_operations();
    let response = h
        .rpc(json!({"id":"invalid","action":"set","target":[{"A":1},{"lag":1,"IN":1}]}))
        .await;
    assert_eq!(response["status"], "error");
    assert!(h.probe.take_operations().is_empty());
    assert_eq!(
        h.probe.snapshot().lines["A"].logical_value,
        Some(PinValue::Inactive)
    );
    h.close(ReactorCommand::TransportClosed).await;
}
