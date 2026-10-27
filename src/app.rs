use crate::config::ServiceConfig;
use crate::error::AppError;
use crate::gpio::GPIODevice;
use crate::gpio::GPIOGroup;
use crate::gpio::sys::SysGPIODevice;
use crate::session::SessionConfig;
use crate::session::SessionHandle;
use crate::session::SessionReactor;
use crate::system_event::SystemEvent;
use crate::transport::Connection;
use crate::transport::ServerConfig;
use crate::transport::spawn_reader_task;
use crate::transport::uds::UdsConnection;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::net::UnixListener;
use tokio::net::UnixStream;
use tokio::task::JoinHandle;
use tokio::time::Instant;

pub const HELP: &str = "\
gpiojsonsvc [OPTIONS] [CONFIG]

GPIO JSON service over a Unix domain socket.

Arguments:
  [CONFIG]  TOML config (default: GPIOJSONSVC_CONFIG, then gpiojsonsvc.toml)

Options:
  -h, --help     Print help
  -V, --version  Print version
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cli {
    pub config: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub service: ServiceConfig,
}

/// Result of parsing process arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseArgs {
    Help,
    Version,
    Run(Cli),
}

/// Parse argv. The first item is the program name and is ignored.
pub fn parse_args<I, S>(args: I) -> Result<ParseArgs, AppError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut config = None;
    let mut end_of_flags = false;
    let mut args = args.into_iter();
    let _program = args.next();

    for arg in args {
        let arg = arg.as_ref();
        if !end_of_flags {
            if arg == "--" {
                end_of_flags = true;
                continue;
            }
            if arg == "--help" || arg == "-h" {
                return Ok(ParseArgs::Help);
            }
            if arg == "--version" || arg == "-V" {
                return Ok(ParseArgs::Version);
            }
            if arg.to_string_lossy().starts_with('-') {
                return Err(AppError::Usage(format!(
                    "unknown option {}",
                    arg.to_string_lossy()
                )));
            }
        }
        if config.is_some() {
            return Err(AppError::Usage(format!(
                "unexpected extra argument {}",
                arg.to_string_lossy()
            )));
        }
        config = Some(PathBuf::from(arg));
    }

    Ok(ParseArgs::Run(Cli { config }))
}

pub async fn run(config: AppConfig) -> Result<(), AppError> {
    let _ = tracing_subscriber::fmt::try_init();
    let device = SysGPIODevice::new(config.service.gpiod_pins())?;
    device.validate_mappings()?;
    let runtime = ServiceRuntime::new(
        Arc::new(device),
        ServerConfig {
            socket_path: config.service.socket.clone(),
        },
        Arc::new(config.service),
    );
    let events = SystemEvent::new();
    let signals = spawn_signal_task(events.clone())?;
    let result = runtime.serve(events).await;
    signals.abort();
    let _ = signals.await;
    result
}

pub struct ServiceRuntime<B: GPIODevice>
where
    <B::Group as GPIOGroup>::Set<()>: Send + 'static,
{
    backend: Arc<B>,
    transport: ServerConfig,
    session_config: Arc<dyn SessionConfig>,
    next_session_id: AtomicU64,
}

impl<B: GPIODevice> ServiceRuntime<B>
where
    <B::Group as GPIOGroup>::Set<()>: Send + 'static,
{
    pub fn new(
        backend: Arc<B>,
        transport: ServerConfig,
        session_config: Arc<dyn SessionConfig>,
    ) -> Self {
        Self {
            backend,
            transport,
            session_config,
            next_session_id: AtomicU64::new(1),
        }
    }

    pub async fn serve(self, events: SystemEvent) -> Result<(), AppError> {
        let (listener, bound) = BoundSocket::bind(&self.transport.socket_path)?;
        tracing::info!(socket = %self.transport.socket_path, "uds listener started");

        let mut sessions = Vec::new();
        let mut seen_seq = 0;
        let mut result = Ok(());
        loop {
            tokio::select! {
                biased;
                code = events.recv(&mut seen_seq) => {
                    if code == SystemEvent::SHUTDOWN {
                        tracing::info!("shutdown requested");
                        break;
                    }
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _addr)) => {
                            self.spawn_session(stream, &events, &mut sessions);
                        }
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(err) => {
                            tracing::error!(error = %err, "listener accept failed");
                            result = Err(err.into());
                            break;
                        }
                    }
                }
            }
        }

        drop(listener);
        drop(bound);
        close_sessions(sessions, &events).await;
        result
    }

    fn spawn_session(
        &self,
        stream: UnixStream,
        events: &SystemEvent,
        sessions: &mut Vec<LiveSession>,
    ) {
        let connection = UdsConnection::from_stream(stream);
        let connection_info = connection.connection_info();
        let (writer, reader) = connection.split();

        let session_id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
        let (handle, reactor_join) = SessionReactor::spawn_with_events(
            session_id,
            self.backend.clone(),
            self.session_config.clone(),
            writer,
            connection_info.clone(),
            events.clone(),
        );
        let reader_join = spawn_reader_task(
            handle.clone(),
            reader,
            connection_info.clone(),
            events.clone(),
        );

        sessions.push(LiveSession {
            handle,
            reader: reader_join,
            reactor: reactor_join,
            connection_info,
            session_id,
        });
    }
}

/// How long to wait for sessions to finish after shutdown before aborting them.
const SESSION_SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

struct LiveSession {
    handle: SessionHandle,
    reader: JoinHandle<()>,
    reactor: JoinHandle<()>,
    connection_info: String,
    session_id: u64,
}

async fn close_sessions(sessions: Vec<LiveSession>, events: &SystemEvent) {
    tracing::info!(sessions = sessions.len(), "closing sessions");
    events.emit(SystemEvent::SHUTDOWN);
    for session in &sessions {
        session.handle.shutdown();
    }

    let deadline = Instant::now() + SESSION_SHUTDOWN_GRACE;
    for session in sessions {
        let session_id = session.session_id;
        let connection = session.connection_info;
        join_with_deadline(session.reader, deadline).await;
        join_with_deadline(session.reactor, deadline).await;
        tracing::debug!(
            session_id,
            connection = %connection,
            "session tasks completed"
        );
    }
}

async fn join_with_deadline(mut handle: JoinHandle<()>, deadline: Instant) {
    tokio::select! {
        _ = &mut handle => {}
        _ = tokio::time::sleep_until(deadline) => {
            handle.abort();
            let _ = handle.await;
        }
    }
}

struct BoundSocket {
    path: String,
}

impl BoundSocket {
    fn bind(path: &str) -> Result<(UnixListener, Self), AppError> {
        cleanup_socket_if_exists(path)?;
        let listener = UnixListener::bind(path)?;
        Ok((
            listener,
            Self {
                path: path.to_owned(),
            },
        ))
    }
}

impl Drop for BoundSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn cleanup_socket_if_exists(path: &str) -> Result<(), AppError> {
    let socket_path = Path::new(path);
    if socket_path.exists() {
        std::fs::remove_file(socket_path)?;
    }

    Ok(())
}

fn spawn_signal_task(events: SystemEvent) -> Result<JoinHandle<()>, AppError> {
    use tokio::signal::unix::SignalKind;
    use tokio::signal::unix::signal;

    let mut sigint = signal(SignalKind::interrupt())
        .map_err(|err| AppError::Bootstrap(format!("failed to listen for SIGINT: {err}")))?;
    let mut sigterm = signal(SignalKind::terminate())
        .map_err(|err| AppError::Bootstrap(format!("failed to listen for SIGTERM: {err}")))?;
    Ok(tokio::spawn(async move {
        tokio::select! {
            _ = sigint.recv() => tracing::debug!(signal = "SIGINT", "received shutdown signal"),
            _ = sigterm.recv() => tracing::debug!(signal = "SIGTERM", "received shutdown signal"),
        }
        events.emit(SystemEvent::SHUTDOWN);
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::GPIODPinSpec;
    use crate::gpio::PinValue;
    use crate::gpio::mock::MockFixture;
    use crate::gpio::mock::MockGPIODevice;
    use std::collections::BTreeMap;
    use tokio::io::AsyncBufReadExt;
    use tokio::io::AsyncWriteExt;
    use tokio::io::BufReader;

    #[test]
    fn cli_parses_flags_config_and_double_dash() {
        assert_eq!(parse_args(["svc", "-h"]).unwrap(), ParseArgs::Help);
        assert_eq!(
            parse_args(["svc", "--version"]).unwrap(),
            ParseArgs::Version
        );
        assert_eq!(
            parse_args(["svc", "--", "-config"]).unwrap(),
            ParseArgs::Run(Cli {
                config: Some("-config".into())
            })
        );
        assert!(parse_args(["svc", "a", "b"]).is_err());
        assert!(parse_args(["svc", "--mock"]).is_err());
    }

    #[tokio::test]
    async fn serve_closes_clients_releases_gpio_and_removes_socket() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("service.sock");
        let pins = BTreeMap::from([(
            "A".into(),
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
        let events = SystemEvent::new();
        let runtime = ServiceRuntime::new(
            Arc::new(device),
            ServerConfig {
                socket_path: path.to_str().unwrap().into(),
            },
            Arc::new(pins),
        );
        let join = tokio::spawn(runtime.serve(events.clone()));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !path.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let stream = UnixStream::connect(&path).await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader).lines();
        writer.write_all(b"{\"id\":\"init\",\"action\":\"init\",\"target\":{\"A\":{\"mode\":\"output\",\"initial\":0,\"final\":1}}}\n").await.unwrap();
        let reply: serde_json::Value =
            serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(reply["status"], "ok");
        assert!(probe.snapshot().lines["A"].info.used);
        events.emit(SystemEvent::SHUTDOWN);
        tokio::time::timeout(Duration::from_secs(2), join)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!path.exists());
        assert!(!probe.snapshot().lines["A"].info.used);
        assert!(reader.next_line().await.unwrap().is_none());
    }
}
