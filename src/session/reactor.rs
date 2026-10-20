use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;

use futures::Sink;
use futures::SinkExt;
use futures::ready;
use pin_project_lite::pin_project;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::gpio::EdgeEvent;
use crate::gpio::EdgeKind;
use crate::gpio::GPIODevice;
use crate::gpio::GPIOGroup;
use crate::gpio::GPIOPin;
use crate::gpio::GPIOResult;
use crate::protocol::common::ArrayMap;
use crate::protocol::request::PinConfigRequest;
use crate::protocol::request::PinSelector;
use crate::protocol::request::RequestMessage;
use crate::protocol::request::RequestPayload;
use crate::protocol::request::SetRequest;
use crate::protocol::request::TargetSelector;
use crate::protocol::response::EventPayload;
use crate::protocol::response::EventType;
use crate::protocol::response::ResponseMessage;
use crate::system_event::SystemEvent;
use crate::transport::ConnectionError;

use super::command::ReactorCommand;
use super::execute::GetResultSize;
use super::execute::apply_get_batch;
use super::execute::apply_set_batch;
use super::execute::compile_get_batch;
use super::execute::compile_set_batch;
use super::initialized::InitializedSession;
use super::initialized::SessionConfig;
use super::query::collect_gpio_info;
use super::sequence::PendingSetSequence;
use super::state::SessionError;
use super::state::SessionState;

const DEFAULT_COMMAND_CHANNEL_CAPACITY: usize = 32;

pin_project! {
    struct WriteResponseFuture<'a, W>
    where
        W: Sink<ResponseMessage>,
    {
        #[pin]
        writer: Pin<&'a mut W>,
        response: Option<ResponseMessage>,
        sent: bool,
    }
}

impl<'a, W> WriteResponseFuture<'a, W>
where
    W: Sink<ResponseMessage>,
{
    fn new(writer: Pin<&'a mut W>, response: ResponseMessage) -> Self {
        Self {
            writer,
            response: Some(response),
            sent: false,
        }
    }
}

impl<'a, W> Future for WriteResponseFuture<'a, W>
where
    W: Sink<ResponseMessage>,
{
    type Output = Result<(), W::Error>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut this = self.project();
        if !*this.sent {
            ready!(this.writer.as_mut().poll_ready(context))?;
            let response = this
                .response
                .take()
                .expect("response already consumed before completion");
            this.writer.as_mut().start_send(response)?;
            *this.sent = true;
        }
        ready!(this.writer.as_mut().poll_flush(context))?;
        Poll::Ready(Ok(()))
    }
}

/// Transport-facing handle used to forward commands into a session reactor.
#[derive(Debug, Clone)]
pub struct SessionHandle {
    session_id: u64,
    tx: mpsc::Sender<ReactorCommand>,
}

impl SessionHandle {
    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    pub fn sender(&self) -> &mpsc::Sender<ReactorCommand> {
        &self.tx
    }

    /// Ask the reactor to close without waiting for channel capacity.
    pub fn shutdown(&self) {
        let _ = self.tx.try_send(ReactorCommand::Shutdown);
    }
}

/// Session-local owner of GPIO state and request/reply dispatch.
pub struct SessionReactor<B: GPIODevice, W>
where
    W: Sink<ResponseMessage> + Send + 'static,
    W::Error: ConnectionError,
    <B::Group as GPIOGroup>::Set<()>: Send + 'static,
{
    session_id: u64,
    backend: Arc<B>,
    config: Arc<dyn SessionConfig>,
    state: SessionState,
    writer: Pin<Box<W>>,
    connection_info: String,
    rx: mpsc::Receiver<ReactorCommand>,
    initialized: Option<InitializedSession<B>>,
    pending_set: Option<PendingSetSequence<<B::Group as GPIOGroup>::Set<()>>>,
    next_sequence_token: u64,
    events_enabled: bool,
}

impl<B, W> SessionReactor<B, W>
where
    B: GPIODevice + 'static,
    W: Sink<ResponseMessage> + Send + 'static,
    W::Error: ConnectionError,
    <B::Group as GPIOGroup>::Set<()>: Send + 'static,
{
    pub fn spawn(
        session_id: u64,
        backend: Arc<B>,
        config: Arc<dyn SessionConfig>,
        writer: W,
        connection_info: String,
    ) -> (SessionHandle, JoinHandle<()>) {
        Self::spawn_with_capacities(
            session_id,
            backend,
            config,
            writer,
            connection_info,
            DEFAULT_COMMAND_CHANNEL_CAPACITY,
            SystemEvent::new(),
        )
    }

    pub fn spawn_with_events(
        session_id: u64,
        backend: Arc<B>,
        config: Arc<dyn SessionConfig>,
        writer: W,
        connection_info: String,
        events: SystemEvent,
    ) -> (SessionHandle, JoinHandle<()>) {
        Self::spawn_with_capacities(
            session_id,
            backend,
            config,
            writer,
            connection_info,
            DEFAULT_COMMAND_CHANNEL_CAPACITY,
            events,
        )
    }

    pub fn spawn_with_capacities(
        session_id: u64,
        backend: Arc<B>,
        config: Arc<dyn SessionConfig>,
        writer: W,
        connection_info: String,
        command_capacity: usize,
        events: SystemEvent,
    ) -> (SessionHandle, JoinHandle<()>) {
        let (tx, rx) = mpsc::channel(command_capacity);
        let handle = SessionHandle {
            session_id,
            tx: tx.clone(),
        };
        let reactor = Self {
            session_id,
            backend,
            config,
            state: SessionState::Connected,
            writer: Box::pin(writer),
            connection_info,
            rx,
            initialized: None,
            pending_set: None,
            next_sequence_token: 1,
            events_enabled: true,
        };
        let join = tokio::spawn(reactor.run(events));
        (handle, join)
    }

    pub async fn run(mut self, events: SystemEvent) {
        tracing::info!(
            session_id = self.session_id,
            connection = %self.connection_info,
            "session started"
        );
        let mut seen_seq = 0;
        loop {
            let next_deadline = self
                .pending_set
                .as_ref()
                .and_then(PendingSetSequence::deadline);
            let wake_token = self.pending_set.as_ref().map(PendingSetSequence::token);

            let next = tokio::select! {
                code = events.recv(&mut seen_seq) => Next::System(code),
                cmd = self.rx.recv() => Next::Command(cmd),
                _ = sleep_until_optional(next_deadline), if next_deadline.is_some() => Next::Wake,
                result = std::future::poll_fn(|cx| {
                    if !self.events_enabled { return Poll::Pending; }
                    match self.initialized.as_mut() {
                        Some(session) => session.group.poll_events(cx, 16),
                        None => Poll::Pending,
                    }
                }) => Next::Events(result),
            };
            // Selection drops every temporary group borrow before dispatch.
            match next {
                Next::System(SystemEvent::SHUTDOWN) => break,
                Next::System(_) => {}
                Next::Command(Some(cmd)) => {
                    if !self.handle_command(cmd).await.unwrap_or(false) {
                        break;
                    }
                }
                Next::Command(None) => break,
                Next::Wake => {
                    if let Some(token) = wake_token
                        && self.handle_scheduled_wake(token).await.is_err()
                    {
                        break;
                    }
                }
                Next::Events(Ok(batch)) => {
                    if self.handle_events(batch).await.is_err() {
                        break;
                    }
                }
                Next::Events(Err(error)) => {
                    self.events_enabled = false;
                    tracing::warn!(session_id=self.session_id, error=%error, "GPIO events disabled");
                }
            }
        }
        self.finish_close().await;
    }

    async fn handle_command(&mut self, command: ReactorCommand) -> Result<bool, W::Error> {
        match command {
            ReactorCommand::InboundRequest(request) => {
                self.handle_inbound(request).await?;
                Ok(true)
            }
            ReactorCommand::ScheduledWake { token } => {
                self.handle_scheduled_wake(token).await?;
                Ok(true)
            }
            ReactorCommand::TransportClosed | ReactorCommand::Shutdown => Ok(false),
        }
    }

    async fn handle_inbound(&mut self, request: RequestMessage) -> Result<(), W::Error> {
        let RequestMessage { id, payload } = request;
        match payload {
            RequestPayload::Init { target } => self.handle_init(id, &target).await,
            RequestPayload::Get { target } => self.handle_get(id, &target).await,
            RequestPayload::Query { target, pin } => {
                self.handle_query(id, &target, pin.as_ref()).await
            }
            RequestPayload::Set { target } => self.handle_set(id, &target).await,
        }
    }

    async fn handle_query(
        &mut self,
        request_id: String,
        target: &str,
        pin: Option<&TargetSelector>,
    ) -> Result<(), W::Error> {
        if matches!(self.state, SessionState::Closing | SessionState::Closed) {
            return self
                .reply(SessionError::Closed.into_response(request_id))
                .await;
        }
        if target != "gpio" {
            return self
                .reply(ResponseMessage::error(
                    request_id,
                    format!("query target `{target}` is not supported"),
                ))
                .await;
        }
        let response = match collect_gpio_info(self.backend.as_ref(), self.config.as_ref(), pin) {
            Ok(result) => ResponseMessage::query_result(request_id, result),
            Err(error) => error.into_response(request_id),
        };
        self.reply(response).await
    }

    async fn handle_init(
        &mut self,
        request_id: String,
        target: &ArrayMap<PinSelector, PinConfigRequest>,
    ) -> Result<(), W::Error> {
        match self.state {
            SessionState::Connected => {
                match InitializedSession::initialize(
                    request_id.clone(),
                    target,
                    self.backend.as_ref(),
                    &self.config.render_gpio_consumer(self.session_id),
                ) {
                    Ok(session) => {
                        self.initialized = Some(session);
                        self.state = SessionState::Initialized;
                        self.events_enabled = true;
                        self.reply(ResponseMessage::ok(request_id)).await
                    }
                    Err(error) => self.reply(error.into_response(request_id)).await,
                }
            }
            SessionState::Initialized | SessionState::SetSequenceRunning => {
                self.reply(SessionError::AlreadyInitialized.into_response(request_id))
                    .await
            }
            SessionState::Closing | SessionState::Closed => {
                self.reply(SessionError::Closed.into_response(request_id))
                    .await
            }
        }
    }

    async fn handle_get(
        &mut self,
        request_id: String,
        target: &TargetSelector,
    ) -> Result<(), W::Error> {
        match self.require_initialized(&request_id) {
            Ok(()) => {}
            Err(response) => return self.reply(response).await,
        }

        let Some(session) = self.initialized.as_ref() else {
            return self
                .reply(SessionError::NotInitialized.into_response(request_id))
                .await;
        };

        let response =
            match compile_get_batch(&session.group, target.as_slice().iter().map(String::as_str)) {
                Ok(batch) => {
                    match apply_get_batch(&session.group, batch, GetResultSize::from(target)) {
                        Ok(payload) => ResponseMessage::get_result(request_id, payload),
                        Err(error) => error.into_response(request_id),
                    }
                }
                Err(error) => error.into_response(request_id),
            };
        self.reply(response).await
    }

    async fn handle_set(
        &mut self,
        request_id: String,
        request: &SetRequest,
    ) -> Result<(), W::Error> {
        match self.require_initialized(&request_id) {
            Ok(()) => {}
            Err(response) => return self.reply(response).await,
        }

        if self.state == SessionState::SetSequenceRunning || self.pending_set.is_some() {
            return self
                .reply(SessionError::SetInProgress.into_response(request_id))
                .await;
        }

        match request {
            SetRequest::Immediate(target) => self.handle_immediate_set(request_id, target).await,
            SetRequest::Steps(steps) => self.handle_set_sequence(request_id, steps).await,
        }
    }

    async fn handle_immediate_set(
        &mut self,
        request_id: String,
        target: &ArrayMap<String, u8>,
    ) -> Result<(), W::Error> {
        let Some(session) = self.initialized.as_ref() else {
            return self
                .reply(SessionError::NotInitialized.into_response(request_id))
                .await;
        };

        let writes = target.iter().map(|(name, value)| (name.as_str(), *value));
        let response = match compile_set_batch(&session.group, writes) {
            Ok(batch) => match apply_set_batch(&session.group, batch) {
                Ok(()) => ResponseMessage::ok(request_id),
                Err(error) => error.into_response(request_id),
            },
            Err(error) => error.into_response(request_id),
        };
        self.reply(response).await
    }

    async fn handle_set_sequence(
        &mut self,
        request_id: String,
        steps: &[crate::protocol::request::SetStepRequest],
    ) -> Result<(), W::Error> {
        let Some(session) = self.initialized.as_ref() else {
            return self
                .reply(SessionError::NotInitialized.into_response(request_id))
                .await;
        };

        let compiled_steps = match PendingSetSequence::compile_steps(&session.group, steps) {
            Ok(compiled_steps) => compiled_steps,
            Err(error) => return self.reply(error.into_response(request_id)).await,
        };

        let sequence_started_at = Instant::now();
        let token = self.next_sequence_token;
        self.next_sequence_token = self.next_sequence_token.wrapping_add(1);
        let mut pending = PendingSetSequence::start(
            token,
            request_id.clone(),
            compiled_steps,
            sequence_started_at,
        );

        if let Err(error) = apply_set_batch(
            &session.group,
            pending.take_batch().expect("nonempty sequence"),
        ) {
            return self.reply(error.into_response(request_id)).await;
        }

        if pending.is_complete() {
            return self.reply(ResponseMessage::ok(request_id)).await;
        }

        self.pending_set = Some(pending);
        self.state = SessionState::SetSequenceRunning;
        Ok(())
    }

    async fn handle_scheduled_wake(&mut self, token: u64) -> Result<(), W::Error> {
        let Some(pending) = self.pending_set.as_mut() else {
            return Ok(());
        };
        if !pending.matches_token(token) {
            tracing::debug!(
                session_id = self.session_id,
                token,
                active_token = pending.token(),
                "ignoring stale ScheduledWake"
            );
            return Ok(());
        }

        let request_id = pending.request_id().to_owned();
        let Some(batch) = pending.take_batch() else {
            self.clear_sequence();
            return self.reply(ResponseMessage::ok(request_id)).await;
        };
        let Some(session) = self.initialized.as_ref() else {
            self.clear_sequence();
            return self
                .reply(SessionError::NotInitialized.into_response(request_id))
                .await;
        };

        if let Err(error) = apply_set_batch(&session.group, batch) {
            tracing::warn!(
                session_id = self.session_id,
                error = %error,
                "failed to apply scheduled set step"
            );
            self.clear_sequence();
            return self.reply(error.into_response(request_id)).await;
        }

        let Some(pending) = self.pending_set.as_mut() else {
            return Ok(());
        };
        if pending.is_complete() {
            self.clear_sequence();
            return self.reply(ResponseMessage::ok(request_id)).await;
        }
        Ok(())
    }

    async fn handle_events(&mut self, batch: Vec<EdgeEvent<B::Pin>>) -> Result<(), W::Error> {
        for event in batch {
            let Some(session) = self.initialized.as_ref() else {
                break;
            };
            let Some(name) = session.pin_names.get(&event.pin) else {
                tracing::warn!(session_id = self.session_id, "unknown GPIO event pin");
                continue;
            };
            let response = ResponseMessage::event(
                session.init_request_id.clone(),
                EventPayload {
                    target: name.clone(),
                    kind: match event.kind {
                        EdgeKind::Rising => EventType::Rising,
                        EdgeKind::Falling => EventType::Falling,
                    },
                },
            );
            self.reply(response).await?;
        }
        Ok(())
    }

    fn clear_sequence(&mut self) {
        self.pending_set = None;
        if self.state == SessionState::SetSequenceRunning {
            self.state = SessionState::Initialized;
        }
    }

    fn require_initialized(&self, request_id: &str) -> Result<(), ResponseMessage> {
        match self.state {
            SessionState::Initialized | SessionState::SetSequenceRunning => Ok(()),
            SessionState::Connected => Err(SessionError::NotInitialized.into_response(request_id)),
            SessionState::Closing | SessionState::Closed => {
                Err(SessionError::Closed.into_response(request_id))
            }
        }
    }

    async fn reply(&mut self, response: ResponseMessage) -> Result<(), W::Error> {
        WriteResponseFuture::new(self.writer.as_mut(), response).await
    }

    fn begin_close(&mut self) {
        if matches!(self.state, SessionState::Closing | SessionState::Closed) {
            return;
        }
        self.state = SessionState::Closing;
        self.clear_sequence();
        self.events_enabled = false;
    }

    /// Apply retained `final` values, then release GPIO and the response writer.
    ///
    /// Shared by disconnect, explicit shutdown, service shutdown, command-channel
    /// closure, and response-write failure. Final-write errors are logged and
    /// teardown continues because no reply channel is reliable here.
    async fn finish_close(&mut self) {
        self.begin_close();
        if let Some(session) = self.initialized.take()
            && let Err(error) = session.close()
        {
            tracing::warn!(
                session_id = self.session_id,
                error = %error,
                "failed to apply session final output values"
            );
        }
        let _ = self.writer.close().await;
        self.state = SessionState::Closed;
        tracing::info!(
            session_id = self.session_id,
            connection = %self.connection_info,
            "session ended"
        );
    }
}

async fn sleep_until_optional(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline).await;
    } else {
        std::future::pending::<()>().await;
    }
}

enum Next<P: GPIOPin> {
    System(u64),
    Command(Option<ReactorCommand>),
    Wake,
    Events(GPIOResult<Vec<EdgeEvent<P>>>),
}
