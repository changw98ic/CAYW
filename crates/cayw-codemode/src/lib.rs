//! Bounded Luau orchestration over capabilities explicitly supplied by a Rust host.
//!
//! Each execution gets a fresh sandbox. The host remains responsible for permissions,
//! capability cancellation, and reconciliation of effects whose outcome is unknown.

pub mod graph;
mod json;
mod runtime;
mod tool;

pub use tool::CodeModeTool;

use async_trait::async_trait;
use cayw_ai::{ArgumentValidator, CancellationToken, ToolDefinition};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

/// Implementations authorize every call, honor cancellation, and never detach side effects.
/// Returning an ordinary error asserts known failure. Use `CapabilityError::unknown`
/// when an effect might have occurred without confirmation. After cancellation,
/// a started call keeps being polled within `Limits::shutdown_grace`; cleanup and
/// durable audit must settle within that budget or its outcome remains unknown.
#[async_trait]
pub trait CapabilityHost: Send + Sync {
    fn capabilities(&self) -> Vec<ToolDefinition>;
    async fn call(
        &self,
        name: &str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> Result<Value, CapabilityError>;
}

/// Trusted helper operations, installed as closures in the restricted VM.
/// These are not capabilities and never appear in discovery or consume host calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmOperation {
    Store,
    Load,
    Output,
    Exit,
    Yield,
    Definition,
    Search,
}

/// Rust-owned cell services. Yielding and bounded Host waits pause the VM clock.
/// `emit` commits output synchronously before user code can continue. Helper
/// closures are installed separately from the user chunk; no dispatch handle or
/// bootstrap environment is exposed to that chunk.
#[async_trait]
pub trait VmServices: Send + Sync {
    fn emit(&self, value: Value) -> Result<(), CapabilityError>;
    async fn invoke(
        &self,
        operation: VmOperation,
        arguments: Value,
        cancel: CancellationToken,
    ) -> Result<Value, CapabilityError>;
}

/// A trusted execution stop is distinct from an ordinary known capability failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityStop {
    Cancelled,
    Timeout,
    Budget,
    Exited,
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct CapabilityError {
    pub message: String,
    pub outcome_unknown: bool,
    /// Present only when the enclosing execution must stop, even through pcall.
    pub stop: Option<CapabilityStop>,
}

impl CapabilityError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            outcome_unknown: false,
            stop: None,
        }
    }
    pub fn unknown(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            outcome_unknown: true,
            stop: None,
        }
    }
    pub fn stopped(reason: CapabilityStop, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            outcome_unknown: false,
            stop: Some(reason),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Limits {
    /// Total Lua allocator bytes, including the sandbox and standard libraries.
    /// `None` (the default) does not cap Luau memory.
    pub memory_bytes: Option<usize>,
    /// Luau interrupt cadence in checkpoints (function entries and loop back
    /// edges), not VM opcodes. Every checkpoint polls cancellation; every
    /// `instruction_budget` checkpoints yields to the async executor. It is a
    /// cadence, not a cap on total execution. Must be positive.
    pub instruction_budget: u32,
    /// Active time for VM setup, compilation, argument preparation and execution.
    /// Yielding, awaited Host calls and cell Store/Load waits preserve the
    /// remaining calculation time. `None` (the default) only stops on cancellation.
    pub timeout: Option<Duration>,
    /// Maximum time for one awaited Host call or cell Store/Load wait, including
    /// permission waits. `None` (the default) waits until cancellation or the
    /// enclosing run deadline. Cancellation and the enclosing Host/task deadlines
    /// still apply. A started call may additionally use `shutdown_grace` to
    /// settle its original result.
    pub host_wait: Option<Duration>,
    /// Additional time to poll the same started Host or cell service future
    /// after cancellation or timeout. No new call is dispatched during this
    /// interval. Must be positive and leave room for the agent's one-second
    /// settlement margin in an Instant.
    pub shutdown_grace: Duration,
    /// Maximum number of Host capability calls per execution. `None` (the
    /// default) allows unlimited calls.
    pub host_calls: Option<usize>,
    /// Shared JSON payload budget: arguments, host results/errors, emits, return value
    /// and retained diagnostics. Original host errors are charged before truncation.
    /// Audit metadata is separately bounded by `host_calls`; omitted results keep status.
    /// `None` (the default) does not cap or omit payloads.
    pub output_bytes: Option<usize>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_bytes: None,
            instruction_budget: 100_000,
            timeout: None,
            host_wait: None,
            shutdown_grace: Duration::from_secs(2),
            host_calls: None,
            output_bytes: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallStatus {
    Succeeded,
    Failed,
    OutcomeUnknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilityCall {
    pub sequence: usize,
    pub name: String,
    pub arguments: Option<Value>,
    pub status: CallStatus,
    pub result: Option<Value>,
    pub result_omitted: bool,
    pub error: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecutionReport {
    pub calls: Vec<CapabilityCall>,
    pub outputs: Vec<Value>,
    pub return_value: Value,
    pub outcome_unknown: bool,
    pub instruction_checkpoints: u64,
    pub output_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    InvalidLimits,
    InvalidCatalog,
    Script,
    Conversion,
    MemoryLimit,
    InstructionLimit,
    Timeout,
    Cancelled,
    Exited,
    HostCallLimit,
    Budget,
    OutputLimit,
    UnknownCapability,
    Arguments,
    Capability,
    OutcomeUnknown,
}

impl ErrorKind {
    /// Stops the current execution, unlike an ordinary recoverable script error.
    pub fn stop(self) -> Option<CapabilityStop> {
        match self {
            Self::Cancelled => Some(CapabilityStop::Cancelled),
            Self::Timeout => Some(CapabilityStop::Timeout),
            Self::Exited => Some(CapabilityStop::Exited),
            Self::MemoryLimit
            | Self::InstructionLimit
            | Self::HostCallLimit
            | Self::Budget
            | Self::OutputLimit => Some(CapabilityStop::Budget),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{kind:?}: {message}")]
pub struct CodeModeError {
    pub kind: ErrorKind,
    /// At most 2 KiB of UTF-8, charged to the payload budget as JSON text.
    /// Empty if no non-empty prefix fits; kind and the audit remain available.
    pub message: String,
    pub report: Box<ExecutionReport>,
}

impl CodeModeError {
    fn empty(kind: ErrorKind, message: impl Into<String>, limit: Option<usize>) -> Self {
        let message = message.into();
        let (message, output_bytes) = json::fit_message(&message, limit);
        Self {
            kind,
            message,
            report: Box::new(ExecutionReport {
                output_bytes,
                ..ExecutionReport::default()
            }),
        }
    }
}

struct Capability {
    definition: ToolDefinition,
    validator: ArgumentValidator,
}

pub struct CodeMode {
    host: Arc<dyn CapabilityHost>,
    limits: Limits,
    catalog: Arc<BTreeMap<String, Capability>>,
}

impl CodeMode {
    /// Captures an advertised catalog; its schemas cannot load external references.
    /// Catalog membership never grants permission to execute a capability.
    pub fn new(host: Arc<dyn CapabilityHost>, limits: Limits) -> Result<Self, CodeModeError> {
        let host_wait_invalid = limits.host_wait.is_some_and(|host_wait| {
            host_wait.is_zero()
                || host_wait > Duration::from_secs(3600)
                || Instant::now().checked_add(host_wait).is_none()
        });
        let timeout_invalid = limits.timeout.is_some_and(|timeout| {
            timeout.is_zero() || Instant::now().checked_add(timeout).is_none()
        });
        if limits.memory_bytes == Some(0)
            || limits.instruction_budget == 0
            || timeout_invalid
            || host_wait_invalid
            || limits.shutdown_grace.is_zero()
            || limits.host_calls == Some(0)
            || limits.output_bytes == Some(0)
            || limits
                .shutdown_grace
                .checked_add(Duration::from_secs(1))
                .and_then(|grace| Instant::now().checked_add(grace))
                .is_none()
        {
            return Err(CodeModeError::empty(
                ErrorKind::InvalidLimits,
                "Every configured limit must be non-zero; a configured Host wait is at most one hour; deadlines and shutdown grace plus the agent margin must fit an Instant",
                limits.output_bytes,
            ));
        }
        let mut catalog = BTreeMap::new();
        for definition in host.capabilities() {
            if definition.name.is_empty()
                || definition.name.len() > 256
                || catalog.contains_key(&definition.name)
            {
                return Err(CodeModeError::empty(
                    ErrorKind::InvalidCatalog,
                    "Capability names must be unique and contain 1..=256 UTF-8 bytes",
                    limits.output_bytes,
                ));
            }
            let validator = ArgumentValidator::new(&definition.parameters).map_err(|error| {
                CodeModeError::empty(
                    ErrorKind::InvalidCatalog,
                    error.to_string(),
                    limits.output_bytes,
                )
            })?;
            catalog.insert(
                definition.name.clone(),
                Capability {
                    definition,
                    validator,
                },
            );
        }
        Ok(Self {
            host,
            limits,
            catalog: Arc::new(catalog),
        })
    }

    /// Checks a standalone source body without executing it or calling the Host.
    /// Embedders use this before placing that body inside a generated function,
    /// so unmatched delimiters cannot escape the generated function boundary.
    pub fn validate_source(&self, source: &str) -> Result<(), CodeModeError> {
        if self
            .limits
            .memory_bytes
            .is_some_and(|bytes| source.len() > bytes / 4)
        {
            return Err(CodeModeError::empty(
                ErrorKind::MemoryLimit,
                "Script source exceeds one quarter of the VM memory budget",
                self.limits.output_bytes,
            ));
        }
        let lua = mlua::Lua::new();
        lua.load(source)
            .into_function()
            .map(|_| ())
            .map_err(|error| {
                CodeModeError::empty(
                    ErrorKind::Script,
                    error.to_string(),
                    self.limits.output_bytes,
                )
            })
    }

    /// Returns the complete report on success, or the same audit in `error.report`.
    /// Cancellation/timeout cancels the started host's child token and polls that
    /// same future for at most `Limits::shutdown_grace`. Its actual terminal
    /// status is retained while the execution still returns Cancelled/Timeout.
    /// Grace expiry drops it with an explicitly unknown outcome; nothing is replayed.
    /// Dropping this entire future only cancels synchronously: it does not await
    /// cleanup or undo external effects. Non-yielding host code cannot be preempted.
    pub async fn execute(
        &self,
        script: &str,
        cancel: CancellationToken,
    ) -> Result<ExecutionReport, CodeModeError> {
        runtime::execute(self, script, cancel, None).await
    }

    /// Runs the same bounded VM with trusted cell helpers and a durable live
    /// output observer. Services are held for the whole VM lifetime. Store/Load
    /// waits pause the calculation clock and use `Limits::host_wait`; a started
    /// service is settled like a Host call after cancellation or timeout.
    pub async fn execute_with_services(
        &self,
        script: &str,
        cancel: CancellationToken,
        services: Arc<dyn VmServices>,
    ) -> Result<ExecutionReport, CodeModeError> {
        runtime::execute(self, script, cancel, Some(services)).await
    }
}
