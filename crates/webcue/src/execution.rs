use crate::*;
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionId {
    pub scope: Scope,
    pub incarnation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Termination {
    Cooperative,
    Forced,
}

#[derive(Clone, Debug)]
pub struct ExecutionRequest {
    pub execution: ExecutionId,
    pub request: RequestKey,
    pub command: Command,
}

#[derive(Clone, Debug)]
pub struct ExecutionUpdate {
    pub execution: ExecutionId,
    pub sequence: u64,
    pub event: Event,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendStatus {
    Sent,
    Busy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopOutcome {
    Exited,
    Terminated,
    Crashed,
}

pub trait ExecutionTransport {
    fn termination(&self) -> Termination;
    fn try_send(&mut self, request: &ExecutionRequest) -> Result<SendStatus>;
    fn try_recv(&mut self) -> Result<Option<ExecutionUpdate>>;
    fn request_stop(&mut self) -> Result<()>;
    fn poll_stopped(&mut self) -> Result<Option<StopOutcome>>;
}

pub struct ExecutionSession<T> {
    id: ExecutionId,
    transport: T,
    protocol: Protocol,
    outgoing: VecDeque<ExecutionRequest>,
    held: Option<ExecutionUpdate>,
    last_sequence: u64,
    pending_limit: usize,
    closed: bool,
    stop_requested: bool,
    stopped: Option<StopOutcome>,
    loss: Option<String>,
}

impl<T: ExecutionTransport> ExecutionSession<T> {
    pub fn new(
        id: ExecutionId,
        transport: T,
        capacity: usize,
        required_termination: Termination,
    ) -> Result<Self> {
        if capacity < 3 {
            return Err(Error::Invalid(
                "execution mailbox needs a completion, an editor update and its clearing slot"
                    .into(),
            ));
        }
        if required_termination == Termination::Forced
            && transport.termination() != Termination::Forced
        {
            return Err(Error::Unsupported(
                "host requires forced executor termination".into(),
            ));
        }
        Ok(Self {
            id,
            transport,
            protocol: Protocol::new(id.scope, capacity)?,
            outgoing: VecDeque::new(),
            held: None,
            last_sequence: 0,
            pending_limit: capacity / 2,
            closed: false,
            stop_requested: false,
            stopped: None,
            loss: None,
        })
    }

    pub fn id(&self) -> ExecutionId {
        self.id
    }
    pub fn loss(&self) -> Option<&str> {
        self.loss.as_deref()
    }
    pub fn stopped(&self) -> Option<StopOutcome> {
        self.stopped
    }
    pub fn pending(&self) -> usize {
        self.protocol.pending()
    }
    pub fn poll_event(&mut self) -> Option<Envelope> {
        self.protocol.poll()
    }
    pub fn text_input_state(&self) -> Option<&TextInputState> {
        self.protocol.text_input_state()
    }

    pub fn request(&mut self, id: RequestId, command: Command) -> Result<RequestKey> {
        self.protocol.ensure_live()?;
        if self.protocol.pending() >= self.pending_limit {
            return Err(Error::Backpressure);
        }
        let request = self.protocol.accept(id)?;
        self.outgoing.push_back(ExecutionRequest {
            execution: self.id,
            request,
            command,
        });
        Ok(request)
    }

    pub fn advance(&mut self) -> Result<()> {
        const BUDGET: usize = 64;
        if !self.closed {
            for _ in 0..BUDGET {
                let Some(request) = self.outgoing.front() else {
                    break;
                };
                match self.transport.try_send(request) {
                    Ok(SendStatus::Sent) => {
                        self.outgoing.pop_front();
                    }
                    Ok(SendStatus::Busy) => break,
                    Err(error) => {
                        self.lose(format!("send: {error}"))?;
                        break;
                    }
                }
            }
        }
        if !self.closed {
            for _ in 0..BUDGET {
                let update = match self.held.take() {
                    Some(update) => update,
                    None => match self.transport.try_recv() {
                        Ok(Some(update)) => update,
                        Ok(None) => return self.observe_stop(),
                        Err(error) => {
                            self.lose(format!("receive: {error}"))?;
                            break;
                        }
                    },
                };
                if let Err(error) = self.validate(&update) {
                    self.lose(format!("invalid update: {error}"))?;
                    break;
                }
                let result = match &update.event {
                    Event::Completed { request, result } => {
                        self.protocol.settle(*request, result.clone())
                    }
                    event => self.protocol.emit(event.clone()),
                };
                match result {
                    Ok(()) => self.last_sequence = update.sequence,
                    Err(Error::Backpressure) => {
                        self.held = Some(update);
                        return Ok(());
                    }
                    Err(error) => {
                        self.lose(format!("invalid event: {error}"))?;
                        break;
                    }
                }
            }
            if !self.closed {
                return Ok(());
            }
        }
        self.observe_stop()
    }

    fn validate(&self, update: &ExecutionUpdate) -> Result<()> {
        if update.execution != self.id || self.last_sequence.checked_add(1) != Some(update.sequence)
        {
            return Err(Error::Stale);
        }
        let scope = match &update.event {
            Event::Completed { request, .. } => Some(request.scope),
            Event::Semantics { publication, .. } | Event::SemanticsRetired(publication) => {
                Some(publication.scope)
            }
            _ => None,
        };
        if scope.is_some_and(|scope| scope != self.id.scope) {
            return Err(Error::Stale);
        }
        if let Event::Completed { request, .. } = &update.event
            && self
                .outgoing
                .iter()
                .any(|queued| queued.request == *request)
        {
            return Err(Error::Invalid("completion precedes transmission".into()));
        }
        Ok(())
    }

    fn ask_stop(&mut self) -> Result<()> {
        if !self.stop_requested && self.stopped.is_none() {
            self.transport.request_stop()?;
            self.stop_requested = true;
        }
        Ok(())
    }

    fn observe_stop(&mut self) -> Result<()> {
        if self.stopped.is_none() {
            match self.transport.poll_stopped() {
                Ok(Some(outcome)) => {
                    self.stopped = Some(outcome);
                    if !self.closed {
                        self.lose(format!("executor stopped: {outcome:?}"))?;
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    self.lose(format!("supervision: {error}"))?;
                    return Err(error);
                }
            }
        }
        if self.closed {
            self.ask_stop()?;
        }
        Ok(())
    }

    pub fn lose(&mut self, reason: String) -> Result<()> {
        if !self.closed {
            self.protocol.execution_lost(reason.clone())?;
            self.loss = Some(reason);
            self.closed = true;
            self.outgoing.clear();
            self.held = None;
        }
        self.ask_stop()
    }

    pub fn retire(&mut self) -> Result<()> {
        self.protocol.retire()?;
        self.closed = true;
        self.outgoing.clear();
        self.held = None;
        self.ask_stop()
    }
}
