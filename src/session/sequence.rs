//! Reactor-owned scheduling; GPIO owns prepared write operations.
use super::execute::PreparedSet;
use super::execute::prepare_set;
use super::state::SessionError;
use crate::gpio::GPIOGroup;
use crate::gpio::SetOperation;
use crate::protocol::request::SetStepRequest;
use std::collections::VecDeque;
use std::time::Duration;
use tokio::time::Instant;

struct Step<S> {
    lag: Duration,
    op: S,
}

pub struct PendingCompiledSteps<S>(VecDeque<Step<S>>);

pub struct PendingSetSequence<S: SetOperation<()>> {
    token: u64,
    request_id: String,
    started: Instant,
    steps: VecDeque<Step<PreparedSet<S>>>,
}

impl<S: SetOperation<()>> PendingSetSequence<S> {
    pub fn compile_steps<'a, G: GPIOGroup<Set<()> = S>>(
        group: &G,
        steps: &'a [SetStepRequest],
    ) -> Result<PendingCompiledSteps<PreparedSet<S>>, SessionError<'a>> {
        if steps.is_empty() {
            return Err(SessionError::InvalidParameters(
                "set target steps must contain at least one step".into(),
            ));
        }
        let mut lag = Duration::ZERO;
        let mut compiled = VecDeque::new();
        for step in steps {
            let op = prepare_set(group, step.target.iter().map(|(n, v)| (n.as_str(), *v)))?;
            lag += Duration::from_millis(step.lag as u64);
            compiled.push_back(Step { lag, op });
        }
        Ok(PendingCompiledSteps(compiled))
    }

    pub fn start(
        token: u64,
        request_id: String,
        steps: PendingCompiledSteps<PreparedSet<S>>,
        started: Instant,
    ) -> Self {
        Self {
            token,
            request_id,
            started,
            steps: steps.0,
        }
    }

    pub fn token(&self) -> u64 {
        self.token
    }

    pub fn matches_token(&self, token: u64) -> bool {
        self.token == token
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub fn take_operation(&mut self) -> Option<PreparedSet<S>> {
        self.steps.pop_front().map(|s| s.op)
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.steps.front().map(|s| self.started + s.lag)
    }

    pub fn is_complete(&self) -> bool {
        self.steps.is_empty()
    }
}
