pub type GPIOResult<T> = Result<T, GPIOError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinValue {
    Inactive,
    Active,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bias {
    AsIs,
    Disabled,
    PullUp,
    PullDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drive {
    PushPull,
    OpenDrain,
    OpenSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeDetection {
    Rising,
    Falling,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    Rising,
    Falling,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Input,
    Output,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct InputOptions {
    /// None leaves bias unchanged, equivalent to Some(Bias::AsIs).
    pub bias: Option<Bias>,
    pub active_low: bool,
    pub edge: Option<EdgeDetection>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OutputOptions {
    /// None selects push-pull.
    pub drive: Option<Drive>,
    pub active_low: bool,
    /// None leaves the initial output value unspecified until an explicit set.
    pub initial: Option<PinValue>,
}

/// An owned identifier; cloning it never extends GPIO request lifetime.
pub trait GPIOPin:
    Clone + std::fmt::Debug + Eq + std::hash::Hash + Send + Sync + Unpin + 'static
{
}

#[derive(Debug, Clone)]
pub struct PinInfo {
    pub name: String,
    pub direction: Direction,
    pub used: bool,
    pub consumer: Option<String>,
    pub active_low: bool,
    pub bias: Option<Bias>,
    pub drive: Option<Drive>,
    pub edge: Option<EdgeDetection>,
}

#[derive(Debug, Clone)]
pub struct EdgeEvent<P: GPIOPin> {
    pub pin: P,
    pub kind: EdgeKind,
    pub timestamp_ns: u64,
}

#[derive(Debug, Clone)]
pub struct GPIOError {
    pub kind: GPIOErrorKind,
    pub operation: &'static str,
    pub pin: Option<String>,
    pub source: Option<std::sync::Arc<std::io::Error>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GPIOErrorKind {
    InvalidArgument,
    UnmappedPin,
    UnknownPin,
    DuplicateLocation,
    ConflictingWrite,
    WrongDevice,
    WrongGroup,
    NotReadable,
    NotWritable,
    UnavailableDevice,
    MissingLine,
    Busy,
    Unsupported,
    RuntimeUnavailable,
    Closed,
    Io,
    Internal,
}
impl GPIOError {
    pub(crate) fn new(kind: GPIOErrorKind, operation: &'static str) -> Self {
        Self {
            kind,
            operation,
            pin: None,
            source: None,
        }
    }
    pub(crate) fn pin(mut self, pin: &str) -> Self {
        self.pin = Some(pin.to_owned());
        self
    }
    pub(crate) fn io(operation: &'static str, error: std::io::Error) -> Self {
        let kind = match error.raw_os_error() {
            Some(nix::libc::EBUSY) => GPIOErrorKind::Busy,
            Some(nix::libc::ENOENT | nix::libc::ENODEV) => GPIOErrorKind::UnavailableDevice,
            Some(nix::libc::EOPNOTSUPP) => GPIOErrorKind::Unsupported,
            _ => GPIOErrorKind::Io,
        };
        Self {
            kind,
            operation,
            pin: None,
            source: Some(std::sync::Arc::new(error)),
        }
    }
}
impl std::fmt::Display for GPIOError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GPIO {}: {:?}", self.operation, self.kind)?;
        if let Some(pin) = &self.pin {
            write!(f, " (pin `{pin}`)")?;
        }
        if let Some(source) = &self.source {
            write!(f, ": {source}")?;
        }
        Ok(())
    }
}
impl std::error::Error for GPIOError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|e| e as &(dyn std::error::Error + 'static))
    }
}
