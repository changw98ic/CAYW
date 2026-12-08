//! Headless runtime with one durable session history and explicit host authority.
mod approval_rules;
mod artifacts;
mod audit;
mod background;
pub mod bridge;
mod cancellation;
mod cells;
mod children;
mod collaboration;
mod completion;
mod content;
mod context_maintenance;
mod context_overview;
mod coordination;
mod error;
mod execution;
pub mod fixture;
mod fleet;
mod input;
pub mod launch;
pub mod local_cli;
mod main_memory;
mod memory_writer;
mod model_approvals;
mod model_requests;
mod permissions;
mod plannotator;
#[cfg(feature = "plugins")]
mod plugins;
#[cfg(all(test, target_os = "macos"))]
mod policy_tests;
mod processes;
mod provider;
mod queue;
mod reconciliation;
mod recovery;
pub mod recovery_points;
#[cfg(feature = "remote")]
mod remote;
mod request_recovery;
mod requests;
mod resources;
mod results;
mod rpc;
mod scheduler;
mod session;
mod session_context;
mod shared_read;
mod values;
mod visual_tools;
mod work_items;
mod work_router;
mod work_tools;

pub use approval_rules::{
    ApprovalRule, ApprovalRuleSource, ApprovalRulesFile, FileRules, RecoveryScope,
    RuleChangeOutcome, RuleChangeQuestion, RuleContext, RuleDecision, RulesSnapshot, device_rules,
};
pub use artifacts::RuntimeHostDispatch;
pub use audit::{AuditRecord, GrantRecord};
pub use background::{
    BackgroundCleanupInspection, BackgroundConfig, BackgroundLogPage, BackgroundStatus,
    BackgroundTaskView,
};
pub use bridge::{BridgeDispatchEvent, BridgeDispatchOrigin, BridgeDispatchPage};
pub use cancellation::CancelTarget;
pub use cayw_artifacts::{
    ActionIntent, ActionKind, ActionOutcome, ActionRecord, ActionRequest, ActionStatus,
    ArtifactKind, ArtifactPreview, ArtifactReconciledOutcome, ArtifactReconciliation,
    ArtifactReconciliationVerifier, ArtifactRecord, HostActionDispatch, PutArtifactRequest,
    RecoveryBundle, UpdateArtifactRequest,
};
pub use cayw_context::{CostStatus, SessionLedgerSnapshot, SessionOverview};
pub use cayw_plannotator::{FeedbackDecision, FeedbackDraft, LiveFileVersion, StructuredFeedback};
pub use cayw_queue::{QueueError, TaskDispatch, TaskIntent};
pub use children::LocalAgents;
pub use collaboration::{
    PlanStep, PlanStepStatus, PlanView, QuestionAnswer, QuestionState, QuestionView,
};
pub use content::{ContentConfig, ContentScope, ContentView};
pub use context_overview::session_ledger_snapshot_from_model_requests;
pub use error::{RuntimeError, StorageFailure, WorkerFailure};
pub use fleet::{AgentRunMode, FleetMember, FleetMemberState, FleetView};
pub use input::{ImageInput, TaskInput};
pub use launch::{HeadlessConfig, PiCompatConfig};
pub use main_memory::{
    ApplyReport, MAX_MEMORY_ENTRY_ID_BYTES, MainMemory, MemoryCandidate, MemoryEntry, MemoryEvent,
    MemoryOperation, MemoryOrigin, MemoryQuery, MemoryQueryEntry, MemoryQueryView, MemoryScan,
    MemoryStatus, MemoryStatusView, PendingMemoryCandidate, RejectedCandidate, SourceType,
    UserEvidence, UserSource, user_evidence,
};
pub use model_approvals::ApprovalMode;
pub use model_requests::{
    ModelCostStatus, ModelRequestIdentity, ModelRequestLedger, ModelRequestObservation,
    ModelRequestOrigin, ModelRequestReconciledOutcome, ModelRequestReconciliation,
    ModelRequestReconciliationRecord, ModelRequestReconciliationVerifier, ModelRequestRecord,
    ModelRequestTerminal, ModelUsageObservation,
};
pub use permissions::{ApprovalChoice, ApprovalQuestion, ScopedPermission};
pub use plannotator::PlanFeedbackInput;
pub use processes::{ProcessCleanupInspection, ProcessCleanupProcess};
pub use provider::{ConfiguredProvider, ProviderApi, ProviderConfig, ProviderService};
pub use queue::{TaskPriority, TaskRecord, TaskState};
pub use requests::RequestPolicy;
pub use resources::{
    ResourceCapability, ResourcePolicy, ResourceUsage, ResourceView, TaskResources,
};
pub use results::{
    ResultHandleView, ResultPage, ResultScope, ResultSnippet, ResultStorageContent,
    ResultStorageIdentity, ResultStorageInspection, ResultStorageObservation, ResultStoragePending,
    ResultStorageState,
};
pub use scheduler::SchedulerView;
pub use session::{SessionBindingView, SessionView};
pub use session_context::{
    ContextMaintenanceStatus, MaintenanceReconciliation, MaintenanceReconciliationRecord,
};
pub use work_items::{
    AcceptanceCheck, AcceptanceCriterion, AcceptanceRecord, AcceptanceResult, AcceptanceSource,
    InputRecord, InputState, InputStateEvent, LateWorkResult, Notification, NotificationDecision,
    NotificationStatus, ProactiveMode, ProactiveStatus, ProactiveTriggerOutcome, WorkItem,
    WorkItemSpec, WorkItems, WorkLifecycle, WorkSessionRef, WorkTaskRef,
};
pub use work_router::{
    WorkControl, WorkDispatchReply, WorkDispatchRequest, WorkOwner, WorkRouter, WorkRouterError,
    WorkSessionNotice, WorkSessionNoticeReply, WorkStatusReport, WorkTargetOutcome, WorkTaskQuery,
};

use cayw_ai::{CancellationToken, Model, Provider, ToolDefinition};
use cayw_core::{ApprovalRequest, EventRecord, SessionStore};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Clone)]
pub struct RuntimeConfig {
    pub max_concurrent_runs: usize,
    /// Includes running, approval-waiting and draining tasks. Only one task
    /// per session can claim execution at a time.
    pub max_queued_runs: usize,
    /// Promote a ready task after this many other dispatches. New arrivals cannot
    /// increase its bound of fairness_after_dispatches + max_queued_runs - 1.
    pub fairness_after_dispatches: usize,
    /// Persistent execution admission declarations; these do not limit actual RSS.
    pub resources: ResourcePolicy,
    /// Optional Device-authoritative text outside the model's workspace.
    pub content: Option<ContentConfig>,
    /// Optional persistent background commands (F13).
    pub background: Option<BackgroundConfig>,
    pub max_prompt_bytes: Option<usize>,
    pub max_history_bytes: Option<usize>,
    pub max_event_bytes: Option<usize>,
    /// Task budgets are off unless the trusted host configures them. `None`
    /// means the limit is not applied at all.
    pub max_total_tokens: Option<u64>,
    pub max_turns: Option<usize>,
    pub max_run_time: Option<Duration>,
    pub max_queue_time: Option<Duration>,
    pub max_capability_calls: Option<usize>,
    pub max_capability_bytes: Option<usize>,
    /// Soft UTF-8 JSON size (bytes) above which Host/tool results are stored in
    /// ContentStore and replaced with a result handle stub for the model.
    /// Requires `content`. `0` disables. Default: 32 KiB.
    pub auto_externalize_threshold_bytes: usize,
    pub grant_lifetime: Duration,
    pub codemode: cayw_codemode::Limits,
    pub cells: cayw_cells::CellLimits,
    /// Process profiles, Git executable and existing host services are explicit.
    pub host: cayw_host::HostConfig,
    /// Explicit opt-in to local child sessions with independent permissions.
    pub local_agents: Option<LocalAgents>,
    /// Trusted SDK input: the host's already-created Registry.consumer(). Each
    /// external call receives its own immutable scope; Runtime creates no source.
    /// Cannot be combined with host.external, the raw platform service boundary.
    pub bridge: Option<cayw_bridge::Bridge>,
    /// Exact capability + canonical JSON arguments, supplied by the trusted host.
    /// This remains only a one-time exact pre-authorization for this Runtime.
    pub permissions: Vec<ScopedPermission>,
    /// Who decides pending operations. The local Client selects ModelAuto;
    /// explicit SDK runtimes keep host-controlled decisions by default.
    pub approval_mode: ApprovalMode,
    /// Device-level approval rules. With `None`, pending operations use the
    /// configured approval mode. The Client captures the current rule version
    /// for each dispatched task.
    pub approval_rules: Option<Arc<dyn approval_rules::ApprovalRuleSource>>,
    /// This Runtime serves the main-session workspace. Only then may the
    /// built-in rules release its own local reads, memory and dispatches.
    pub main_session: bool,
    /// Enable background model-backed context summaries, compression and
    /// main-session memory extraction even when `Model::context_window` is
    /// omitted (using the conservative fallback window). Bare SDK runtimes
    /// default to `false` unless `Model::context_window` is set; product hosts
    /// (`HeadlessConfig::into_runtime_config`) set this to `true`.
    pub background_model_maintenance: bool,
    /// Proactive work mode. It is separate from approval rules: changing it
    /// never changes which operations are allowed or asked about.
    pub proactive_mode: work_items::ProactiveMode,
    /// User-configured notification targets that `notify.send` may use.
    pub notification_targets: Vec<String>,
    /// Directories covered by the current recovery points. This is recovery
    /// information, not a prerequisite for operation approval.
    pub recovery_scope: Option<approval_rules::RecoveryScope>,
    /// Private Git recovery points. `None` (SDK and fully explicit Headless)
    /// leaves the workspace without automatic snapshots; the local Client
    /// supplies a default configuration.
    pub recovery: Option<recovery_points::RecoveryConfig>,
    /// Additional task request approval for these exact existing Host operations.
    pub request_policy: Option<RequestPolicy>,
    /// Persisted authority configuration must agree across Runtime connections.
    pub request_limits: cayw_requests::RequestConfig,
    /// Trusted host policy for original-effect receipts. Absence denies reconciliation.
    pub reconciliation_verifier: Option<Arc<dyn cayw_core::ReconciliationVerifier>>,
    /// Trusted host policy for exact model-request non-dispatch or complete
    /// reported-usage evidence. Absence denies new reconciliation decisions.
    pub model_request_reconciliation_verifier: Option<Arc<dyn ModelRequestReconciliationVerifier>>,
    /// Trusted host policy for artifact action / tool outcome receipts.
    pub artifact_reconciliation_verifier:
        Option<Arc<dyn cayw_artifacts::ArtifactReconciliationVerifier>>,
    /// Optional externally supplied shared plugin registry.
    #[cfg(feature = "plugins")]
    pub plugin_registry: Option<Arc<cayw_plugins::PluginRegistry>>,
}
impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            max_concurrent_runs: cayw_queue::QueuePolicy::UNLIMITED,
            max_queued_runs: cayw_queue::QueuePolicy::UNLIMITED,
            fairness_after_dispatches: 8,
            resources: ResourcePolicy::default(),
            content: None,
            background: None,
            max_prompt_bytes: None,
            max_history_bytes: None,
            max_event_bytes: None,
            max_total_tokens: None,
            max_turns: None,
            max_run_time: None,
            max_queue_time: None,
            max_capability_calls: None,
            max_capability_bytes: None,
            auto_externalize_threshold_bytes:
                crate::results::DEFAULT_AUTO_EXTERNALIZE_THRESHOLD_BYTES,
            grant_lifetime: Duration::from_secs(300),
            codemode: Default::default(),
            cells: Default::default(),
            host: Default::default(),
            local_agents: None,
            bridge: None,
            permissions: vec![],
            approval_mode: ApprovalMode::Explicit,
            approval_rules: None,
            main_session: false,
            background_model_maintenance: false,
            proactive_mode: work_items::ProactiveMode::Off,
            notification_targets: Vec::new(),
            recovery_scope: None,
            recovery: None,
            request_policy: None,
            request_limits: Default::default(),
            reconciliation_verifier: None,
            model_request_reconciliation_verifier: None,
            artifact_reconciliation_verifier: None,
            #[cfg(feature = "plugins")]
            plugin_registry: None,
        }
    }
}
impl RuntimeConfig {
    fn validate(&self) -> Result<(), RuntimeError> {
        bridge::validate_config(self)?;
        children::validate(self.local_agents.as_ref())?;
        self.resources.validate()?;
        if let Some(content) = &self.content {
            content.validate()?;
        }
        let budgets_invalid = self.max_total_tokens == Some(0)
            || self.max_turns == Some(0)
            || self.max_capability_calls == Some(0)
            || self.max_capability_bytes == Some(0)
            || self.max_prompt_bytes == Some(0)
            || self.max_history_bytes == Some(0)
            || self.max_event_bytes == Some(0)
            || [self.max_run_time, self.max_queue_time]
                .into_iter()
                .flatten()
                .any(|d| d.is_zero() || std::time::Instant::now().checked_add(d).is_none());
        if self.max_concurrent_runs == 0
            || self.max_concurrent_runs > i64::MAX as usize
            || self.max_queued_runs < self.max_concurrent_runs
            || self.max_queued_runs > i64::MAX as usize
            || self.fairness_after_dispatches == 0
            || self.fairness_after_dispatches > i64::MAX as usize
            || self
                .fairness_after_dispatches
                .checked_add(self.max_queued_runs - 1)
                .is_none()
            || budgets_invalid
            || self.grant_lifetime.is_zero()
            || std::time::Instant::now()
                .checked_add(self.grant_lifetime)
                .is_none()
        {
            return Err(RuntimeError::InvalidInput(
                "runtime budgets must be positive and queue capacity must cover concurrency".into(),
            ));
        }
        Ok(())
    }
}

/// One optional Runtime service that was disabled instead of stopping startup.
/// The reason is user-facing and never contains credentials or file contents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DisabledService {
    pub name: String,
    pub reason: String,
}

impl From<cayw_host::DisabledService> for DisabledService {
    fn from(service: cayw_host::DisabledService) -> Self {
        Self {
            name: service.name.into(),
            reason: service.reason,
        }
    }
}

/// Map a capability name to the optional service that owns it.
pub(crate) fn service_for_capability(name: &str) -> Option<&'static str> {
    if name.starts_with("web.") {
        Some("web_access")
    } else if name.starts_with("vision.") {
        Some("vision")
    } else if name.starts_with("bg.") {
        Some("background")
    } else if name.starts_with("mcp.") || name.starts_with("skills.") {
        Some("mcp")
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Health {
    pub status: &'static str,
    pub protocol_version: u32,
    pub running: usize,
    pub queued: usize,
    pub max_concurrent_runs: usize,
    pub provider: String,
    pub model: String,
    pub approval_mode: ApprovalMode,
    pub disabled_services: Vec<DisabledService>,
}

struct ActiveRun {
    task: queue::TaskLease,
    cancel: CancellationToken,
    unknown: Arc<std::sync::atomic::AtomicBool>,
}
pub(crate) struct Inner {
    store: Arc<SessionStore>,
    cells: Arc<cayw_cells::SqliteJournal>,
    reads: Arc<cayw_cells::ReadCoordinator>,
    journal: audit::AuditDb,
    queue: queue::Queue,
    requests: Arc<cayw_requests::RequestStore>,
    coordination: coordination::Coordination,
    process_journal: processes::ProcessJournal,
    processes: Mutex<BTreeMap<String, Arc<cayw_host::Host>>>,
    content: Option<Arc<cayw_content::ContentStore>>,
    background: Option<Arc<background::BackgroundRegistry>>,
    root: PathBuf,
    host_root: cayw_host::Host,
    acceptance_root: cayw_host::ReadOnlyWorkspace,
    disabled_services: Vec<DisabledService>,
    /// Operation IDs from a configured request policy whose owning service is
    /// disabled. Opening succeeds; using one reports the reason.
    disabled_operations: BTreeMap<String, String>,
    selection: Mutex<ConfiguredProvider>,
    context: Mutex<session_context::SessionContexts>,
    memory: main_memory::MainMemory,
    work_items: work_items::WorkItems,
    /// Injected by the unique local Client. Headless/SDK Runtimes have none and
    /// cannot claim another workspace was updated.
    work_router: Mutex<Option<Arc<dyn work_router::WorkRouter>>>,
    /// Set on a child workspace by the Client. The child uses it to record a
    /// review and to tell the main session that a dispatched task changed state.
    work_owner: Mutex<Option<Arc<dyn work_router::WorkOwner>>>,
    /// Status reports that could not be steered or started because their owning
    /// main session was busy. Only that session's next turn says them.
    pending_status_reports: Mutex<Vec<work_router::PendingStatusReport>>,
    /// Session notices (without a status report) that were steered into a run
    /// which ended before consuming them. Delivered after that session is free.
    pending_session_notices: Mutex<Vec<(String, work_router::WorkSessionNotice)>>,
    /// Notices offered to a live run through `try_steer`. The run's closer
    /// matches them against the unconsumed steering it gets back.
    steered_notices: Mutex<Vec<execution::SteeredNotice>>,
    next_steered_notice: std::sync::atomic::AtomicU64,
    /// Wakes the due-check loop when a check time is written or a session
    /// becomes free. The wait itself is the WorkItem's `next_check_at`.
    due_checks: Arc<Notify>,
    due_loop_started: AtomicBool,
    /// The last due-check scan that failed. Cleared by the next successful scan.
    due_report_error: Mutex<Option<String>>,
    recovery: Option<recovery_points::RecoveryPoints>,
    config: RuntimeConfig,
    active: Mutex<BTreeMap<String, ActiveRun>>,
    budget_locks: Mutex<BTreeMap<String, Weak<tokio::sync::Mutex<()>>>>,
    /// Requests this process currently has in flight, keyed by request id.
    /// The projection uses this to tell live holds from crash-abandoned ones.
    in_flight: Mutex<BTreeMap<String, ModelRequestIdentity>>,
    fleet: fleet::FleetRegistry,
    /// Live agent control for the session that is running a task. Used to deliver
    /// a status notice without enqueueing a second task.
    session_controls: Mutex<BTreeMap<String, cayw_agent::AgentControl>>,
    /// Test-only barrier: runs once inside the Agent's `AgentEnd` window, after
    /// the final turn decided to stop and before the run is released.
    #[cfg(test)]
    agent_end_hook: Mutex<Option<AgentEndHook>>,
    binding_cache: session::BindingCache,
    changed: Notify,
    submissions_changed: Arc<Notify>,
    submission_loop_started: AtomicBool,
    submission_error: Mutex<Option<String>>,
    inspector_prefix: Mutex<Option<(String, u64, cayw_run_inspector::RuntimeEventInspector)>>,
    approvals: Notify,
    maintenance_cancel: CancellationToken,
    /// Per-session background memory-writer queue state so consecutive turns on
    /// the same session serialize in the background without blocking foreground prompts.
    memory_writer_queues: Mutex<BTreeMap<String, memory_writer::MemoryWriterQueue>>,
    /// Rule modifications shown in a main-session conversation, never saved
    /// until the user's exact confirmation. Keyed by session id.
    pending_rule_changes: Mutex<BTreeMap<String, approval_rules::PendingRuleChange>>,
    /// Serializes reading the device rule version, appending, and writing it.
    rule_edit: Mutex<()>,
    plannotator: Mutex<plannotator::PlannotatorState>,
    artifacts: Mutex<artifacts::ArtifactState>,
    #[cfg(feature = "plugins")]
    registry: Arc<cayw_plugins::PluginRegistry>,
}

impl Inner {
    pub(crate) fn disabled_operation_reason(&self, arguments: &serde_json::Value) -> Option<&str> {
        let id = arguments.get("operation_id")?.as_str()?;
        self.disabled_operations.get(id).map(String::as_str)
    }

    pub(crate) fn budget_lock(&self, budget_session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = lock(&self.budget_locks);
        locks.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = locks.get(budget_session_id).and_then(Weak::upgrade) {
            existing
        } else {
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            locks.insert(budget_session_id.to_string(), Arc::downgrade(&lock));
            lock
        }
    }

    pub(crate) fn in_flight_requests(&self) -> BTreeMap<String, ModelRequestIdentity> {
        lock(&self.in_flight).clone()
    }

    pub(crate) fn mark_in_flight(&self, identity: ModelRequestIdentity) {
        lock(&self.in_flight).insert(identity.request_id.clone(), identity);
    }

    pub(crate) fn clear_in_flight(&self, request_id: &str) {
        lock(&self.in_flight).remove(request_id);
    }

    /// Current recovery coverage for approval decisions. Disabling recovery
    /// turns this into `None`, so rewrites and deletions ask again. The
    /// snapshot state's out-of-scope sample is added as explicit exclusions.
    pub(crate) fn recovery_scope(&self) -> Option<RecoveryScope> {
        let base = self.config.recovery_scope.as_ref()?;
        match self.recovery.as_ref() {
            Some(recovery) => recovery.approval_scope(base),
            None => Some(base.clone()),
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.maintenance_cancel.cancel();
    }
}

#[cfg(test)]
pub(crate) type AgentEndHook = Box<dyn FnOnce(&Runtime, &str) + Send>;

#[derive(Clone)]
pub struct Runtime {
    pub(crate) inner: Arc<Inner>,
}
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn recovery_outcome(outcome: &recovery_points::SnapshotOutcome) -> serde_json::Value {
    match outcome {
        recovery_points::SnapshotOutcome::Disabled => {
            serde_json::json!({"status":"disabled"})
        }
        recovery_points::SnapshotOutcome::Unavailable { warning } => {
            serde_json::json!({"status":"unavailable","warning":warning})
        }
        recovery_points::SnapshotOutcome::Ready {
            id,
            created,
            complete,
            out_of_scope,
            out_of_scope_sample,
            warning,
        } => serde_json::json!({
            "status":"ready",
            "snapshot":id,
            "created":created,
            "complete":complete,
            "out_of_scope":out_of_scope,
            "out_of_scope_sample":out_of_scope_sample,
            "warning":warning,
        }),
    }
}

fn validate_model_context_window(model: &Model) -> Result<(), RuntimeError> {
    if model
        .context_window
        .is_some_and(|window| !(1..=cayw_context::MAX_CONTEXT_WINDOW).contains(&window))
    {
        return Err(RuntimeError::InvalidInput(format!(
            "model context window must be 1..={}",
            cayw_context::MAX_CONTEXT_WINDOW
        )));
    }
    Ok(())
}

impl Runtime {
    /// Opens existing sessions and tasks without reclaiming or replaying work.
    /// Queued tasks require `resume`; running tasks require explicit `recover`.
    pub fn open(
        store_path: impl AsRef<Path>,
        workspace: impl AsRef<Path>,
        provider: Arc<dyn Provider>,
        model: Model,
        config: RuntimeConfig,
    ) -> Result<Self, RuntimeError> {
        let mut config = config;
        if config.max_concurrent_runs == cayw_queue::QueuePolicy::UNLIMITED {
            config.max_concurrent_runs = config.max_queued_runs;
        }
        config.validate()?;
        if model.provider.trim().is_empty() || model.id.trim().is_empty() {
            return Err(RuntimeError::InvalidInput(
                "model and provider must be explicit".into(),
            ));
        }
        validate_model_context_window(&model)?;
        if model.max_output_tokens == Some(0) {
            return Err(RuntimeError::InvalidInput(
                "model output token limit must be positive".into(),
            ));
        }
        let root = workspace
            .as_ref()
            .canonicalize()
            .map_err(|error| RuntimeError::Workspace(error.to_string()))?;
        if !root.is_dir() {
            return Err(RuntimeError::Workspace(
                "workspace must be a directory".into(),
            ));
        }
        let store = SessionStore::open(store_path.as_ref())?;
        let store = Arc::new(match &config.reconciliation_verifier {
            Some(verifier) => store.with_reconciliation_verifier(verifier.clone()),
            None => store,
        });
        let coordination = coordination::Coordination::new(store_path.as_ref())?;
        let _opening_policy = coordination.opening_policy(store_path.as_ref())?;
        let cells = Arc::new(
            cayw_cells::SqliteJournal::open(
                store_path
                    .as_ref()
                    .canonicalize()
                    .map_err(|error| RuntimeError::Workspace(error.to_string()))?,
            )
            .map_err(|error| RuntimeError::Workspace(error.to_string()))?,
        );
        // The read coordinator validates captured bytes before they settle. Use
        // the Host's own result cap here; the durable Core bound still applies
        // before the terminal, Cells projection or model presentation.
        let mut read_limits = config.cells.clone();
        if let Some(host_cap) = config.host.max_result_bytes {
            read_limits.item_bytes = Some(
                read_limits
                    .item_bytes
                    .map_or(host_cap, |current| current.max(host_cap)),
            );
        }
        if let (Some(item_cap), Some(token_cap)) =
            (read_limits.item_bytes, read_limits.max_output_tokens)
        {
            read_limits.max_output_tokens = Some(token_cap.max(item_cap.saturating_add(1024)));
        }
        let reads = cayw_cells::ReadCoordinator::new(
            vec![cayw_cells::ReadPolicy {
                capability: "fs.read".into(),
                reuse: true,
                coalesce: true,
            }],
            read_limits,
        )
        .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
        let journal = audit::AuditDb::open(store_path.as_ref())?;
        let process_journal = processes::ProcessJournal::open(store_path.as_ref())?;
        let queue = queue::Queue::open_with_resources(
            store_path.as_ref(),
            config.max_concurrent_runs,
            config.max_queued_runs,
            config.fairness_after_dispatches,
            &config.resources,
        )?;
        // Open ContentStore before Host so F02 can externalize filtered originals
        // into the same Device store Runtime already holds for content.*.
        let content = content::open(store_path.as_ref(), &root, config.content.as_ref())?;
        let mut disabled_services = Vec::new();
        let background = match config.background.take() {
            Some(cfg) => {
                let opened = (|| -> Result<Arc<background::BackgroundRegistry>, RuntimeError> {
                    let host_cfg = bridge::effective_host_config(&config);
                    let runner = Arc::new(
                        cayw_host::runner(&host_cfg)
                            .map_err(|e| RuntimeError::Workspace(e.to_string()))?,
                    );
                    Ok(Arc::new(background::BackgroundRegistry::open_with_runner(
                        store_path.as_ref(),
                        &cfg,
                        runner,
                        coordination.clone(),
                    )?))
                })();
                match opened {
                    Ok(registry) => {
                        config.background = Some(cfg);
                        Some(registry)
                    }
                    Err(error) => {
                        disabled_services.push(DisabledService {
                            name: "background".into(),
                            reason: error.to_string(),
                        });
                        None
                    }
                }
            }
            None => None,
        };
        if config.content.is_none() && config.host.output_filter.take().is_some() {
            disabled_services.push(DisabledService {
                name: "output_filter".into(),
                reason: "output_filter requires content".into(),
            });
        }
        let host_root = cells::catalog_host(&root, bridge::effective_host_config(&config))?;
        disabled_services.extend(
            host_root
                .disabled_services()
                .iter()
                .cloned()
                .map(DisabledService::from),
        );
        let mut disabled_operations = BTreeMap::new();
        // Without a bridge or an explicit external Host there is no MCP or Pi
        // catalog in the Host. Keep the policy usable and report the reason when
        // one of its operations is used instead of failing the whole workspace.
        let external_unavailable = config.bridge.is_none() && config.host.external.is_none();
        if let Some(policy) = config.request_policy.as_mut() {
            if policy.operations.is_empty() {
                return Err(RuntimeError::InvalidInput(
                    "request policy must select at least one operation".into(),
                ));
            }
            policy.operations.retain(|operation| {
                let reason = match service_for_capability(&operation.capability) {
                    Some("mcp") if external_unavailable => {
                        Some("MCP and Pi sources are not installed".to_string())
                    }
                    Some(service) => disabled_services
                        .iter()
                        .find(|service_status| service_status.name == service)
                        .map(|service_status| service_status.reason.clone()),
                    None => None,
                };
                match reason {
                    Some(reason) => {
                        disabled_operations.insert(operation.id.clone(), reason);
                        false
                    }
                    None => true,
                }
            });
            // Keep the policy even when every operation is disabled, so the
            // request tools stay advertised and using one reports its reason.
        }
        // RequestStore owns its authority fence and database as one unit. It
        // must not mistake the pre-existing Core database for a new authority.
        let requests = Arc::new(request_recovery::open_requests(
            store_path.as_ref(),
            config.request_limits.clone(),
        )?);
        // An amendment in a later domain temporarily releases this opener's
        // shared policy lock. Check all domains after the last such transition;
        // no check may amend policy or reopen the held content root.
        drop(_opening_policy);
        queue.check_policy(
            config.max_concurrent_runs,
            config.max_queued_runs,
            config.fairness_after_dispatches,
            &config.resources,
        )?;
        content::check_binding(
            store_path.as_ref(),
            config.content.as_ref(),
            content.as_deref(),
        )?;
        if cayw_requests::RequestStore::persisted_config(requests.path())? != requests.config() {
            return Err(cayw_requests::RequestError::PolicyMismatch.into());
        }
        let recovery = match &config.recovery {
            Some(recovery) => {
                let state_dir = store_path
                    .as_ref()
                    .parent()
                    .ok_or_else(|| {
                        RuntimeError::Workspace(
                            "runtime database path has no recovery state directory".into(),
                        )
                    })?
                    .to_path_buf();
                Some(recovery_points::RecoveryPoints::open(
                    &root,
                    state_dir,
                    recovery.clone(),
                ))
            }
            None => None,
        };
        let acceptance_root = host_root
            .read_only_workspace()
            .map_err(|error| RuntimeError::Workspace(error.to_string()))?;
        let memory = main_memory::MainMemory::open(&root);
        let work_items = work_items::WorkItems::open(store_path.as_ref())?;
        let rt = Self {
            inner: Arc::new(Inner {
                store,
                cells,
                reads,
                journal,
                queue,
                requests,
                coordination,
                process_journal,
                processes: Mutex::new(BTreeMap::new()),
                content,
                background,
                root,
                host_root,
                acceptance_root,
                disabled_services,
                disabled_operations,
                selection: Mutex::new(ConfiguredProvider { provider, model }),
                context: Mutex::new(session_context::SessionContexts::new(
                    store_path.as_ref().parent().map(Path::to_path_buf),
                )),
                memory,
                work_items,
                work_router: Mutex::new(None),
                work_owner: Mutex::new(None),
                pending_status_reports: Mutex::new(Vec::new()),
                pending_session_notices: Mutex::new(Vec::new()),
                steered_notices: Mutex::new(Vec::new()),
                next_steered_notice: std::sync::atomic::AtomicU64::new(0),
                due_checks: Arc::new(Notify::new()),
                due_loop_started: AtomicBool::new(false),
                due_report_error: Mutex::new(None),
                recovery,
                active: Mutex::new(BTreeMap::new()),
                budget_locks: Mutex::new(BTreeMap::new()),
                in_flight: Mutex::new(BTreeMap::new()),
                fleet: fleet::FleetRegistry::default(),
                session_controls: Mutex::new(BTreeMap::new()),
                #[cfg(test)]
                agent_end_hook: Mutex::new(None),
                binding_cache: session::BindingCache::default(),
                changed: Notify::new(),
                submissions_changed: Arc::new(Notify::new()),
                submission_loop_started: AtomicBool::new(false),
                submission_error: Mutex::new(None),
                inspector_prefix: Mutex::new(None),
                approvals: Notify::new(),
                maintenance_cancel: CancellationToken::new(),
                memory_writer_queues: Mutex::new(BTreeMap::new()),
                pending_rule_changes: Mutex::new(BTreeMap::new()),
                rule_edit: Mutex::new(()),
                plannotator: Mutex::new(plannotator::PlannotatorState::default()),
                // Placeholder; replaced immediately after Arc construction with Weak dispatch.
                artifacts: Mutex::new(artifacts::ArtifactState {
                    workspace: cayw_artifacts::ArtifactWorkspace::new(),
                }),
                #[cfg(feature = "plugins")]
                registry: config
                    .plugin_registry
                    .clone()
                    .unwrap_or_else(|| Arc::new(cayw_plugins::PluginRegistry::new())),
                config,
            }),
        };
        *crate::lock(&rt.inner.artifacts) =
            artifacts::new_state(Arc::downgrade(&rt.inner), store_path.as_ref());
        rt.capabilities()?; // Validate actual injected Host configuration before serving.
        rt.ensure_due_reports();
        rt.ensure_submissions();
        Ok(rt)
    }
    /// Trusted host access to Core storage. Runtime recovery must use
    /// [`Self::recover`] so original executor cleanup is checked first.
    pub fn store(&self) -> &SessionStore {
        &self.inner.store
    }
    /// Read one durable approval without exposing mutable Core operations.
    pub fn approval(
        &self,
        session_id: &str,
        approval_id: &str,
    ) -> Result<ApprovalRequest, RuntimeError> {
        Ok(self.inner.store.approval(session_id, approval_id)?)
    }
    /// The exact question and three reply options to show in the main-session
    /// conversation for one still-pending original request.
    pub fn approval_question(
        &self,
        session_id: &str,
        approval_id: &str,
    ) -> Result<permissions::ApprovalQuestion, RuntimeError> {
        let approval = self.approval(session_id, approval_id)?;
        if approval.decision.is_some() {
            return Err(RuntimeError::StaleApproval);
        }
        Ok(permissions::question(
            &approval,
            self.inner.config.approval_mode,
        ))
    }
    /// Apply one main-session text answer to the original request. The reply must
    /// exactly equal one of the three option labels; it never goes through a
    /// model and cannot be supplied by tool output.
    pub fn answer_approval(
        &self,
        session_id: &str,
        approval_id: &str,
        reply: &str,
        actor: &str,
    ) -> Result<ApprovalRequest, RuntimeError> {
        let choice = ApprovalChoice::from_reply(reply).ok_or_else(|| {
            RuntimeError::InvalidInput(
                "approval reply must exactly match one of the offered options".into(),
            )
        })?;
        self.approve(session_id, approval_id, choice, actor)
    }
    pub fn workspace(&self) -> &Path {
        &self.inner.root
    }
    /// Observe an acceptance check through this Runtime's original Host root.
    /// The check produces no WorkItem acceptance record by itself.
    pub fn evaluate_acceptance(
        &self,
        check: &work_items::AcceptanceCheck,
    ) -> Result<bool, RuntimeError> {
        check.evaluate_root(&self.inner.acceptance_root)
    }
    /// Durable base memory and preferences. The authoritative directory exists
    /// only in the main-session workspace.
    pub fn memory(&self) -> &main_memory::MainMemory {
        &self.inner.memory
    }
    fn require_main_session(&self) -> Result<(), RuntimeError> {
        if self.inner.config.main_session {
            Ok(())
        } else {
            Err(RuntimeError::InvalidInput(
                "memory is only available in the main session workspace".into(),
            ))
        }
    }
    pub fn memory_status(&self) -> Result<main_memory::MemoryStatusView, RuntimeError> {
        self.require_main_session()?;
        self.inner.memory.status()
    }
    pub fn memory_entries(&self) -> Result<Vec<main_memory::MemoryEntry>, RuntimeError> {
        self.require_main_session()?;
        self.inner.memory.visible_entries()
    }
    pub fn pending_memory_candidates(
        &self,
    ) -> Result<Vec<main_memory::PendingMemoryCandidate>, RuntimeError> {
        self.require_main_session()?;
        self.inner.memory.pending_candidates()
    }
    pub fn shutdown_background(&self) {
        self.inner.maintenance_cancel.cancel();
    }
    /// Read conversation, work and recorded decisions inside one source range.
    /// This is read-only and omits forgotten ranges; `session.events` still
    /// returns the original records by cursor.
    pub fn query_memory(
        &self,
        query: main_memory::MemoryQuery,
    ) -> Result<main_memory::MemoryQueryView, RuntimeError> {
        self.require_main_session()?;
        let events = self.session_events(&query.session_id)?;
        self.inner.memory.query(&query, &events)
    }
    /// The verified user-input source set for one session's durable log.
    pub fn memory_user_evidence(
        &self,
        session_id: &str,
    ) -> Result<main_memory::UserEvidence, RuntimeError> {
        self.require_main_session()?;
        Ok(main_memory::user_evidence(
            &self.session_events(session_id)?,
        ))
    }
    /// Complete durable event log for one session, in cursor order.
    pub(crate) fn session_events(
        &self,
        session_id: &str,
    ) -> Result<Vec<cayw_core::EventRecord>, RuntimeError> {
        let cursor = self.get(session_id)?.cursor;
        let mut events = Vec::new();
        let mut after = 0;
        while after < cursor {
            let page = self
                .inner
                .store
                .events(session_id, after, cayw_core::MAX_EVENT_PAGE)?;
            if page.is_empty() {
                break;
            }
            after = page.last().expect("nonempty page").cursor;
            events.extend(page);
        }
        Ok(events)
    }
    /// Apply proposed memory writes. Every cited source must be a verified
    /// user-input turn; tool output, web pages and execution results are refused.
    pub fn apply_memory_candidates(
        &self,
        session_id: &str,
        candidates: &[main_memory::MemoryCandidate],
    ) -> Result<main_memory::ApplyReport, RuntimeError> {
        self.require_main_session()?;
        let evidence = self.memory_user_evidence(session_id)?;
        self.inner.memory.apply(&evidence, candidates)
    }
    /// Record a forget range. Original events and raw logs stay unchanged; later
    /// context and memory reads skip the range.
    pub fn forget_memory_range(
        &self,
        range: cayw_context::SourceRange,
        reason: &str,
    ) -> Result<(), RuntimeError> {
        self.require_main_session()?;
        self.inner
            .memory
            .forget(range, reason, main_memory::now_ms())
    }
    /// Dream organizes references of existing summaries only. Without explicit
    /// model text the body stays empty and no model call is made.
    pub fn dream_memory(
        &self,
        summaries: &[cayw_context::SummaryRecord],
        model_text: Option<&str>,
    ) -> Result<cayw_context::DreamPlan, RuntimeError> {
        self.require_main_session()?;
        self.inner.memory.dream(summaries, model_text)
    }
    pub fn context_summaries(
        &self,
        session_id: &str,
    ) -> Result<Vec<cayw_context::SummaryRecord>, RuntimeError> {
        let _ = self.get(session_id)?;
        Ok(lock(&self.inner.context).summaries(session_id))
    }
    pub fn memory_context_block(&self) -> Result<Option<String>, RuntimeError> {
        self.require_main_session()?;
        self.inner.memory.context_block()
    }
    /// Create a durable WorkItem in the main-session workspace. Acceptance
    /// criteria with an executable check are fixed here; the rest depend on the
    /// user's answer.
    pub fn create_work_item(
        &self,
        spec: work_items::WorkItemSpec,
    ) -> Result<work_items::WorkItem, RuntimeError> {
        self.require_main_session()?;
        let item = self.inner.work_items.create(spec)?;
        if item.next_check_at.is_some() {
            self.note_scheduled_check();
        }
        Ok(item)
    }
    /// A check time was stored. Start the due loop if this process can, and
    /// wake it so a sooner time is not missed.
    pub(crate) fn note_scheduled_check(&self) {
        self.ensure_due_reports();
        self.inner.due_checks.notify_waiters();
    }
    /// The last due-check failure, if the scan has not succeeded since. `None`
    /// means the last scan completed.
    pub fn due_report_error(&self) -> Option<String> {
        lock(&self.inner.due_report_error).clone()
    }
    fn ensure_due_reports(&self) {
        if !self.inner.config.main_session {
            return;
        }
        if self
            .inner
            .due_loop_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.inner.due_loop_started.store(false, Ordering::Release);
            return;
        };
        let inner = Arc::downgrade(&self.inner);
        let notified = self.inner.due_checks.clone();
        let cancel = self.inner.maintenance_cancel.clone();
        handle.spawn(async move {
            due_report_loop(inner, notified, cancel).await;
        });
    }
    pub fn work_item(&self, work_id: &str) -> Result<Option<work_items::WorkItem>, RuntimeError> {
        self.require_main_session()?;
        self.inner.work_items.get(work_id)
    }
    /// Install the unique local Client's workspace router. Only the main-session
    /// Runtime may receive one. Headless/SDK paths keep `None`, so a main session
    /// never claims that a dispatched workspace was updated without the Client.
    pub fn set_work_router(
        &self,
        router: Arc<dyn work_router::WorkRouter>,
    ) -> Result<(), RuntimeError> {
        self.require_main_session()?;
        let mut slot = lock(&self.inner.work_router);
        if slot.is_some() {
            return Err(RuntimeError::InvalidInput(
                "a work router is already installed".into(),
            ));
        }
        *slot = Some(router);
        Ok(())
    }
    /// Install the link a child workspace uses to record a review and to report
    /// task status. The main session does not receive one; it is the owner.
    pub fn set_work_owner(
        &self,
        owner: Arc<dyn work_router::WorkOwner>,
    ) -> Result<(), RuntimeError> {
        if self.inner.config.main_session {
            return Err(RuntimeError::InvalidInput(
                "the main session does not report its own work".into(),
            ));
        }
        let mut slot = lock(&self.inner.work_owner);
        if slot.is_some() {
            return Err(RuntimeError::InvalidInput(
                "a work owner is already installed".into(),
            ));
        }
        *slot = Some(owner);
        Ok(())
    }
    /// Store a program-check result the child session already observed in its own
    /// workspace. This does not read a file and does not run the check again.
    pub fn record_child_program_acceptance(
        &self,
        work_id: &str,
        criterion_id: &str,
        passed: bool,
        evidence: String,
    ) -> Result<work_items::WorkItem, RuntimeError> {
        self.require_main_session()?;
        self.inner.work_items.record_program_acceptance_at(
            work_id,
            criterion_id,
            passed,
            vec![evidence],
            "child-session",
            cayw_ai::timestamp_ms(),
        )
    }
    /// Tell the owning main session that a dispatched task reached a terminal
    /// state. A running session is steered. An idle session gets one task whose
    /// only job is to tell the user. A session that cannot take either keeps the
    /// report for the next turn. This does not inspect the child's files.
    pub fn relay_task_status(
        &self,
        report: work_router::WorkStatusReport,
    ) -> Result<work_router::WorkSessionNoticeReply, RuntimeError> {
        self.require_main_session()?;
        if report.work_id.trim().is_empty()
            || report.task_id.trim().is_empty()
            || report.state.trim().is_empty()
        {
            return Err(RuntimeError::InvalidInput(
                "a status report needs a work id, task id, and state".into(),
            ));
        }
        let item = self
            .inner
            .work_items
            .get(&report.work_id)?
            .ok_or_else(|| RuntimeError::InvalidInput("WorkItem not found".into()))?;
        let notice = work_router::WorkSessionNotice {
            workspace: "local".into(),
            sessions: vec![item.owner_main_session_id.clone()],
            text: work_router::status_notice_text(&report),
            work_id: report.work_id.clone(),
            dispatch_key: format!("status-notice:{}", report.task_id),
            pause_version: item.pause_version,
            stop_version: item.stop_version,
        };
        match self.deliver_notice(&notice, Some(&report)) {
            Ok(reply) if reply.delivered => Ok(reply),
            Ok(reply) => {
                execution::keep_status_report(
                    &self.inner,
                    work_router::PendingStatusReport {
                        owner_session_id: item.owner_main_session_id,
                        report,
                    },
                );
                Ok(reply)
            }
            Err(error) => {
                let reason = error.to_string();
                let owner_session_id = item.owner_main_session_id.clone();
                execution::keep_status_report(
                    &self.inner,
                    work_router::PendingStatusReport {
                        owner_session_id: owner_session_id.clone(),
                        report,
                    },
                );
                Ok(work_router::WorkSessionNoticeReply {
                    delivered: false,
                    steered: false,
                    session_id: Some(owner_session_id),
                    task_id: None,
                    reason: Some(reason),
                })
            }
        }
    }
    /// Tell the owning session that a stored check time has arrived. This reads
    /// the WorkItem row only. It does not open a file, run a check, or dispatch
    /// work. A session that cannot take the notice keeps the check time.
    pub fn deliver_due_work_reports(
        &self,
        now: u64,
    ) -> Result<Vec<work_router::WorkSessionNoticeReply>, RuntimeError> {
        self.require_main_session()?;
        let due = self.inner.work_items.due_items(now)?;
        let mut replies = Vec::new();
        for item in due {
            let Some(due_at) = item.next_check_at else {
                continue;
            };
            let session_id = item.owner_main_session_id.clone();
            // A live turn is not steered. The report is its own task, so it is not
            // mixed into work the session is already doing. The check time stays
            // until that task is accepted.
            match self.enqueue_dispatched(
                &session_id,
                crate::TaskInput {
                    text: work_items::due_report_text(&item),
                    images: Vec::new(),
                },
                cayw_requests::TaskIntent::General,
                crate::TaskPriority::Normal,
                crate::TaskResources::default(),
                crate::TaskDispatch {
                    work_id: item.work_id.clone(),
                    dispatch_key: format!("due-report:{}:{due_at}", item.work_id),
                    pause_version: item.pause_version,
                    stop_version: item.stop_version,
                },
            ) {
                Ok(task) => {
                    let started = if task.state == crate::TaskState::Queued {
                        self.start_queued(&task.id)
                    } else {
                        Ok(task)
                    };
                    match started {
                        Ok(task) => {
                            self.inner
                                .work_items
                                .consume_due_check(&item.work_id, due_at, now)?;
                            replies.push(work_router::WorkSessionNoticeReply {
                                delivered: true,
                                steered: false,
                                session_id: Some(session_id),
                                task_id: Some(task.id),
                                reason: None,
                            });
                        }
                        Err(RuntimeError::Busy) => replies.push(work_router::WorkSessionNoticeReply {
                            delivered: false,
                            steered: false,
                            session_id: Some(session_id),
                            task_id: None,
                            reason: Some(
                                "this session already has a live task, so the notice was not delivered"
                                    .into(),
                            ),
                        }),
                        Err(error) => return Err(error),
                    }
                }
                Err(RuntimeError::Busy) => replies.push(work_router::WorkSessionNoticeReply {
                    delivered: false,
                    steered: false,
                    session_id: Some(session_id),
                    task_id: None,
                    reason: Some(
                        "this session already has a live task, so the notice was not delivered"
                            .into(),
                    ),
                }),
                Err(error) => return Err(error),
            }
        }
        Ok(replies)
    }
    pub fn list_work_items(&self) -> Result<Vec<work_items::WorkItem>, RuntimeError> {
        self.require_main_session()?;
        self.inner.work_items.list()
    }
    /// Pause increments the version that is written into already-dispatched
    /// tasks. The target workspace refuses later capability calls at once.
    pub fn pause_work_item(&self, work_id: &str) -> Result<work_items::WorkItem, RuntimeError> {
        self.require_main_session()?;
        let item = self.inner.work_items.pause(work_id)?;
        self.inner
            .queue
            .pause_work(&item.work_id, item.pause_version)?;
        Ok(item)
    }
    pub async fn pause_work_item_routed(
        &self,
        work_id: &str,
    ) -> Result<(work_items::WorkItem, Vec<work_router::WorkTargetOutcome>), RuntimeError> {
        let item = self.pause_work_item(work_id)?;
        let workspaces = work_tools::external_workspaces(&item);
        let router = lock(&self.inner.work_router).clone();
        let outcomes = if workspaces.is_empty() {
            Vec::new()
        } else if let Some(router) = router {
            router
                .control(
                    work_router::WorkControl::Pause,
                    &item.work_id,
                    item.pause_version,
                    &workspaces,
                )
                .await
                .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?
        } else {
            Vec::new()
        };
        Ok((item, outcomes))
    }
    pub fn resume_work_item(&self, work_id: &str) -> Result<work_items::WorkItem, RuntimeError> {
        self.require_main_session()?;
        self.inner.work_items.resume(work_id)
    }
    /// Stop is terminal for this WorkItem and cancels every live task that was
    /// dispatched for it. Late results stay as facts and never redispatch.
    pub fn stop_work_item(&self, work_id: &str) -> Result<work_items::WorkItem, RuntimeError> {
        self.require_main_session()?;
        let item = self.inner.work_items.stop(work_id)?;
        self.inner
            .queue
            .stop_work(&item.work_id, item.stop_version)?;
        self.cancel_stopped_work_runs(&item.work_id);
        Ok(item)
    }
    pub async fn stop_work_item_routed(
        &self,
        work_id: &str,
    ) -> Result<(work_items::WorkItem, Vec<work_router::WorkTargetOutcome>), RuntimeError> {
        let item = self.stop_work_item(work_id)?;
        let workspaces = work_tools::external_workspaces(&item);
        let router = lock(&self.inner.work_router).clone();
        let outcomes = if workspaces.is_empty() {
            Vec::new()
        } else if let Some(router) = router {
            router
                .control(
                    work_router::WorkControl::Stop,
                    &item.work_id,
                    item.stop_version,
                    &workspaces,
                )
                .await
                .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?
        } else {
            Vec::new()
        };
        Ok((item, outcomes))
    }
    /// Run the fixed program check for one criterion. The result is observed
    /// here, so a model cannot map arbitrary tool output to a pass.
    pub fn evaluate_work_acceptance(
        &self,
        work_id: &str,
        criterion_id: &str,
    ) -> Result<work_items::WorkItem, RuntimeError> {
        self.require_main_session()?;
        self.inner.work_items.evaluate_acceptance_root_at(
            work_id,
            criterion_id,
            &self.inner.acceptance_root,
            "program",
            cayw_ai::timestamp_ms(),
        )
    }
    /// Write the user's own answer to a condition that cannot be checked by a
    /// program. The reference identifies the main-session answer.
    pub fn record_work_user_acceptance(
        &self,
        work_id: &str,
        criterion_id: &str,
        passed: bool,
        answer_ref: &str,
    ) -> Result<work_items::WorkItem, RuntimeError> {
        self.require_main_session()?;
        let item = self
            .inner
            .work_items
            .get(work_id)?
            .ok_or_else(|| RuntimeError::InvalidInput("WorkItem not found".into()))?;
        // The answer must be a real user-input log record in the owner main
        // session. Model text, tool output and web content are not answers.
        let evidence = self.memory_user_evidence(&item.owner_main_session_id)?;
        if !evidence
            .sources()
            .any(|source| source.log_id() == answer_ref)
        {
            return Err(RuntimeError::InvalidInput(
                "acceptance answer is not a verified main-session user input".into(),
            ));
        }
        self.inner
            .work_items
            .record_user_acceptance(work_id, criterion_id, passed, answer_ref)
    }
    /// Model completion reports are hints only. This always refuses to write a
    /// passing acceptance record.
    pub fn record_work_model_report(&self, work_id: &str, text: &str) -> Result<(), RuntimeError> {
        self.require_main_session()?;
        self.inner.work_items.record_model_report(work_id, text)
    }
    /// Persist a late result. It never reopens a paused/stopped WorkItem and
    /// never starts a second dispatch.
    pub fn record_work_late_result(
        &self,
        work_id: &str,
        task_id: &str,
        result_ref: &str,
        pause_version_at_dispatch: u64,
        stop_version_at_dispatch: u64,
    ) -> Result<work_items::LateWorkResult, RuntimeError> {
        self.require_main_session()?;
        self.inner.work_items.record_late_result(
            work_id,
            task_id,
            result_ref,
            pause_version_at_dispatch,
            stop_version_at_dispatch,
        )
    }
    pub fn ingest_input(
        &self,
        source: &str,
        source_event_id: &str,
        log_id: &str,
        session_id: &str,
    ) -> Result<work_items::InputRecord, RuntimeError> {
        self.require_main_session()?;
        self.inner
            .work_items
            .ingest_input(source, source_event_id, log_id, session_id)
    }
    pub fn transition_input(
        &self,
        log_id: &str,
        state: work_items::InputState,
        work_id: Option<&str>,
        result_ref: Option<&str>,
    ) -> Result<work_items::InputRecord, RuntimeError> {
        self.require_main_session()?;
        self.inner
            .work_items
            .transition_input(log_id, state, work_id, result_ref)
    }
    pub fn input_record(
        &self,
        log_id: &str,
    ) -> Result<Option<work_items::InputRecord>, RuntimeError> {
        self.require_main_session()?;
        self.inner.work_items.input(log_id)
    }
    /// Record a proactive trigger and its usage once. It never changes approval
    /// rules and never imposes a usage cap.
    pub fn trigger_proactive(
        &self,
        mode: work_items::ProactiveMode,
        rule_id: &str,
        condition_version: u64,
        work_id: &str,
        usage_tokens: u64,
    ) -> Result<work_items::ProactiveTriggerOutcome, RuntimeError> {
        self.require_main_session()?;
        if mode == work_items::ProactiveMode::Auto
            && let Some(item) = self.inner.work_items.get(work_id)?
            && item
                .session_refs
                .iter()
                .any(|r| r.workspace.as_deref().is_some_and(|w| w != "local"))
            && lock(&self.inner.work_router).is_none()
        {
            return Err(RuntimeError::InvalidInput(
                "workspace routing is unavailable; run the main session through the unique local Client".into(),
            ));
        }
        let outcome = self.inner.work_items.trigger_proactive(
            mode,
            rule_id,
            condition_version,
            work_id,
            usage_tokens,
        )?;
        let task = match &outcome {
            work_items::ProactiveTriggerOutcome::Dispatched {
                work_id,
                dispatch_key,
                rule_id,
                condition_version,
                ..
            } => {
                self.enqueue_proactive_dispatch(work_id, dispatch_key, rule_id, *condition_version)?
            }
            work_items::ProactiveTriggerOutcome::Duplicate {
                dispatch_key: Some(key),
                ..
            } => self.task_by_dispatch_key(key)?,
            _ => None,
        };
        Ok(outcome.with_task_id(task.map(|item| item.id)))
    }
    fn enqueue_proactive_dispatch(
        &self,
        work_id: &str,
        dispatch_key: &str,
        rule_id: &str,
        condition_version: u64,
    ) -> Result<Option<TaskRecord>, RuntimeError> {
        let Some(item) = self.inner.work_items.get(work_id)? else {
            return Err(RuntimeError::InvalidInput(format!(
                "unknown work item: {work_id}"
            )));
        };
        if item.lifecycle != work_items::WorkLifecycle::Open {
            return Err(RuntimeError::InvalidInput(format!(
                "cannot dispatch proactive trigger while work item {work_id} is {:?}",
                item.lifecycle
            )));
        }
        let has_external_target = item
            .session_refs
            .iter()
            .any(|r| r.workspace.as_deref().is_some_and(|w| w != "local"));
        if has_external_target {
            return Ok(None);
        }
        if let Some(existing) = self.task_by_dispatch_key(dispatch_key)? {
            self.inner.work_items.attach_task_ref(
                &item.work_id,
                work_items::WorkTaskRef {
                    task_id: existing.id.clone(),
                    session_id: Some(existing.session_id.clone()),
                    workspace: Some("local".into()),
                },
            )?;
            return Ok(Some(existing));
        }
        let session_exists = |sid: &str| -> Result<bool, RuntimeError> {
            match self.get(sid) {
                Ok(_) => Ok(true),
                Err(RuntimeError::Core(cayw_core::CoreError::SessionNotFound(_))) => Ok(false),
                Err(error) => Err(error),
            }
        };
        let session_has_live_task = |sid: &str| -> Result<bool, RuntimeError> {
            if lock(&self.inner.active).contains_key(sid) {
                return Ok(true);
            }
            let rows = self.tasks(sid)?;
            Ok(rows.iter().any(|row| {
                matches!(
                    row.state,
                    TaskState::Queued
                        | TaskState::Running
                        | TaskState::WaitingApproval
                        | TaskState::Draining
                )
            }))
        };
        let mut selected_session = None;
        for session_ref in &item.session_refs {
            if session_ref.workspace.as_deref().unwrap_or("local") == "local"
                && session_exists(&session_ref.session_id)?
            {
                selected_session = Some(session_ref.session_id.clone());
                break;
            }
        }
        let session_id = if let Some(existing_session) = selected_session {
            existing_session
        } else if session_exists(&item.owner_main_session_id)?
            && !session_has_live_task(&item.owner_main_session_id)?
        {
            item.owner_main_session_id.clone()
        } else {
            let created = self.create(Some(format!("Proactive: {}", item.title)))?;
            self.inner.work_items.attach_session_ref(
                &item.work_id,
                work_items::WorkSessionRef {
                    session_id: created.id.clone(),
                    workspace: Some("local".into()),
                },
            )?;
            created.id
        };
        let task = self.enqueue_dispatched(
            &session_id,
            TaskInput {
                text: format!(
                    "Proactive trigger ({rule_id} v{condition_version}) for WorkItem {}: {}",
                    item.title, item.goal
                ),
                images: Vec::new(),
            },
            TaskIntent::General,
            TaskPriority::Normal,
            TaskResources::default(),
            TaskDispatch {
                work_id: item.work_id.clone(),
                dispatch_key: dispatch_key.to_owned(),
                pause_version: item.pause_version,
                stop_version: item.stop_version,
            },
        )?;
        self.inner.work_items.attach_task_ref(
            &item.work_id,
            work_items::WorkTaskRef {
                task_id: task.id.clone(),
                session_id: Some(session_id),
                workspace: Some("local".into()),
            },
        )?;
        Ok(Some(task))
    }
    pub async fn run_proactive_dispatch(
        &self,
        outcome: &work_items::ProactiveTriggerOutcome,
    ) -> Result<Option<TaskRecord>, RuntimeError> {
        let (work_id, dispatch_key, rule_id, condition_version) = match outcome {
            work_items::ProactiveTriggerOutcome::Dispatched {
                work_id,
                dispatch_key,
                rule_id,
                condition_version,
                ..
            } => (
                work_id.clone(),
                dispatch_key.clone(),
                rule_id.clone(),
                *condition_version,
            ),
            work_items::ProactiveTriggerOutcome::Duplicate {
                dispatch_key: Some(key),
                ..
            } => {
                let Some((rule_id, condition_version, work_id)) = self
                    .inner
                    .work_items
                    .proactive_trigger_by_dispatch_key(key)?
                else {
                    return Err(RuntimeError::InvalidInput(format!(
                        "unknown proactive dispatch key: {key}"
                    )));
                };
                (work_id, key.clone(), rule_id, condition_version)
            }
            _ => return Ok(None),
        };
        let Some(item) = self.inner.work_items.get(&work_id)? else {
            return Err(RuntimeError::InvalidInput(format!(
                "unknown work item: {work_id}"
            )));
        };
        if let Some(ext_ref) = item
            .session_refs
            .iter()
            .find(|r| r.workspace.as_deref().is_some_and(|w| w != "local"))
        {
            let router = lock(&self.inner.work_router).clone().ok_or_else(|| {
                RuntimeError::InvalidInput(
                    "workspace routing is unavailable; run the main session through the unique local Client".into(),
                )
            })?;
            let workspace = ext_ref.workspace.clone().unwrap_or_default();
            if item.lifecycle != work_items::WorkLifecycle::Open {
                if let Some(existing) = router
                    .task(work_router::WorkTaskQuery {
                        workspace: workspace.clone(),
                        task_id: None,
                        dispatch_key: Some(dispatch_key.clone()),
                    })
                    .await
                    .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?
                    && existing.work_id.as_deref() == Some(item.work_id.as_str())
                {
                    self.inner.work_items.attach_task_ref(
                        &item.work_id,
                        work_items::WorkTaskRef {
                            task_id: existing.id.clone(),
                            session_id: Some(existing.session_id.clone()),
                            workspace: Some(workspace),
                        },
                    )?;
                    return Ok(Some(existing));
                }
                return Err(RuntimeError::InvalidInput(format!(
                    "cannot dispatch proactive trigger while work item {} is {:?}",
                    item.work_id, item.lifecycle
                )));
            }
            let reply = router
                .dispatch(work_router::WorkDispatchRequest {
                    work_id: item.work_id.clone(),
                    workspace: workspace.clone(),
                    session_id: Some(ext_ref.session_id.clone()),
                    label: Some(item.title.clone()),
                    text: work_items::task_requirements(
                        &item,
                        &format!("Proactive trigger ({rule_id} v{condition_version})."),
                    ),
                    dispatch_key: dispatch_key.clone(),
                    pause_version: item.pause_version,
                    stop_version: item.stop_version,
                    priority: TaskPriority::Normal,
                    declared_memory_bytes: 0,
                })
                .await
                .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?;
            self.inner
                .work_items
                .attach_task_ref(
                    &item.work_id,
                    work_items::WorkTaskRef {
                        task_id: reply.task_id.clone(),
                        session_id: Some(reply.session_id.clone()),
                        workspace: Some(reply.workspace.clone()),
                    },
                )
                .map_err(|error| {
                    RuntimeError::InvalidInput(format!(
                        "task {} was created in workspace {} (session {}, work_id {}, dispatch_key {}), but attaching its task_ref failed: {error}; retry proactive.trigger with the same rule_id and condition_version to complete association",
                        reply.task_id, reply.workspace, reply.session_id, item.work_id, reply.dispatch_key
                    ))
                })?;
            let queried = router
                .task(work_router::WorkTaskQuery {
                    workspace: reply.workspace.clone(),
                    task_id: Some(reply.task_id.clone()),
                    dispatch_key: None,
                })
                .await
                .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?
                .ok_or_else(|| {
                    RuntimeError::InvalidInput(format!(
                        "task {} in workspace {} could not be loaded after dispatch",
                        reply.task_id, reply.workspace
                    ))
                })?;
            return Ok(Some(queried));
        }
        let task = match self.task_by_dispatch_key(&dispatch_key)? {
            Some(existing) => Some(existing),
            None => self.enqueue_proactive_dispatch(
                &work_id,
                &dispatch_key,
                &rule_id,
                condition_version,
            )?,
        };
        let Some(task) = task else {
            return Err(RuntimeError::InvalidInput(format!(
                "proactive dispatch {dispatch_key} produced no task"
            )));
        };
        if task.state == TaskState::Queued {
            let started = self.start_queued(&task.id)?;
            return Ok(Some(started));
        }
        Ok(Some(task))
    }
    pub fn proactive_mode(&self) -> Result<work_items::ProactiveMode, RuntimeError> {
        self.inner
            .work_items
            .configured_proactive_mode(self.inner.config.proactive_mode)
    }
    pub fn proactive_status(&self) -> Result<work_items::ProactiveStatus, RuntimeError> {
        self.require_main_session()?;
        self.inner
            .work_items
            .proactive_status(self.inner.config.proactive_mode)
    }
    pub fn set_proactive_mode(
        &self,
        mode: work_items::ProactiveMode,
    ) -> Result<work_items::ProactiveStatus, RuntimeError> {
        self.require_main_session()?;
        self.inner.work_items.set_proactive_mode(mode)
    }
    /// Apply the configured proactive mode. This never touches approval rules.
    pub fn trigger_configured_proactive(
        &self,
        rule_id: &str,
        condition_version: u64,
        work_id: &str,
        usage_tokens: u64,
    ) -> Result<work_items::ProactiveTriggerOutcome, RuntimeError> {
        let mode = self.proactive_mode()?;
        self.trigger_proactive(mode, rule_id, condition_version, work_id, usage_tokens)
    }
    /// Save a notification intent. Only a target from user configuration is
    /// accepted.
    pub fn prepare_notification(
        &self,
        work_id: &str,
        work_version: u64,
        target: &str,
        content_ref: Option<&str>,
        artifact_refs: &[String],
    ) -> Result<work_items::Notification, RuntimeError> {
        self.require_main_session()?;
        self.inner.work_items.prepare_notification(
            work_id,
            work_version,
            target,
            content_ref,
            artifact_refs,
            &self.inner.config.notification_targets,
            None,
        )
    }
    pub fn record_notification_receipt(
        &self,
        notification_id: &str,
        status: work_items::NotificationStatus,
        receipt_ref: &str,
    ) -> Result<work_items::Notification, RuntimeError> {
        self.require_main_session()?;
        self.inner
            .work_items
            .record_notification_receipt(notification_id, status, receipt_ref)
    }
    pub fn notification_decision(
        &self,
        notification_id: &str,
    ) -> Result<work_items::NotificationDecision, RuntimeError> {
        self.require_main_session()?;
        self.inner.work_items.notification_decision(notification_id)
    }
    pub fn notification(
        &self,
        notification_id: &str,
    ) -> Result<Option<work_items::Notification>, RuntimeError> {
        self.require_main_session()?;
        self.inner.work_items.notification(notification_id)
    }
    /// Enqueue a notification for a user-configured target into the local outbox
    /// (`status: queued`). Only a real external delivery service or host may
    /// record a delivery receipt. This synchronous API waits for the outbox writer lock.
    #[allow(clippy::too_many_arguments)]
    pub fn send_notification(
        &self,
        notification_id: Option<&str>,
        work_id: Option<&str>,
        work_version: Option<u64>,
        target: Option<&str>,
        text: Option<&str>,
        content_ref: Option<&str>,
        artifact_refs: &[String],
    ) -> Result<work_items::Notification, RuntimeError> {
        let prepared = self.prepare_notification_send(
            notification_id,
            work_id,
            work_version,
            target,
            text,
            content_ref,
            artifact_refs,
        )?;
        let notification = match prepared {
            work_items::NotificationEnqueue::Existing(notification) => return Ok(notification),
            work_items::NotificationEnqueue::Ready { notification, .. } => notification,
        };
        let file = self.open_notification_outbox(&notification.notification_id)?;
        file.lock().map_err(|error| RuntimeError::Workspace(format!(
            "lock notification outbox for {}: {error}; no bytes were written, retry this notification ID",
            notification.notification_id,
        )))?;
        self.write_notification_enqueue(&notification.notification_id, text, file)
    }

    /// Async callers wait for the same file lock without blocking the executor.
    /// Cancellation while waiting leaves a fixed Pending intent, not an Unknown write.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn send_notification_async(
        &self,
        notification_id: Option<&str>,
        work_id: Option<&str>,
        work_version: Option<u64>,
        target: Option<&str>,
        text: Option<&str>,
        content_ref: Option<&str>,
        artifact_refs: &[String],
        cancel: CancellationToken,
    ) -> Result<work_items::Notification, RuntimeError> {
        if cancel.is_cancelled() {
            return Err(RuntimeError::Cancelled);
        }
        let prepared = self.prepare_notification_send(
            notification_id,
            work_id,
            work_version,
            target,
            text,
            content_ref,
            artifact_refs,
        )?;
        let notification = match prepared {
            work_items::NotificationEnqueue::Existing(notification) => return Ok(notification),
            work_items::NotificationEnqueue::Ready { notification, .. } => notification,
        };
        let file = self.open_notification_outbox(&notification.notification_id)?;
        loop {
            if cancel.is_cancelled() {
                return Err(RuntimeError::Cancelled);
            }
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {},
                        _ = tokio::time::sleep(Duration::from_millis(5)) => {},
                    }
                }
                Err(std::fs::TryLockError::Error(error)) => {
                    return Err(RuntimeError::Workspace(format!(
                        "lock notification outbox for {}: {error}; no bytes were written, retry this notification ID",
                        notification.notification_id,
                    )));
                }
            }
        }
        self.write_notification_enqueue(&notification.notification_id, text, file)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_notification_send(
        &self,
        notification_id: Option<&str>,
        work_id: Option<&str>,
        work_version: Option<u64>,
        target: Option<&str>,
        text: Option<&str>,
        content_ref: Option<&str>,
        artifact_refs: &[String],
    ) -> Result<work_items::NotificationEnqueue, RuntimeError> {
        self.require_main_session()?;
        let pending = if let Some(notification_id) = notification_id {
            let notification = self
                .inner
                .work_items
                .notification(notification_id)?
                .ok_or_else(|| RuntimeError::InvalidInput("notification not found".into()))?;
            if work_id.is_some_and(|id| id != notification.work_id)
                || work_version.is_some_and(|version| version != notification.work_version)
                || target.is_some_and(|target| target != notification.target)
                || content_ref
                    .is_some_and(|reference| notification.content_ref.as_deref() != Some(reference))
                || (!artifact_refs.is_empty() && artifact_refs != notification.artifact_refs)
            {
                return Err(RuntimeError::InvalidInput(
                    "notification fields conflict with the stored intent".into(),
                ));
            }
            notification
        } else {
            let target = target.ok_or_else(|| {
                RuntimeError::InvalidInput("notification target is required".into())
            })?;
            let (resolved_work_id, resolved_version) = match work_id {
                Some(id) => {
                    let item =
                        self.inner.work_items.get(id)?.ok_or_else(|| {
                            RuntimeError::InvalidInput("WorkItem not found".into())
                        })?;
                    (item.work_id, work_version.unwrap_or(item.work_version))
                }
                None => ("main-session".into(), work_version.unwrap_or(1)),
            };
            self.prepare_notification(
                &resolved_work_id,
                resolved_version,
                target,
                content_ref.or(text),
                artifact_refs,
            )?
        };
        self.inner
            .work_items
            .prepare_notification_enqueue(&pending.notification_id, text)
    }

    fn open_notification_outbox(&self, id: &str) -> Result<std::fs::File, RuntimeError> {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(self.inner.root.join(".cayw-notifications.jsonl"))
            .map_err(|error| RuntimeError::Workspace(format!("open notification outbox for {id}: {error}; no bytes were written, retry this notification ID")))?;
        Ok(file)
    }

    fn write_notification_enqueue(
        &self,
        id: &str,
        text: Option<&str>,
        mut file: std::fs::File,
    ) -> Result<work_items::Notification, RuntimeError> {
        // Claim only after acquiring the cross-process writer lock. Dropping an
        // async waiter cannot strand an Unknown claim or leave a detached writer.
        let (notification, envelope) =
            match self.inner.work_items.claim_notification_enqueue(id, text)? {
                work_items::NotificationEnqueue::Existing(notification) => return Ok(notification),
                work_items::NotificationEnqueue::Ready {
                    notification,
                    envelope,
                } => (notification, envelope),
            };
        let mut line = serde_json::to_vec(&envelope)?;
        line.push(b'\n');
        use std::io::Write;
        file.write_all(&line)
            .and_then(|_| file.sync_all())
            .and_then(|_| std::fs::File::open(&self.inner.root)?.sync_all())
            .map_err(|error| RuntimeError::RecoveryRequired {
                cause: Box::new(RuntimeError::Workspace(format!(
                    "notification {} outbox outcome is unknown; verify this ID before retrying: {error}",
                    notification.notification_id
                ))),
                cleanup: None,
                outcome_unknown: true,
            })?;
        self.inner
            .work_items
            .settle_notification_enqueue(&notification.notification_id, &envelope, true)
            .map_err(|error| RuntimeError::RecoveryRequired {
                cause: Box::new(RuntimeError::Workspace(format!(
                    "notification {} was written but its enqueue acknowledgement is unknown: {error}",
                    notification.notification_id,
                ))),
                cleanup: None,
                outcome_unknown: true,
            })
    }
    /// Push a pause version received from the Client to this workspace's live
    /// tasks. The WorkItem body stays in the main-session workspace.
    pub fn apply_work_pause(
        &self,
        work_id: &str,
        pause_version: u64,
    ) -> Result<usize, RuntimeError> {
        let updated = self.inner.queue.pause_work(work_id, pause_version)?;
        if updated > 0 {
            self.inner.changed.notify_waiters();
        }
        Ok(updated)
    }
    pub fn apply_work_stop(&self, work_id: &str, stop_version: u64) -> Result<usize, RuntimeError> {
        let updated = self.inner.queue.stop_work(work_id, stop_version)?;
        self.cancel_stopped_work_runs(work_id);
        Ok(updated)
    }
    fn cancel_stopped_work_runs(&self, work_id: &str) {
        let tokens: Vec<CancellationToken> = {
            let active = lock(&self.inner.active);
            active
                .values()
                .filter(|run| {
                    self.inner
                        .queue
                        .get(&run.task.id)
                        .is_ok_and(|record| record.work_id.as_deref() == Some(work_id))
                })
                .map(|run| run.cancel.clone())
                .collect()
        };
        for token in tokens {
            token.cancel();
        }
        self.inner.changed.notify_waiters();
    }
    /// Read-only Git recovery status for this workspace. `None` when the host
    /// did not opt in (SDK or fully explicit Headless).
    pub fn recovery_status(&self) -> Option<serde_json::Value> {
        self.inner
            .recovery
            .as_ref()
            .map(|recovery| recovery.status())
    }
    /// Read-only inspection of an unfinished restore. It never rewrites the
    /// intent, reports success, or replays a file write.
    pub fn recovery_reconciliation(&self) -> Option<serde_json::Value> {
        self.inner
            .recovery
            .as_ref()
            .map(|recovery| recovery.reconciliation())
    }
    /// Disable Git recovery for this workspace through the runtime API. Calls
    /// after this stop creating points and local backups, and existing-file
    /// rewrites or deletions ask again. Existing points and backups stay.
    pub fn disable_git_recovery(&self) -> Result<serde_json::Value, RuntimeError> {
        let recovery =
            self.inner.recovery.as_ref().ok_or_else(|| {
                RuntimeError::InvalidInput("Git recovery is not configured".into())
            })?;
        recovery.disable().map_err(|error| {
            if error.outcome_unknown {
                RuntimeError::RecoveryRequired {
                    cause: Box::new(RuntimeError::Workspace(error.message)),
                    cleanup: None,
                    outcome_unknown: true,
                }
            } else {
                RuntimeError::Workspace(error.message)
            }
        })?;
        let (retained, points_error) = match recovery.point_ids() {
            Ok(points) => (serde_json::json!(points.len()), serde_json::Value::Null),
            Err(error) => (serde_json::Value::Null, serde_json::json!(error)),
        };
        Ok(serde_json::json!({
            "enabled":false,
            "points_retained":retained,
            "points_error":points_error,
            "snapshots_stopped":true,
            "existing_file_changes":"ask",
            "deleted_existing_points":0,
        }))
    }
    /// Newest-first ids of points this workspace created. The program never
    /// deletes a point or collects its old objects.
    pub fn recovery_points(&self) -> Result<Vec<String>, RuntimeError> {
        let recovery =
            self.inner.recovery.as_ref().ok_or_else(|| {
                RuntimeError::InvalidInput("Git recovery is not configured".into())
            })?;
        recovery.point_ids().map_err(RuntimeError::Workspace)
    }
    /// Explicitly establish a point now; identical content is not committed
    /// again. Git unavailability is reported instead of blocking work.
    pub fn create_recovery_point(&self) -> Result<serde_json::Value, RuntimeError> {
        let recovery =
            self.inner.recovery.as_ref().ok_or_else(|| {
                RuntimeError::InvalidInput("Git recovery is not configured".into())
            })?;
        let outcome = recovery
            .ensure_point("explicit request")
            .map_err(|error| RuntimeError::Workspace(error.message))?;
        serde_json::to_value(recovery_outcome(&outcome)).map_err(RuntimeError::Json)
    }
    /// Restore exact workspace-relative files from one CAYW recovery point.
    /// Conflicting files are reported and are not overwritten until the caller
    /// repeats those exact paths in `confirm_overwrite`.
    pub fn restore_recovery_point(
        &self,
        request: recovery_points::RestoreRequest,
    ) -> Result<recovery_points::RestoreReport, RuntimeError> {
        let recovery =
            self.inner.recovery.as_ref().ok_or_else(|| {
                RuntimeError::InvalidInput("Git recovery is not configured".into())
            })?;
        recovery.restore(request).map_err(|error| {
            if error.outcome_unknown {
                RuntimeError::RecoveryRequired {
                    cause: Box::new(RuntimeError::Workspace(error.message)),
                    cleanup: None,
                    outcome_unknown: true,
                }
            } else {
                RuntimeError::Workspace(error.message)
            }
        })
    }
    /// Trusted host selection for future task attempts. Running attempts retain
    /// their exact provider/model snapshot, including accounting and output limits.
    pub fn select_model(&self, selection: ConfiguredProvider) -> Result<(), RuntimeError> {
        validate_model_context_window(&selection.model)?;
        if selection.model.provider.trim().is_empty()
            || selection.model.id.trim().is_empty()
            || selection.model.max_output_tokens == Some(0)
        {
            return Err(RuntimeError::InvalidInput("invalid model selection".into()));
        }
        *lock(&self.inner.selection) = selection;
        Ok(())
    }

    /// Optional services that were disabled during open, with a user-safe
    /// reason. An empty slice means every configured service is running.
    pub fn disabled_services(&self) -> &[DisabledService] {
        &self.inner.disabled_services
    }

    /// Whether this Runtime serves the device main-session workspace.
    pub fn is_main_session(&self) -> bool {
        self.inner.config.main_session
    }

    pub fn health(&self) -> Result<Health, RuntimeError> {
        let (running, queued) = self.inner.queue.counts()?;
        let selection = lock(&self.inner.selection);
        let mut disabled_services = self.inner.disabled_services.clone();
        if let Some(reason) = lock(&self.inner.submission_error).clone() {
            disabled_services.push(DisabledService {
                name: "follow_up_scheduler".into(),
                reason,
            });
        }
        Ok(Health {
            status: "ok",
            protocol_version: cayw_core::PROTOCOL_VERSION,
            running,
            queued,
            max_concurrent_runs: self.inner.config.max_concurrent_runs,
            provider: selection.model.provider.clone(),
            model: selection.model.id.clone(),
            approval_mode: self.inner.config.approval_mode,
            disabled_services,
        })
    }
    pub fn create(&self, label: Option<String>) -> Result<SessionView, RuntimeError> {
        let label = label.unwrap_or_else(|| "Chat".into());
        if label.trim().is_empty() || label.len() > 1024 {
            return Err(RuntimeError::InvalidInput(
                "session label must contain 1..1024 bytes".into(),
            ));
        }
        let snapshot = self.inner.store.create_session(label)?;
        self.get(&snapshot.id)
    }
    pub fn list(&self) -> Result<Vec<SessionView>, RuntimeError> {
        self.inner
            .store
            .list_sessions()?
            .into_iter()
            .map(|snapshot| self.get(&snapshot.id))
            .collect()
    }
    pub fn get(&self, id: &str) -> Result<SessionView, RuntimeError> {
        self.session_view(id)
    }
    pub fn events(
        &self,
        id: &str,
        after: u64,
        limit: usize,
    ) -> Result<Vec<EventRecord>, RuntimeError> {
        Ok(self.inner.store.events(id, after, limit)?)
    }
    /// Fold durable session events into a run-inspector view (F06).
    ///
    /// Pages the Core event log from `after` (same authority as [`Self::events`])
    /// until `limit` events are scanned or the session cursor is reached.
    /// When `limit` is `None`, scan through the captured session cursor using
    /// internal `MAX_EVENT_PAGE` paging without retaining raw event pages.
    ///
    /// The response always carries `events_total` / `has_more` / `next_after`;
    /// callers use these cursors to continue through longer histories.
    pub fn run_inspector(
        &self,
        id: &str,
    ) -> Result<cayw_run_inspector::RunInspectorView, RuntimeError> {
        self.run_inspector_page(id, 0, None)
    }

    /// Windowed run-inspector read. See [`Self::run_inspector`].
    ///
    /// `limit` caps how many Core events are folded into this response. Values
    /// above [`cayw_core::MAX_EVENT_PAGE`] are allowed; the store is still read
    /// in `MAX_EVENT_PAGE` chunks. Prefix events retain call identity and start
    /// timestamps; only new or updated steps are emitted for this window.
    pub fn run_inspector_page(
        &self,
        id: &str,
        after: u64,
        limit: Option<usize>,
    ) -> Result<cayw_run_inspector::RunInspectorView, RuntimeError> {
        let view = self.get(id)?;
        let events_total = view.cursor;
        if after > events_total {
            return Err(RuntimeError::Core(cayw_core::CoreError::FutureCursor {
                after,
                current: events_total,
            }));
        }
        if matches!(limit, Some(0)) {
            return Err(RuntimeError::InvalidInput(
                "run inspector limit must be at least 1 when set".into(),
            ));
        }
        let end = limit.map_or(events_total, |limit| {
            after.saturating_add(limit as u64).min(events_total)
        });
        let (mut cursor, mut inspector) = lock(&self.inner.inspector_prefix)
            .as_ref()
            .filter(|(session, cursor, _)| session == id && *cursor <= after)
            .map_or_else(
                || (0, cayw_run_inspector::RuntimeEventInspector::new(id, after)),
                |(_, cursor, prefix)| (*cursor, prefix.clone().continue_after(after)),
            );
        let mut events_read = 0;
        while after < end && cursor < end {
            let want = (end - cursor).min(cayw_core::MAX_EVENT_PAGE as u64) as usize;
            let page = self.inner.store.events(id, cursor, want)?;
            if page.is_empty() {
                return Err(cayw_core::CoreError::CorruptStore(
                    "run inspector event prefix is incomplete".into(),
                )
                .into());
            }
            cursor = page.last().expect("nonempty page").cursor;
            events_read += page.len() as u64;
            for record in &page {
                inspector.push(record);
            }
        }
        if after < end {
            *lock(&self.inner.inspector_prefix) = Some((id.to_owned(), cursor, inspector.clone()));
        }
        let events_scanned = end - after;
        let next_after = end;
        let has_more = next_after < events_total;
        Ok(inspector.finish(
            Some(view.label),
            None,
            cayw_run_inspector::RunInspectorPage {
                events_total,
                after,
                events_scanned,
                events_read,
                has_more,
                next_after,
            },
        ))
    }
    pub async fn wait_events(
        &self,
        id: &str,
        after: u64,
        limit: usize,
        wait: Duration,
        cancel: CancellationToken,
    ) -> Result<Vec<EventRecord>, RuntimeError> {
        if wait > Duration::from_secs(30) {
            return Err(RuntimeError::InvalidInput(
                "event wait may not exceed 30 seconds".into(),
            ));
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = self.inner.changed.notified();
            let page = self.events(id, after, limit)?;
            if !page.is_empty() || wait.is_zero() {
                return Ok(page);
            }
            tokio::select! { biased;
                _ = cancel.cancelled() => return Err(RuntimeError::Cancelled),
                _ = tokio::time::sleep_until(deadline) => return Ok(vec![]),
                _ = notified => {},
                _ = tokio::time::sleep(Duration::from_millis(50)) => {},
            }
        }
    }
    pub fn audit(
        &self,
        id: &str,
        after: u64,
        limit: usize,
    ) -> Result<Vec<AuditRecord>, RuntimeError> {
        self.get(id)?;
        self.inner.journal.events(id, after, limit)
    }
    pub fn grants(&self, id: &str) -> Result<Vec<GrantRecord>, RuntimeError> {
        self.get(id)?;
        self.inner.journal.grants(id)
    }
    pub fn tasks(&self, id: &str) -> Result<Vec<TaskRecord>, RuntimeError> {
        self.get(id)?;
        self.inner.queue.list(id)
    }
    pub fn task(&self, id: &str) -> Result<TaskRecord, RuntimeError> {
        self.inner.queue.get(id)
    }
    /// Lost-response lookup for a dispatched task. The caller asks by the stable
    /// `dispatch_key` instead of creating a second task.
    pub fn task_by_dispatch_key(&self, key: &str) -> Result<Option<TaskRecord>, RuntimeError> {
        Ok(self.inner.queue.find_by_dispatch_key(key)?)
    }
    pub async fn wait_idle(&self, id: &str) {
        loop {
            let wait = self.inner.changed.notified();
            if !lock(&self.inner.active).contains_key(id) {
                return;
            }
            tokio::select! { _ = wait => {}, _ = tokio::time::sleep(Duration::from_millis(20)) => {} }
        }
    }
    pub fn fork(
        &self,
        id: &str,
        label: &str,
        confirmed: bool,
    ) -> Result<SessionView, RuntimeError> {
        if label.trim().is_empty() || label.len() > 1024 {
            return Err(RuntimeError::InvalidInput(
                "session label must contain 1..1024 bytes".into(),
            ));
        }
        let _coordinate = self.inner.coordination.enter()?;
        self.ensure_artifact_executor_idle(id)?;
        if self.tasks(id)?.iter().any(|t| {
            matches!(
                t.state,
                TaskState::Queued
                    | TaskState::Running
                    | TaskState::WaitingApproval
                    | TaskState::Draining
            )
        }) {
            return Err(RuntimeError::Busy);
        }
        if self
            .inner
            .cells
            .is_frozen(id)
            .map_err(|error| RuntimeError::Workspace(error.to_string()))?
        {
            return Err(RuntimeError::RecoveryRequired {
                cause: Box::new(RuntimeError::Worker(
                    "cells storage is frozen pending recovery".into(),
                )),
                cleanup: None,
                outcome_unknown: true,
            });
        }
        let fork = self.inner.store.fork_session(id, label, confirmed)?;
        self.get(&fork.id)
    }
    pub fn approve(
        &self,
        id: &str,
        approval: &str,
        choice: ApprovalChoice,
        actor: &str,
    ) -> Result<ApprovalRequest, RuntimeError> {
        permissions::decide(&self.inner, id, approval, choice, actor)
    }
    pub fn revoke(&self, id: &str, grant: &str, actor: &str) -> Result<(), RuntimeError> {
        if actor.trim().is_empty() {
            return Err(RuntimeError::InvalidInput("actor is required".into()));
        }
        let _coordinate = self.inner.coordination.enter()?;
        self.inner.journal.revoke(id, grant, actor)?;
        self.inner.reads.invalidate(id);
        for task in self.inner.queue.list(id)? {
            if matches!(
                task.state,
                TaskState::Queued
                    | TaskState::Running
                    | TaskState::WaitingApproval
                    | TaskState::Draining
            ) {
                self.cancel_coordinated(&task.cancel_target())?;
            }
        }
        self.inner.approvals.notify_waiters();
        Ok(())
    }
    pub fn capabilities(&self) -> Result<Vec<ToolDefinition>, RuntimeError> {
        execution::capabilities(&self.inner)
    }
    /// The fixed monitor is a host-owned session for read-only diagnostic events.
    pub const OBSERVER_SESSION_ID: &str = "cayw-observer";

    pub(crate) fn check_ready(&self, id: &str) -> Result<SessionView, RuntimeError> {
        let snapshot = self.get(id)?;
        self.ensure_artifact_executor_idle(id)?;
        self.check_ready_snapshot(id, snapshot)
    }
    /// Same readiness contract while the caller already owns this Session's
    /// artifact executor. Artifact state is observed without re-acquiring the
    /// executor, so a live action does not reject itself.
    pub(crate) fn check_ready_locked(&self, id: &str) -> Result<SessionView, RuntimeError> {
        let snapshot = self.get(id)?;
        let _ = self.artifact_unknown(id, true)?;
        self.check_ready_snapshot(id, snapshot)
    }
    fn check_ready_snapshot(
        &self,
        id: &str,
        snapshot: SessionView,
    ) -> Result<SessionView, RuntimeError> {
        if self.inner.config.main_session && id == Self::OBSERVER_SESSION_ID {
            return Err(RuntimeError::InvalidInput(
                "Observer session is read-only".into(),
            ));
        }
        if self
            .inner
            .cells
            .is_frozen(id)
            .map_err(|error| RuntimeError::Workspace(error.to_string()))?
        {
            return Err(RuntimeError::RecoveryRequired {
                cause: Box::new(RuntimeError::Worker(
                    "cells storage is frozen pending recovery".into(),
                )),
                cleanup: None,
                outcome_unknown: true,
            });
        }
        if snapshot.attempt.is_some() {
            return Err(RuntimeError::Busy);
        }
        if let Some(max_history_bytes) = self.inner.config.max_history_bytes
            && serde_json::to_vec(&snapshot.messages)?.len() > max_history_bytes
        {
            return Err(RuntimeError::Budget("history byte"));
        }
        if snapshot.frozen {
            return Err(RuntimeError::Frozen(
                snapshot
                    .binding
                    .as_ref()
                    .and_then(|binding| binding.reason.clone())
                    .unwrap_or_else(|| "plugin unavailable".into()),
            ));
        }
        Ok(snapshot)
    }
}

/// Wake at each open WorkItem's own check time and relay that status.
/// A session that is busy keeps the check time. The next free session, or a
/// newly stored check time, wakes this loop. There is no separate poll interval.
async fn due_report_loop(
    weak: std::sync::Weak<Inner>,
    notifications: Arc<Notify>,
    cancel: CancellationToken,
) {
    loop {
        if cancel.is_cancelled() {
            break;
        }
        let notified = notifications.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let Some(inner) = weak.upgrade() else {
            break;
        };
        let now = cayw_ai::timestamp_ms();
        let runtime = Runtime {
            inner: inner.clone(),
        };
        let scan = runtime.deliver_due_work_reports(now);
        // A busy session keeps its own check time. It must not stop the loop from
        // sleeping until a different session's later check.
        let busy_sessions = match &scan {
            Ok(replies) => replies
                .iter()
                .filter(|reply| !reply.delivered)
                .filter_map(|reply| reply.session_id.clone())
                .collect::<std::collections::BTreeSet<_>>(),
            Err(error) => {
                *lock(&inner.due_report_error) = Some(error.to_string());
                std::collections::BTreeSet::new()
            }
        };
        if scan.is_ok() {
            *lock(&inner.due_report_error) = None;
        }
        // A failed scan can leave a check time already due. Sleeping until that
        // past time would spin, so wait for the next wake instead.
        let next = if scan.is_err() {
            None
        } else {
            match inner.work_items.earliest_open_check_except(&busy_sessions) {
                Ok(next) => next,
                Err(error) => {
                    *lock(&inner.due_report_error) = Some(error.to_string());
                    None
                }
            }
        };
        drop(runtime);
        drop(inner);
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = notified => {}
            _ = sleep_until_check(next), if next.is_some() => {}
        }
    }
}

/// Sleep until `at`, or until the process clock cannot represent the whole
/// delay. A delay the clock cannot hold is split; the report still happens at
/// `at`. `None` waits until the caller is notified.
async fn sleep_until_check(at: Option<u64>) {
    let Some(at) = at else {
        std::future::pending::<()>().await;
        return;
    };
    let now = cayw_ai::timestamp_ms();
    if at <= now {
        return;
    }
    let mut delay = Duration::from_millis(at - now);
    loop {
        if tokio::time::Instant::now().checked_add(delay).is_some() {
            tokio::time::sleep(delay).await;
            return;
        }
        let Some(shorter) = delay.checked_div(2) else {
            return;
        };
        if shorter.is_zero() {
            std::future::pending::<()>().await;
            return;
        }
        delay = shorter;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cayw_ai::{AssistantStream, Model, ModelRequest, Provider};

    fn notification_runtime(temp: &tempfile::TempDir) -> Runtime {
        let directory = temp.path().join("workspace");
        std::fs::create_dir(&directory).unwrap();
        Runtime::open(
            temp.path().join("session.db"),
            directory,
            Arc::new(Talk),
            Model::new("fixture", "test"),
            RuntimeConfig {
                main_session: true,
                notification_targets: vec!["desk".into()],
                ..Default::default()
            },
        )
        .unwrap()
    }

    #[test]
    fn concurrent_notification_send_writes_one_immutable_jsonl_envelope() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = notification_runtime(&temp);
        let pending = runtime
            .prepare_notification("main-session", 1, "desk", Some("initial"), &[])
            .unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let threads = (0..2)
            .map(|_| {
                let runtime = runtime.clone();
                let id = pending.notification_id.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    runtime.send_notification(Some(&id), None, None, None, Some("final"), None, &[])
                })
            })
            .collect::<Vec<_>>();
        let successes = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .filter(Result::is_ok)
            .count();
        assert!(successes >= 1);
        let outbox = runtime.workspace().join(".cayw-notifications.jsonl");
        let bytes = std::fs::read_to_string(&outbox).unwrap();
        assert_eq!(bytes.lines().count(), 1);
        let envelope: serde_json::Value = serde_json::from_str(bytes.trim()).unwrap();
        assert_eq!(envelope["text"], "final");
        assert_eq!(
            runtime
                .send_notification(
                    Some(&pending.notification_id),
                    None,
                    None,
                    None,
                    Some("final"),
                    None,
                    &[]
                )
                .unwrap()
                .status,
            work_items::NotificationStatus::Queued
        );
        assert!(
            runtime
                .send_notification(
                    Some(&pending.notification_id),
                    None,
                    None,
                    None,
                    Some("different"),
                    None,
                    &[]
                )
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(outbox).unwrap(), bytes);
        runtime.shutdown_background();
    }

    #[test]
    fn notification_sync_sender_waits_for_outbox_lock() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = notification_runtime(&temp);
        let pending = runtime
            .prepare_notification("main-session", 1, "desk", None, &[])
            .unwrap();
        let outbox = runtime.workspace().join(".cayw-notifications.jsonl");
        let file = std::fs::File::create(&outbox).unwrap();
        file.lock().unwrap();
        let (started, wait_started) = std::sync::mpsc::channel();
        let (done, wait_done) = std::sync::mpsc::channel();
        let worker_runtime = runtime.clone();
        let worker = std::thread::spawn(move || {
            started.send(()).unwrap();
            done.send(worker_runtime.send_notification(
                Some(&pending.notification_id),
                None,
                None,
                None,
                Some("final"),
                None,
                &[],
            ))
            .unwrap();
        });
        wait_started.recv().unwrap();
        let early = wait_done.recv_timeout(Duration::from_millis(50));
        drop(file);
        assert!(matches!(
            early,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        assert_eq!(
            wait_done
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap()
                .status,
            work_items::NotificationStatus::Queued
        );
        worker.join().unwrap();
        assert_eq!(std::fs::read_to_string(outbox).unwrap().lines().count(), 1);
        runtime.shutdown_background();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn notification_lock_contention_serializes_async_senders() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = notification_runtime(&temp);
        let first = runtime
            .prepare_notification("main-session", 1, "desk", None, &[])
            .unwrap();
        let second = runtime
            .prepare_notification("main-session", 1, "desk", None, &[])
            .unwrap();
        let outbox = runtime.workspace().join(".cayw-notifications.jsonl");
        let file = std::fs::File::create(&outbox).unwrap();
        file.lock().unwrap();
        // A fallback releases the real OS lock even if a regression blocks this executor.
        let (release, receiver) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let signalled = receiver.recv_timeout(Duration::from_secs(5)).is_ok();
            drop(file);
            signalled
        });
        let a = runtime.send_notification_async(
            Some(&first.notification_id),
            None,
            None,
            None,
            Some("first"),
            None,
            &[],
            CancellationToken::new(),
        );
        let b = runtime.send_notification_async(
            Some(&second.notification_id),
            None,
            None,
            None,
            Some("second"),
            None,
            &[],
            CancellationToken::new(),
        );
        tokio::pin!(a, b);
        assert!(futures::poll!(&mut a).is_pending());
        assert!(futures::poll!(&mut b).is_pending());
        assert!(std::fs::read(&outbox).unwrap().is_empty());
        release.send(()).unwrap();
        assert!(
            holder.join().unwrap(),
            "executor blocked while waiting for outbox lock"
        );
        let (a, b) = tokio::join!(a, b);
        assert_eq!(a.unwrap().status, work_items::NotificationStatus::Queued);
        assert_eq!(b.unwrap().status, work_items::NotificationStatus::Queued);
        let rows: Vec<serde_json::Value> = std::fs::read_to_string(outbox)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0]["notification_id"], rows[1]["notification_id"]);
        runtime.shutdown_background();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn notification_cancelled_waiter_can_retry_same_id() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = notification_runtime(&temp);
        let pending = runtime
            .prepare_notification("main-session", 1, "desk", None, &[])
            .unwrap();
        let outbox = runtime.workspace().join(".cayw-notifications.jsonl");
        let file = std::fs::File::create(&outbox).unwrap();
        file.lock().unwrap();
        let cancel = CancellationToken::new();
        let send = runtime.send_notification_async(
            Some(&pending.notification_id),
            None,
            None,
            None,
            Some("final"),
            None,
            &[],
            cancel.clone(),
        );
        tokio::pin!(send);
        assert!(futures::poll!(&mut send).is_pending());
        cancel.cancel();
        let error = send.await.unwrap_err();
        assert!(!error.outcome_unknown());
        assert!(matches!(error, RuntimeError::Cancelled));
        assert_eq!(
            runtime
                .notification(&pending.notification_id)
                .unwrap()
                .unwrap()
                .status,
            work_items::NotificationStatus::Pending
        );
        assert!(std::fs::read(&outbox).unwrap().is_empty());
        {
            let dropped = runtime.send_notification_async(
                Some(&pending.notification_id),
                None,
                None,
                None,
                Some("final"),
                None,
                &[],
                CancellationToken::new(),
            );
            tokio::pin!(dropped);
            assert!(futures::poll!(&mut dropped).is_pending());
        }
        assert_eq!(
            runtime
                .notification(&pending.notification_id)
                .unwrap()
                .unwrap()
                .status,
            work_items::NotificationStatus::Pending
        );
        drop(file);
        runtime
            .send_notification(
                Some(&pending.notification_id),
                None,
                None,
                None,
                Some("final"),
                None,
                &[],
            )
            .unwrap();
        assert_eq!(std::fs::read_to_string(outbox).unwrap().lines().count(), 1);
        runtime.shutdown_background();
    }

    #[test]
    fn notification_open_failure_preserves_identity_without_claim_rollback() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = notification_runtime(&temp);
        let outbox = runtime.workspace().join(".cayw-notifications.jsonl");
        std::fs::create_dir(&outbox).unwrap();
        let original = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&outbox)
            .unwrap_err()
            .to_string();
        let error = runtime
            .send_notification(None, None, None, Some("desk"), Some("final"), None, &[])
            .unwrap_err();
        let db = rusqlite::Connection::open(temp.path().join("session.db")).unwrap();
        let id: String = db
            .query_row(
                "SELECT notification_id FROM runtime_notifications WHERE status='pending'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!error.outcome_unknown());
        assert!(error.to_string().contains(&id));
        assert!(error.to_string().contains(&original));
        assert!(error.to_string().contains("no bytes were written"));
        runtime.shutdown_background();
    }

    #[test]
    fn notification_final_record_failure_keeps_unknown_without_reappend() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = notification_runtime(&temp);
        let pending = runtime
            .prepare_notification("main-session", 1, "desk", None, &[])
            .unwrap();
        let db = rusqlite::Connection::open(temp.path().join("session.db")).unwrap();
        db.execute_batch("CREATE TRIGGER reject_notification_queued BEFORE UPDATE ON runtime_notifications
            WHEN NEW.status='queued' BEGIN SELECT RAISE(ABORT,'fixture enqueue acknowledgement failed'); END;").unwrap();
        let error = runtime
            .send_notification(
                Some(&pending.notification_id),
                None,
                None,
                None,
                Some("final"),
                None,
                &[],
            )
            .unwrap_err();
        assert!(error.outcome_unknown());
        assert!(
            error
                .to_string()
                .contains("fixture enqueue acknowledgement failed")
        );
        let outbox = runtime.workspace().join(".cayw-notifications.jsonl");
        let before = std::fs::read(&outbox).unwrap();
        assert_eq!(
            runtime
                .notification(&pending.notification_id)
                .unwrap()
                .unwrap()
                .status,
            work_items::NotificationStatus::Unknown
        );
        db.execute_batch("DROP TRIGGER reject_notification_queued")
            .unwrap();
        assert!(
            runtime
                .send_notification(
                    Some(&pending.notification_id),
                    None,
                    None,
                    None,
                    Some("final"),
                    None,
                    &[]
                )
                .is_err()
        );
        assert_eq!(std::fs::read(outbox).unwrap(), before);
        runtime
            .record_notification_receipt(
                &pending.notification_id,
                work_items::NotificationStatus::Delivered,
                "fixture-real-receipt-path",
            )
            .unwrap();
        assert_eq!(
            runtime
                .send_notification(
                    Some(&pending.notification_id),
                    None,
                    None,
                    None,
                    None,
                    None,
                    &[]
                )
                .unwrap()
                .status,
            work_items::NotificationStatus::Delivered
        );
        let session = runtime.create(None).unwrap().id;
        assert!(runtime.enqueue(&session, "unrelated task").is_ok());
    }

    #[test]
    fn no_id_notification_failure_reports_the_persisted_identity() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = notification_runtime(&temp);
        let db = rusqlite::Connection::open(temp.path().join("session.db")).unwrap();
        db.execute_batch("CREATE TRIGGER reject_notification_queued BEFORE UPDATE ON runtime_notifications
            WHEN NEW.status='queued' BEGIN SELECT RAISE(ABORT,'fixture no-ID acknowledgement failed'); END;").unwrap();
        let error = runtime
            .send_notification(None, None, None, Some("desk"), Some("final"), None, &[])
            .unwrap_err();
        let id: String = db
            .query_row(
                "SELECT notification_id FROM runtime_notifications WHERE status='unknown'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(error.outcome_unknown());
        assert!(error.to_string().contains(&id));
        assert!(
            error
                .to_string()
                .contains("fixture no-ID acknowledgement failed")
        );
        let outbox = runtime.workspace().join(".cayw-notifications.jsonl");
        let before = std::fs::read(&outbox).unwrap();
        assert!(
            runtime
                .send_notification(Some(&id), None, None, None, Some("final"), None, &[])
                .is_err()
        );
        assert_eq!(std::fs::read(outbox).unwrap(), before);
    }

    #[test]
    fn notification_open_failure_keeps_retryable_intent_and_fixed_payload() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = notification_runtime(&temp);
        let pending = runtime
            .prepare_notification("main-session", 1, "desk", Some("initial"), &[])
            .unwrap();
        let outbox = runtime.workspace().join(".cayw-notifications.jsonl");
        std::fs::create_dir(&outbox).unwrap();
        assert!(
            runtime
                .send_notification(
                    Some(&pending.notification_id),
                    None,
                    None,
                    None,
                    Some("final"),
                    None,
                    &[]
                )
                .is_err()
        );
        assert_eq!(
            runtime
                .notification(&pending.notification_id)
                .unwrap()
                .unwrap()
                .status,
            work_items::NotificationStatus::Pending
        );
        std::fs::remove_dir(&outbox).unwrap();
        runtime
            .send_notification(
                Some(&pending.notification_id),
                None,
                None,
                None,
                Some("final"),
                None,
                &[],
            )
            .unwrap();
        assert_eq!(std::fs::read_to_string(outbox).unwrap().lines().count(), 1);
        runtime.shutdown_background();
    }

    #[test]
    fn work_acceptance_uses_host_root_after_directory_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("workspace");
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("result.txt"), "original").unwrap();
        let runtime = Runtime::open(
            temp.path().join("session.db"),
            &directory,
            Arc::new(Talk),
            Model::new("fixture", "test"),
            RuntimeConfig {
                main_session: true,
                ..Default::default()
            },
        )
        .unwrap();
        let session = runtime.create(None).unwrap().id;
        let item = runtime.create_work_item(serde_json::from_value(serde_json::json!({
            "work_id": "anchored-work", "owner_main_session_id": session,
            "title": "observe original root", "goal": "check the opened workspace",
            "acceptance_criteria": [{"criterion_id": "contents", "description": "original contents",
                "check": {"kind": "file_equals", "path": "result.txt", "text": "original"}}]
        })).unwrap()).unwrap();
        std::fs::rename(&directory, temp.path().join("moved")).unwrap();
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("result.txt"), "replacement").unwrap();
        let observed = runtime
            .evaluate_work_acceptance(&item.work_id, "contents")
            .unwrap();
        assert_eq!(observed.acceptance_records.len(), 1);
        assert_eq!(
            observed.acceptance_records[0].result,
            work_items::AcceptanceResult::Passed
        );
        runtime.shutdown_background();
    }

    #[tokio::test]
    async fn due_loop_does_not_keep_last_runtime_alive() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let runtime = Runtime::open(
            temp.path().join("session.db"),
            workspace,
            Arc::new(Talk),
            Model::new("fixture", "test"),
            RuntimeConfig {
                main_session: true,
                ..Default::default()
            },
        )
        .unwrap();
        let weak = Arc::downgrade(&runtime.inner);
        let clone = runtime.clone();
        drop(runtime);
        tokio::task::yield_now().await;
        assert!(weak.upgrade().is_some());
        drop(clone);
        // The executor is still running: its destruction cannot hide a strong loop owner.
        assert!(weak.upgrade().is_none());
        tokio::task::yield_now().await;
    }

    struct Talk;
    impl Provider for Talk {
        fn stream(&self, request: ModelRequest, _: CancellationToken) -> AssistantStream {
            let mut message = cayw_ai::AssistantMessage::new(&request.model);
            message.content.push(cayw_ai::Content::text("ok"));
            message.stop_reason = cayw_ai::StopReason::Stop;
            message.usage = cayw_ai::Usage {
                input: 1,
                output: 1,
                total_tokens: 2,
                ..Default::default()
            };
            message.usage_status = cayw_ai::UsageStatus::Reported;
            Box::pin(futures::stream::iter([cayw_ai::AssistantEvent::Done {
                message,
            }]))
        }
    }

    struct NoopProvider;
    impl Provider for NoopProvider {
        fn stream(&self, _: ModelRequest, _: CancellationToken) -> AssistantStream {
            Box::pin(futures::stream::empty())
        }
    }

    fn test_runtime(dir: &Path) -> Runtime {
        let workspace = dir.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        Runtime::open(
            dir.join("session.db"),
            workspace,
            Arc::new(NoopProvider),
            Model::new("fixture", "test"),
            RuntimeConfig::default(),
        )
        .unwrap()
    }

    #[test]
    fn released_budget_roots_are_pruned_on_next_access() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = test_runtime(temp.path());

        let root1 = "session-root-1";
        let root2 = "session-root-2";
        let lock1 = runtime.inner.budget_lock(root1);
        let lock2 = runtime.inner.budget_lock(root2);

        {
            let locks = lock(&runtime.inner.budget_locks);
            assert_eq!(locks.len(), 2);
            assert!(locks.contains_key(root1));
            assert!(locks.contains_key(root2));
        }

        drop(lock1);
        drop(lock2);

        // The next access removes keys whose last holder has gone.
        {
            let locks = lock(&runtime.inner.budget_locks);
            assert_eq!(locks.len(), 2);
        }

        // Subsequent access for root-3 triggers lazy cleanup of dead keys
        let root3 = "session-root-3";
        let lock3 = runtime.inner.budget_lock(root3);

        {
            let locks = lock(&runtime.inner.budget_locks);
            assert_eq!(locks.len(), 1);
            assert!(locks.contains_key(root3));
            assert!(!locks.contains_key(root1));
            assert!(!locks.contains_key(root2));
        }

        drop(lock3);
        let root4 = "session-root-4";
        let _lock4 = runtime.inner.budget_lock(root4);

        {
            let locks = lock(&runtime.inner.budget_locks);
            assert_eq!(locks.len(), 1);
            assert!(locks.contains_key(root4));
            assert!(!locks.contains_key(root3));
        }
    }

    #[tokio::test]
    async fn active_and_waiting_locks_preserve_one_mutex() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = test_runtime(temp.path());
        let root = "shared-session-root";
        let active = runtime.inner.budget_lock(root);
        let waiting = runtime.inner.budget_lock(root);
        assert!(Arc::ptr_eq(&active, &waiting));
        let permit = active.try_lock_owned().unwrap();
        let mut waiter = Box::pin(waiting.lock_owned());
        assert!(futures::poll!(waiter.as_mut()).is_pending());

        // Only the owned guard and queued future keep the mutex alive.
        let _unrelated = runtime.inner.budget_lock("unrelated-root");
        assert!(lock(&runtime.inner.budget_locks).contains_key(root));
        let same = runtime.inner.budget_lock(root);
        assert!(same.try_lock_owned().is_err());
        drop(permit);
        let waiter_permit = waiter.await;
        let same = runtime.inner.budget_lock(root);
        assert!(same.try_lock_owned().is_err());
        drop(waiter_permit);

        let _another = runtime.inner.budget_lock("another-root");
        assert!(!lock(&runtime.inner.budget_locks).contains_key(root));
    }

    #[tokio::test]
    async fn canceled_waiter_is_reclaimed_and_later_requests_serialize() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = test_runtime(temp.path());
        let root = "cancellation-session-root";
        let holder = runtime.inner.budget_lock(root);
        let weak = Arc::downgrade(&holder);
        let permit = holder.try_lock_owned().unwrap();
        let waiting = runtime.inner.budget_lock(root);
        let cancel = CancellationToken::new();
        let child = cancel.child_token();
        let mut waiter = Box::pin(async move {
            tokio::select! {
                biased;
                _ = child.cancelled() => Err(RuntimeError::Cancelled),
                permit = waiting.lock_owned() => Ok(permit),
            }
        });
        assert!(futures::poll!(waiter.as_mut()).is_pending());
        cancel.cancel();
        assert!(matches!(waiter.await, Err(RuntimeError::Cancelled)));
        drop(permit);
        assert!(weak.upgrade().is_none());

        let first = runtime.inner.budget_lock(root);
        let second = runtime.inner.budget_lock(root);
        assert!(Arc::ptr_eq(&first, &second));
        let permit = first.try_lock_owned().unwrap();
        assert!(second.clone().try_lock_owned().is_err());
        drop(permit);
        assert!(second.try_lock_owned().is_ok());
    }

    #[test]
    fn readiness_rejects_a_frozen_binding() {
        // Break caught: artifact InvokeTool must reuse the same readiness
        // contract as prompts, including a frozen plugin binding.
        let temp = tempfile::tempdir().unwrap();
        let runtime = test_runtime(temp.path());
        let id = runtime.create(None).unwrap().id;
        let mut view = runtime.get(&id).unwrap();
        view.frozen = true;
        let error = runtime.check_ready_snapshot(&id, view).unwrap_err();
        assert!(matches!(error, RuntimeError::Frozen(_)), "{error:?}");
    }

    #[test]
    fn readiness_rechecks_state_after_the_first_gate() {
        // Break caught: readiness observed before the artifact executor lock can
        // go stale. The second gate must observe a freeze that landed after the
        // first gate returned successfully.
        let temp = tempfile::tempdir().unwrap();
        let runtime = test_runtime(temp.path());
        let id = runtime.create(None).unwrap().id;
        runtime.check_ready(&id).unwrap();
        let db = rusqlite::Connection::open(temp.path().join("session.db")).unwrap();
        db.execute(
            "INSERT OR IGNORE INTO cells_frozen_v1(session) VALUES(?1)",
            [&id],
        )
        .unwrap();
        let error = runtime.check_ready_locked(&id).unwrap_err();
        assert!(
            matches!(
                error,
                RuntimeError::RecoveryRequired {
                    outcome_unknown: true,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    /// The race behind the intermittent full-chain status-notice failure: a
    /// child report arrives after the owner's final turn decided to stop but
    /// before the run released its Agent control. The notice must still reach
    /// the owner's history exactly once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn status_notice_during_the_ending_run_is_said_exactly_once() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let runtime = Runtime::open(
            temp.path().join("session.db"),
            workspace,
            Arc::new(Talk),
            Model::new("fixture", "test"),
            RuntimeConfig {
                main_session: true,
                ..Default::default()
            },
        )
        .unwrap();
        let owner = runtime.create(Some("Owner".into())).unwrap().id;
        runtime
            .create_work_item(
                serde_json::from_value(serde_json::json!({
                    "work_id": "work-race",
                    "owner_main_session_id": owner,
                    "title": "Race",
                    "goal": "Report a child task while the owner run ends",
                    "acceptance_criteria": []
                }))
                .unwrap(),
            )
            .unwrap();
        let report = work_router::WorkStatusReport {
            work_id: "work-race".into(),
            task_id: "task-race".into(),
            session_id: "child".into(),
            state: "completed".into(),
            error: None,
        };
        let notice_text = work_router::status_notice_text(&report);
        let replies = Arc::new(Mutex::new(Vec::new()));
        let seen = replies.clone();
        let hook_owner = owner.clone();
        *lock(&runtime.inner.agent_end_hook) = Some(Box::new(move |runtime, session| {
            assert_eq!(session, hook_owner);
            lock(&seen).push(runtime.relay_task_status(report).unwrap());
        }));
        runtime
            .prompt(&owner, "hello from the owner", CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            lock(&replies).len(),
            1,
            "the AgentEnd barrier must run once"
        );

        // The notice either joined this run or must arrive in a later task;
        // wait (bounded) for it to settle, never for a fixed time.
        let count = |runtime: &Runtime| {
            runtime
                .get(&owner)
                .unwrap()
                .messages
                .iter()
                .filter(|message| message.text().contains(&notice_text))
                .count()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            runtime.wait_idle(&owner).await;
            let live = runtime.tasks(&owner).unwrap().iter().any(|task| {
                !matches!(
                    task.state,
                    TaskState::Completed | TaskState::Failed | TaskState::Cancelled
                )
            });
            if count(&runtime) > 0 && !live {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "status notice was lost: reply={:?}, pending={}, tasks={:?}",
                lock(&replies),
                lock(&runtime.inner.pending_status_reports).len(),
                runtime.tasks(&owner).unwrap()
            );
            tokio::task::yield_now().await;
        }
        assert_eq!(count(&runtime), 1, "the notice must appear exactly once");
        assert!(lock(&runtime.inner.pending_status_reports).is_empty());
    }

    #[tokio::test]
    async fn pending_status_is_not_taken_by_another_main_session() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let runtime = Runtime::open(
            temp.path().join("session.db"),
            workspace,
            Arc::new(Talk),
            Model::new("fixture", "test"),
            RuntimeConfig {
                main_session: true,
                ..Default::default()
            },
        )
        .unwrap();
        let owner = runtime.create(Some("Owner".into())).unwrap().id;
        let other = runtime.create(Some("Other".into())).unwrap().id;
        lock(&runtime.inner.pending_status_reports).push(work_router::PendingStatusReport {
            owner_session_id: owner.clone(),
            report: work_router::WorkStatusReport {
                work_id: "work-owner".into(),
                task_id: "task-owner".into(),
                session_id: "child".into(),
                state: "completed".into(),
                error: None,
            },
        });
        runtime
            .prompt(
                &other,
                "hello from the other session",
                CancellationToken::new(),
            )
            .await
            .unwrap();
        {
            let pending = lock(&runtime.inner.pending_status_reports);
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].owner_session_id, owner);
        }
        let other_view = runtime.get(&other).unwrap();
        assert!(
            !other_view
                .messages
                .iter()
                .any(|message| message.text().contains("work-owner"))
        );
        runtime
            .prompt(&owner, "hello from the owner", CancellationToken::new())
            .await
            .unwrap();
        assert!(lock(&runtime.inner.pending_status_reports).is_empty());
        let owner_view = runtime.get(&owner).unwrap();
        assert!(
            owner_view
                .messages
                .iter()
                .any(|message| message.text().contains("work-owner"))
        );
        runtime.shutdown_background();
    }
}
