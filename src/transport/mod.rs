pub mod uds;

use futures::Sink;
use futures::Stream;
use futures::StreamExt;
use tokio::task::JoinHandle;

use crate::protocol::request::RequestMessage;
use crate::protocol::response::ResponseMessage;
use crate::session::ReactorCommand;
use crate::session::SessionHandle;
use crate::system_event::SystemEvent;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub socket_path: String,
}

pub trait ConnectionError: std::error::Error {
    fn is_protocol_error(&self) -> bool;

    fn is_transport_error(&self) -> bool;

    fn try_into_io_error(self) -> Result<std::io::Error, Self>
    where
        Self: Sized;
}

pub trait Connection<E>:
    Stream<Item = Result<RequestMessage, E>> + Sink<ResponseMessage, Error = E>
where
    E: ConnectionError,
{
    fn connection_info(&self) -> String;
}

pub fn spawn_reader_task<S, E>(
    session: SessionHandle,
    mut reader: S,
    connection_info: String,
    events: SystemEvent,
) -> JoinHandle<()>
where
    S: Stream<Item = Result<RequestMessage, E>> + Send + Unpin + 'static,
    E: ConnectionError + Send + 'static,
{
    let tx = session.sender().clone();
    let session_id = session.session_id();
    tokio::spawn(async move {
        tracing::debug!(
            session_id = %session_id,
            connection = %connection_info,
            "reader started"
        );
        let mut seen_seq = 0;
        loop {
            tokio::select! {
                code = events.recv(&mut seen_seq) => {
                    if code == SystemEvent::SHUTDOWN {
                        session.shutdown();
                        break;
                    }
                }
                item = reader.next() => {
                    match item {
                        Some(Ok(request)) => {
                            if tx
                                .send(ReactorCommand::InboundRequest(request))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        Some(Err(error)) => {
                            tracing::warn!(
                                session_id,
                                connection = %connection_info,
                                error = %error,
                                "reader task failed; closing transport session"
                            );
                            let _ = tx.send(ReactorCommand::TransportClosed).await;
                            break;
                        }
                        None => {
                            let _ = tx.send(ReactorCommand::TransportClosed).await;
                            break;
                        }
                    }
                }
            }
        }
        tracing::debug!(
            session_id = %session_id,
            connection = %connection_info,
            "reader ended"
        );
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fmt;
    use std::pin::Pin;
    use std::task::Context;
    use std::task::Poll;
    use std::time::Duration;

    use futures::Sink;
    use futures::stream;

    use crate::gpio::PinValue;
    use crate::gpio::mock::MockFixture;
    use crate::gpio::mock::MockGPIODevice;
    use crate::protocol::common::ArrayMap;
    use crate::protocol::request::PinConfigRequest;
    use crate::protocol::request::PinSelector;
    use crate::protocol::request::RequestMessage;
    use crate::protocol::request::RequestPayload;
    use crate::protocol::response::ResponseMessage;
    use crate::session::SessionConfig;
    use crate::session::SessionReactor;

    use super::ConnectionError;
    use super::spawn_reader_task;
    use crate::system_event::SystemEvent;

    #[derive(Debug)]
    struct TestSinkError;

    impl fmt::Display for TestSinkError {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("test sink error")
        }
    }

    impl std::error::Error for TestSinkError {}

    impl ConnectionError for TestSinkError {
        fn is_protocol_error(&self) -> bool {
            false
        }

        fn is_transport_error(&self) -> bool {
            true
        }

        fn try_into_io_error(self) -> Result<std::io::Error, Self>
        where
            Self: Sized,
        {
            Err(self)
        }
    }

    #[derive(Debug, Clone)]
    struct TestResponseSink {
        tx: tokio::sync::mpsc::UnboundedSender<ResponseMessage>,
    }

    impl Sink<ResponseMessage> for TestResponseSink {
        type Error = TestSinkError;

        fn poll_ready(
            self: Pin<&mut Self>,
            _context: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(self: Pin<&mut Self>, item: ResponseMessage) -> Result<(), Self::Error> {
            self.tx.send(item).map_err(|_error| TestSinkError)
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _context: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: Pin<&mut Self>,
            _context: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    fn sample_init_targets() -> ArrayMap<PinSelector, PinConfigRequest> {
        [
            (
                "gpiochip0:0".to_owned(),
                PinConfigRequest::Input { bias: None },
            ),
            (
                "gpiochip0:1".to_owned(),
                PinConfigRequest::Output {
                    drive: None,
                    initial_value: None,
                    final_value: None,
                },
            ),
        ]
        .into_iter()
        .map(|(name, config)| (PinSelector::parse(name).unwrap(), config))
        .collect()
    }

    #[tokio::test]
    async fn reader_task_forwards_requests_then_closes_transport() {
        let path = "memory-chip".to_owned();
        let config: std::sync::Arc<dyn SessionConfig> = std::sync::Arc::new(BTreeMap::from([
            (
                "gpiochip0:0".to_owned(),
                crate::config::GPIODPinSpec {
                    id: 0,
                    device: path.clone(),
                    line: 0,
                },
            ),
            (
                "gpiochip0:1".to_owned(),
                crate::config::GPIODPinSpec {
                    id: 1,
                    device: path,
                    line: 1,
                },
            ),
        ]));

        let (responses_tx, mut responses_rx) = tokio::sync::mpsc::unbounded_channel();
        let writer = TestResponseSink { tx: responses_tx };
        let (handle, reactor_join) = SessionReactor::spawn(
            42,
            std::sync::Arc::new(
                MockGPIODevice::new(
                    config.gpiod_pins(),
                    MockFixture {
                        chips: config
                            .gpiod_pins()
                            .values()
                            .map(|spec| {
                                (
                                    std::path::PathBuf::from(&spec.device),
                                    vec![PinValue::Inactive; 2],
                                )
                            })
                            .collect(),
                    },
                )
                .unwrap()
                .0,
            ),
            config,
            writer,
            "test://transport-reader".to_owned(),
        );

        let request = RequestMessage {
            id: "init-1".to_owned(),
            payload: RequestPayload::Init {
                target: sample_init_targets(),
            },
        };
        let reader = stream::iter(vec![Result::<RequestMessage, TestSinkError>::Ok(request)]);
        let reader_join = spawn_reader_task(
            handle,
            reader,
            "test://transport-reader".to_owned(),
            SystemEvent::new(),
        );

        let response = tokio::time::timeout(Duration::from_secs(2), responses_rx.recv())
            .await
            .expect("response timed out")
            .expect("response channel closed");
        assert_eq!(response, ResponseMessage::ok("init-1"));

        tokio::time::timeout(Duration::from_secs(2), reader_join)
            .await
            .expect("reader task did not exit")
            .expect("reader task failed");
        tokio::time::timeout(Duration::from_secs(2), reactor_join)
            .await
            .expect("reactor task did not exit")
            .expect("reactor task failed");
    }

    #[tokio::test]
    async fn reader_task_exits_when_shutdown_is_notified() {
        let path = "memory-chip".to_owned();
        let config: std::sync::Arc<dyn SessionConfig> = std::sync::Arc::new(BTreeMap::from([
            (
                "gpiochip0:0".to_owned(),
                crate::config::GPIODPinSpec {
                    id: 0,
                    device: path.clone(),
                    line: 0,
                },
            ),
            (
                "gpiochip0:1".to_owned(),
                crate::config::GPIODPinSpec {
                    id: 1,
                    device: path,
                    line: 1,
                },
            ),
        ]));

        let (responses_tx, _responses_rx) = tokio::sync::mpsc::unbounded_channel();
        let writer = TestResponseSink { tx: responses_tx };
        let (handle, reactor_join) = SessionReactor::spawn(
            43,
            std::sync::Arc::new(
                MockGPIODevice::new(
                    config.gpiod_pins(),
                    MockFixture {
                        chips: config
                            .gpiod_pins()
                            .values()
                            .map(|spec| {
                                (
                                    std::path::PathBuf::from(&spec.device),
                                    vec![PinValue::Inactive; 2],
                                )
                            })
                            .collect(),
                    },
                )
                .unwrap()
                .0,
            ),
            config,
            writer,
            "test://transport-reader-cancel".to_owned(),
        );

        let events = SystemEvent::new();
        let reader_join = spawn_reader_task(
            handle,
            futures::stream::pending::<Result<RequestMessage, TestSinkError>>(),
            "test://transport-reader-cancel".to_owned(),
            events.clone(),
        );

        events.emit(SystemEvent::SHUTDOWN);
        tokio::time::timeout(Duration::from_secs(2), reader_join)
            .await
            .expect("reader task did not exit")
            .expect("reader task failed");
        tokio::time::timeout(Duration::from_secs(2), reactor_join)
            .await
            .expect("reactor task did not exit")
            .expect("reactor task failed");
    }
}
