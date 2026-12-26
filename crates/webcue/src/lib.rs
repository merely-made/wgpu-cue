#![forbid(unsafe_code)]
mod capabilities;
mod document_input;
pub use document_input::{dispatch_document_click, dispatch_document_input, document_input_events};
pub mod execution;
mod frame;
pub mod frame_slots;
mod protocol;
pub use accesskit;
pub use capabilities::*;
pub use document_session_api as document;
pub use document_session_api::{
    DocumentA11yActionRequest, DocumentA11yProjection, DocumentCapabilities, DocumentFindState,
    DocumentZoomState, SessionButtonState, SessionFocusDirection, SessionFormSubmission,
    SessionIme, SessionInput, SessionInputResult, SessionKey, SessionModifiers,
    SessionPointerButton,
};
pub use frame::*;
pub use grafting_frame;
pub use protocol::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scope {
    pub owner: u128,
    pub generation: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestKey {
    pub scope: Scope,
    pub id: RequestId,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Unsupported(String),
    Invalid(String),
    Backpressure,
    Retired,
    Stale,
    Document(document::DocumentIssue),
    RequestOrder,
    NotPending,
    Exhausted,
    Backend(String),
    ExecutionLost(String),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
}
impl Viewport {
    pub fn validate(self) -> Result<Self> {
        if self.width == 0 || self.height == 0 || !self.scale.is_finite() || self.scale <= 0.0 {
            return Err(Error::Invalid(
                "viewport dimensions and scale must be positive".into(),
            ));
        }
        Ok(self)
    }
}
#[derive(Clone, Debug)]
pub struct NativeKey {
    pub key_code: u32,
    pub scan_code: u32,
    pub pressed: bool,
    pub characters: String,
    pub characters_ignoring_modifiers: String,
    pub repeat: bool,
    pub modifiers: SessionModifiers,
}
#[derive(Clone, Debug)]
pub enum Input {
    Document(SessionInput),
    NativeKey(NativeKey),
    Scroll {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        modifiers: SessionModifiers,
    },
}
#[derive(Clone, Debug)]
pub enum Command {
    Navigate { address: String },
    LoadHtml { address: String, html: String },
    Reload,
    Stop,
    Back,
    Forward,
    Script(String),
    ReadCookies { address: String },
    Find { text: String, backwards: bool },
    Zoom(f32),
    Capture,
    SetSemantics(bool),
    Inspect(document::InspectionField),
}
impl Command {
    pub fn feature(&self) -> Feature {
        match self {
            Self::Navigate { .. } => Feature::Navigation,
            Self::LoadHtml { .. } => Feature::InlineHtml,
            Self::Reload => Feature::Reload,
            Self::Stop => Feature::Stop,
            Self::Back | Self::Forward => Feature::History,
            Self::Script(_) => Feature::ScriptResult,
            Self::ReadCookies { .. } => Feature::CookieRead,
            Self::Find { .. } => Feature::Find,
            Self::Zoom(_) => Feature::Zoom,
            Self::Capture => Feature::Capture,
            Self::SetSemantics(_) => Feature::Semantics,
            Self::Inspect(_) => Feature::Inspect,
        }
    }
}
#[derive(Clone, Debug)]
pub enum Reply {
    Dispatched,
    Done,
    Text(String),
    Find(DocumentFindState),
    Inspection(document::Inspection),
    Zoom(DocumentZoomState),
    Image {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicationKey {
    pub scope: Scope,
    pub revision: u64,
}
#[derive(Clone, Debug)]
pub enum SemanticPayload {
    Snapshot(DocumentA11yProjection),
    Tree {
        initialization: bool,
        update: accesskit::TreeUpdate,
    },
}
#[derive(Clone, Debug)]
pub enum SemanticAction {
    Document {
        publication: PublicationKey,
        action: DocumentA11yActionRequest,
    },
    Tree {
        publication: PublicationKey,
        action: accesskit::ActionRequest,
    },
}
impl SemanticAction {
    pub fn publication(&self) -> PublicationKey {
        match self {
            Self::Document { publication, .. } | Self::Tree { publication, .. } => *publication,
        }
    }
}
#[derive(Clone, Debug)]
pub enum Event {
    ContentRevision(u64),
    DocumentInput(SessionInputResult),
    TextInput(Option<TextInputState>),
    NavigationStarted {
        address: String,
    },
    AddressChanged(String),
    TitleChanged(String),
    NavigationFinished {
        address: String,
        success: bool,
    },
    NavigationRequested {
        address: String,
    },
    FormSubmitted(SessionFormSubmission),
    CursorChanged(String),
    Message(String),
    InputHandled {
        id: u64,
        consumed: bool,
        default_prevented: bool,
    },
    Semantics {
        publication: PublicationKey,
        payload: SemanticPayload,
    },
    SemanticsRetired(PublicationKey),
    CapabilitiesChanged(CapabilityReport),
    Completed {
        request: RequestKey,
        result: Result<Reply>,
    },
    Diagnostic(String),
}
#[derive(Clone, Debug)]
pub struct Envelope {
    pub scope: Scope,
    pub sequence: u64,
    pub event: Event,
}

pub trait Surface {
    fn scope(&self) -> Scope;
    fn capabilities(&self) -> &CapabilityReport;
    fn set_viewport(&mut self, viewport: Viewport) -> Result<()>;
    fn set_visible(&mut self, visible: bool) -> Result<()>;
    fn input(&mut self, input: Input) -> Result<()>;
    fn request(&mut self, id: RequestId, command: Command) -> Result<RequestKey>;
    fn semantic_action(&mut self, action: SemanticAction) -> Result<()>;
    fn advance(&mut self, now: std::time::Duration) -> Result<()>;
    fn poll_event(&mut self) -> Option<Envelope>;
    fn retire(&mut self) -> Result<()>;
}

pub use document_session_api::{
    SessionTextInputRect as LogicalRect, SessionTextInputState as TextInputState,
};
