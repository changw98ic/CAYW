//! Bounded graph planning, full-entry replay, and local recompute.
//!
//! `script_for_plan` produces the complete Luau program used by a real Runtime
//! execution (always from the plan entry). `evaluate` has two local paths that
//! never call Host for real work:
//! - **replay** (`changed_node` is `None`, e.g. undo): run from the entry with
//!   the revision's input/state/context; every step is recomputed.
//! - **recompute** (node save): skip upstream node bodies, seed the VM at the
//!   edited node from the captured shared-table `seed` (context + identity),
//!   attach upstream steps as `reused`, and run only the edited node and its
//!   downstream. `executed_nodes` lists bodies that actually ran.
//!
//! Host calls are answered only from the original captured records, matched to
//! the node the runner has just started, by exact name, arguments and call order.

use crate::types::{
    Evaluation, Gap, GraphPlan, NodeResult, NodeTrace, RecordedCall, Status, Step, TRACE_SCHEMA,
    TraceEnvelope, now_ms,
};
use async_trait::async_trait;
use cayw_ai::{CancellationToken, ToolDefinition};
use cayw_codemode::{
    CapabilityError, CapabilityHost, CodeMode, CodeModeError, ErrorKind, Limits, VmOperation,
    VmServices,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cayw_codemode::graph::{self, SeedSpec};

fn invalid(message: impl Into<String>) -> crate::Error {
    crate::Error::Invalid(message.into())
}

pub fn validate_plan(plan: &GraphPlan) -> Result<(), crate::Error> {
    graph::validate_plan(plan).map_err(|error| invalid(error.to_string()))
}

pub fn script_for_plan(plan: &GraphPlan) -> Result<String, crate::Error> {
    graph::script_for_plan(plan).map_err(|error| invalid(error.to_string()))
}

pub(crate) fn script_for_plan_validated(plan: &GraphPlan) -> Result<String, crate::Error> {
    graph::script_for_plan_validated(plan).map_err(|error| invalid(error.to_string()))
}

struct ReplayHost {
    by_node: Mutex<BTreeMap<String, VecDeque<RecordedCall>>>,
    names: Vec<String>,
    current: Mutex<Option<String>>,
    last_evidence: Mutex<Option<u64>>,
    /// Set when replay lacks a captured answer. This is a replay gap, not an
    /// unknown business effect: no simulated call was dispatched.
    blocked: Mutex<Option<String>>,
}

impl ReplayHost {
    fn new(calls: &[RecordedCall]) -> Self {
        let mut by_node: BTreeMap<String, VecDeque<RecordedCall>> = BTreeMap::new();
        for call in calls {
            if let Some(node_id) = &call.node_id {
                by_node
                    .entry(node_id.clone())
                    .or_default()
                    .push_back(call.clone());
            }
        }
        let names: Vec<String> = calls
            .iter()
            .map(|call| call.name.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        Self {
            by_node: Mutex::new(by_node),
            names,
            current: Mutex::new(None),
            last_evidence: Mutex::new(None),
            blocked: Mutex::new(None),
        }
    }

    fn enter(&self, node_id: &str) {
        *self.current.lock().expect("replay host poisoned") = Some(node_id.to_owned());
        *self.last_evidence.lock().expect("replay host poisoned") = None;
    }

    fn leftover(&self, node_id: &str) -> usize {
        self.by_node
            .lock()
            .expect("replay host poisoned")
            .get(node_id)
            .map_or(0, VecDeque::len)
    }

    fn evidence(&self) -> Option<u64> {
        *self.last_evidence.lock().expect("replay host poisoned")
    }

    fn blocked(&self) -> Option<String> {
        self.blocked.lock().expect("replay host poisoned").clone()
    }

    fn block(&self, message: String) -> CapabilityError {
        self.blocked
            .lock()
            .expect("replay host poisoned")
            .get_or_insert_with(|| message.clone());
        CapabilityError::new(message)
    }
}

#[async_trait]
impl CapabilityHost for ReplayHost {
    fn capabilities(&self) -> Vec<ToolDefinition> {
        self.names
            .iter()
            .map(|name| ToolDefinition {
                name: name.clone(),
                description: "Captured response from the original execution".into(),
                parameters: json!({}),
            })
            .collect()
    }

    async fn call(
        &self,
        name: &str,
        arguments: Value,
        _cancel: CancellationToken,
    ) -> Result<Value, CapabilityError> {
        let Some(node_id) = self.current.lock().expect("replay host poisoned").clone() else {
            return Err(self.block(format!(
                "replay has no started node for the next call to {name}"
            )));
        };
        let Some(call) = self
            .by_node
            .lock()
            .expect("replay host poisoned")
            .get_mut(&node_id)
            .and_then(VecDeque::pop_front)
        else {
            return Err(self.block(format!(
                "replay has no captured response for the next call to {name}"
            )));
        };
        *self.last_evidence.lock().expect("replay host poisoned") = Some(call.evidence_cursor);
        if call.name != name || call.arguments != arguments {
            return Err(self.block(format!(
                "replayed call to {name} does not match the captured name or arguments"
            )));
        }
        match call.outcome {
            Some(cayw_core::CapabilityOutcome::Completed { result }) => Ok(result),
            Some(cayw_core::CapabilityOutcome::Failed { error }) => {
                Err(CapabilityError::new(error))
            }
            Some(cayw_core::CapabilityOutcome::NotExecuted { reason }) => {
                Err(CapabilityError::new(reason))
            }
            Some(cayw_core::CapabilityOutcome::OutcomeUnknown { error }) => {
                Err(CapabilityError::unknown(error))
            }
            None => Err(CapabilityError::unknown(format!(
                "captured call {name} has no settled outcome"
            ))),
        }
    }
}

#[derive(Clone)]
struct ObservedTrace {
    trace: NodeTrace,
    observed_at: Instant,
    observed_ms: u64,
    evidence: Option<u64>,
}

/// Receives the same NodeTrace events the runner emits. `invoke` is not part of
/// the node protocol; a graph script never calls a trusted VM service.
struct TraceObserver {
    host: Arc<ReplayHost>,
    events: Mutex<Vec<ObservedTrace>>,
}

#[async_trait]
impl VmServices for TraceObserver {
    fn emit(&self, value: Value) -> Result<(), CapabilityError> {
        if value.get("schema").and_then(Value::as_str) != Some(TRACE_SCHEMA) {
            return Ok(());
        }
        let envelope: TraceEnvelope = serde_json::from_value(value).map_err(|error| {
            CapabilityError::new(format!("replay trace is not an envelope: {error}"))
        })?;
        if let NodeTrace::Started { node_id, .. } = &envelope.trace {
            self.host.enter(node_id);
        }
        self.events
            .lock()
            .expect("replay trace poisoned")
            .push(ObservedTrace {
                trace: envelope.trace,
                observed_at: Instant::now(),
                observed_ms: now_ms(),
                evidence: self.host.evidence(),
            });
        Ok(())
    }

    async fn invoke(
        &self,
        _operation: VmOperation,
        _arguments: Value,
        _cancel: CancellationToken,
    ) -> Result<Value, CapabilityError> {
        Err(CapabilityError::new(
            "replay does not expose trusted VM services",
        ))
    }
}

struct RunFailure {
    status: Status,
    message: String,
    evidence: Option<u64>,
}

fn code_mode_failure(error: CodeModeError, evidence: Option<u64>) -> RunFailure {
    let status = match error.kind {
        // Cancellation left nothing running in the replay VM.
        ErrorKind::Cancelled => Status::Blocked,
        // A capability outside the captured set is a replay gap, not an
        // unknown business effect: replay never dispatches it.
        ErrorKind::UnknownCapability => Status::Blocked,
        // Only an outcome the original execution itself left unknown stays
        // unknown in replay.
        ErrorKind::OutcomeUnknown => Status::OutcomeUnknown,
        _ => Status::Failed,
    };
    RunFailure {
        status,
        message: format!("{:?}: {}", error.kind, error.message),
        evidence,
    }
}

/// The edited node must already appear on the captured path. A current base that
/// never reached it is a gap; an older branch is not borrowed automatically.
fn edit_point_gap(plan: &GraphPlan, base: Option<&Evaluation>, changed_node: &str) -> Option<Gap> {
    if !plan.nodes.iter().any(|node| node.id == changed_node) {
        return Some(Gap {
            node_id: Some(changed_node.into()),
            message: "the edited node does not exist in this plan".into(),
        });
    }
    let Some(base) = base else {
        if changed_node == plan.entry {
            return None;
        }
        return Some(Gap {
            node_id: Some(changed_node.into()),
            message: "no captured input or state exists for the edited node".into(),
        });
    };
    if base.steps.iter().any(|step| step.node_id == changed_node) {
        return None;
    }
    if changed_node == plan.entry {
        return None;
    }
    Some(Gap {
        node_id: Some(changed_node.into()),
        message: "the captured evaluation never reached the edited node".into(),
    })
}

/// Copy completed steps before `changed_node` and mark them reused. Incomplete
/// upstream steps are a gap: local recompute must not invent their outputs.
fn reused_prefix(base: &Evaluation, changed_node: &str) -> Result<Vec<Step>, Gap> {
    let Some(index) = base
        .steps
        .iter()
        .position(|step| step.node_id == changed_node)
    else {
        return Ok(Vec::new());
    };
    for step in &base.steps[..index] {
        if step.status != Status::Completed || step.output.is_none() || step.state_after.is_none() {
            return Err(Gap {
                node_id: Some(step.node_id.clone()),
                message: format!(
                    "cannot reuse upstream node {:?}: it did not complete with output and state",
                    step.node_id
                ),
            });
        }
    }
    Ok(base.steps[..index]
        .iter()
        .map(|step| {
            let mut reused = step.clone();
            reused.reused = true;
            reused
        })
        .collect())
}

/// Upstream reused steps plus the VM seed for the edited node.
///
/// Non-entry local recompute **requires** the captured shared `seed` (context +
/// identity). Older captures without a seed are rejected with an explicit gap —
/// never silently started from JSON / `context_before` / plan.context, which can
/// drop shared Luau table identity and compute wrong results. Entry-node edits
/// still use the revision's plan input/state/context (no upstream identity).
fn local_start(
    plan: &GraphPlan,
    base: Option<&Evaluation>,
    changed_node: &str,
) -> Result<(Vec<Step>, SeedSpecOwned), Gap> {
    if changed_node == plan.entry {
        return Ok((
            Vec::new(),
            SeedSpecOwned::Values {
                incoming: plan.input.clone(),
                state: plan.initial_state.clone(),
                context: plan.context.clone(),
            },
        ));
    }
    let Some(base) = base else {
        return Err(Gap {
            node_id: Some(changed_node.into()),
            message: "no captured input or state exists for the edited node".into(),
        });
    };
    let Some(step) = base.steps.iter().find(|step| step.node_id == changed_node) else {
        return Err(Gap {
            node_id: Some(changed_node.into()),
            message: "the captured evaluation never reached the edited node".into(),
        });
    };
    let prefix = reused_prefix(base, changed_node)?;
    let Some(seed) = step.seed.as_ref() else {
        return Err(Gap {
            node_id: Some(changed_node.into()),
            message: "cannot safely locally recompute without a captured shared seed; this historical capture predates seed recording — re-run the graph (full replay) or capture a new observed run before node-save recompute"
                .into(),
        });
    };
    Ok((prefix, SeedSpecOwned::Shared(seed.clone())))
}

enum SeedSpecOwned {
    Values {
        incoming: Value,
        state: Value,
        context: Value,
    },
    Shared(Value),
}

impl SeedSpecOwned {
    fn as_spec(&self) -> SeedSpec<'_> {
        match self {
            Self::Values {
                incoming,
                state,
                context,
            } => SeedSpec::Values {
                incoming,
                state,
                context,
            },
            Self::Shared(seed) => SeedSpec::Shared(seed),
        }
    }
}

fn blocked_evaluation(
    plan: &GraphPlan,
    version: u64,
    started: Instant,
    gaps: Vec<Gap>,
    mode: &str,
) -> Evaluation {
    Evaluation {
        id: format!("{mode}:{}:{}", plan.id, version),
        version,
        mode: mode.into(),
        status: Status::Blocked,
        steps: Vec::new(),
        output: None,
        gaps,
        elapsed_ms: elapsed_ms(started),
        saved_at_ms: now_ms(),
        executed_nodes: Vec::new(),
    }
}

fn step_from_trace(
    started_trace: &NodeTrace,
    completed: Option<&NodeResult>,
    status: Status,
    error: Option<String>,
    started_at_ms: u64,
    elapsed: f64,
    evidence: Option<u64>,
) -> Result<Step, String> {
    let NodeTrace::Started {
        node_id,
        input,
        state_before,
        context_before,
        seed,
    } = started_trace
    else {
        return Err("replay completed a node that has no started trace".into());
    };
    Ok(Step {
        node_id: node_id.clone(),
        status,
        input: input.clone(),
        state_before: state_before.clone(),
        context_before: context_before.clone(),
        seed: seed.clone(),
        output: completed.map(|result| result.output.clone()),
        state_after: completed.map(|result| result.state.clone()),
        branch: completed.and_then(|result| result.branch.clone()),
        error,
        started_at_ms,
        elapsed_ms: elapsed,
        evidence_cursor: evidence,
        reused: false,
    })
}

/// Local evaluation of `plan`.
///
/// - `changed_node == None` → **replay**: run from the entry with the revision's
///   input/state/context; every step is recomputed (`reused = false`).
/// - `changed_node == Some(id)` → **recompute**: attach completed upstream steps
///   from `base` as `reused = true`, seed the VM at the edited node from its
///   captured shared `seed`, and execute only that node and its downstream.
///   Missing seed on a non-entry edit is blocked (no silent JSON fallback).
///   Upstream bodies are not re-run; see `executed_nodes`. Host answers come
///   only from captures. Never runs cargo/tsc/full builds.
///
/// Missing captures, unknown outcomes and an uncaptured branch produce `blocked`
/// with explicit gaps. An error output is not reported as a completed round.
pub async fn evaluate(
    plan: &GraphPlan,
    base: Option<&Evaluation>,
    changed_node: Option<&str>,
    calls: &[RecordedCall],
    version: u64,
    cancel: CancellationToken,
) -> Result<Evaluation, crate::Error> {
    validate_plan(plan)?;
    evaluate_validated(plan, base, changed_node, calls, version, cancel).await
}

/// Evaluation for callers that already validated `plan` at their own entry.
///
/// Structural validation stays at the public boundary so one call chain does
/// not traverse the same immutable graph twice. Node-source validation,
/// capture matching and unknown-outcome handling keep their own checks below.
pub(crate) async fn evaluate_validated(
    plan: &GraphPlan,
    base: Option<&Evaluation>,
    changed_node: Option<&str>,
    calls: &[RecordedCall],
    version: u64,
    cancel: CancellationToken,
) -> Result<Evaluation, crate::Error> {
    let started = Instant::now();
    let mode = if changed_node.is_some() {
        "recompute"
    } else {
        "replay"
    };
    if let Some(changed) = changed_node
        && let Some(gap) = edit_point_gap(plan, base, changed)
    {
        return Ok(blocked_evaluation(plan, version, started, vec![gap], mode));
    }

    let (mut steps, script) = if let Some(changed) = changed_node {
        match local_start(plan, base, changed) {
            Ok((prefix, seed)) => {
                let script =
                    graph::script_for_local_recompute_validated(plan, changed, seed.as_spec())
                        .map_err(|error| invalid(error.to_string()))?;
                (prefix, script)
            }
            Err(gap) => {
                return Ok(blocked_evaluation(plan, version, started, vec![gap], mode));
            }
        }
    } else {
        (Vec::new(), script_for_plan_validated(plan)?)
    };
    // Local recompute starts at the edit: every VM-started node is fresh.
    let record_steps = true;
    let mut executed_nodes = Vec::new();

    if cancel.is_cancelled() {
        return Ok(blocked_evaluation(
            plan,
            version,
            started,
            vec![Gap {
                node_id: Some(changed_node.unwrap_or(plan.entry.as_str()).to_owned()),
                message: format!("{mode} cancelled before this node started"),
            }],
            mode,
        ));
    }

    let host = Arc::new(ReplayHost::new(calls));
    let observer = Arc::new(TraceObserver {
        host: host.clone(),
        events: Mutex::new(Vec::new()),
    });
    let code_mode = CodeMode::new(host.clone(), Limits::default())
        .map_err(|error| invalid(format!("{mode} could not start its bounded VM: {error}")))?;
    let execution = code_mode
        .execute_with_services(&script, cancel, observer.clone())
        .await;
    let traces = observer
        .events
        .lock()
        .expect("replay trace poisoned")
        .clone();

    let mut gaps = Vec::new();
    let mut pending: Option<(NodeTrace, Instant, u64)> = None;
    let mut status = Status::Completed;
    let mut output = None;
    let mut stopped = false;

    for ObservedTrace {
        trace,
        observed_at,
        observed_ms,
        evidence,
    } in &traces
    {
        match trace {
            NodeTrace::Manifest { .. } => {}
            NodeTrace::Started { .. } => {
                if pending.is_some() {
                    gaps.push(Gap {
                        node_id: None,
                        message: format!(
                            "{mode} started a node before the previous node completed"
                        ),
                    });
                    status = Status::Failed;
                    stopped = true;
                    break;
                }
                pending = Some((trace.clone(), *observed_at, *observed_ms));
            }
            NodeTrace::Completed {
                node_id, result, ..
            } => {
                let Some((started_trace, node_started, started_at_ms)) = pending.take() else {
                    gaps.push(Gap {
                        node_id: Some(node_id.clone()),
                        message: format!("{mode} completed a node that has not started"),
                    });
                    status = Status::Failed;
                    stopped = true;
                    break;
                };
                let started_id = match &started_trace {
                    NodeTrace::Started { node_id, .. } => node_id.clone(),
                    _ => String::new(),
                };
                if started_id != *node_id {
                    gaps.push(Gap {
                        node_id: Some(node_id.clone()),
                        message: format!(
                            "{mode} completed {node_id:?} while {started_id:?} was still running"
                        ),
                    });
                    status = Status::Failed;
                    stopped = true;
                    break;
                }
                let elapsed = observed_at.duration_since(node_started).as_secs_f64() * 1000.0;
                let leftover = host.leftover(node_id);
                if leftover > 0 {
                    gaps.push(Gap {
                        node_id: Some(node_id.clone()),
                        message: format!(
                            "{mode} made fewer Host calls than captured; {leftover} captured response(s) were not used"
                        ),
                    });
                }
                executed_nodes.push(node_id.clone());
                if record_steps {
                    steps.push(
                        step_from_trace(
                            &started_trace,
                            Some(result),
                            Status::Completed,
                            None,
                            started_at_ms,
                            elapsed,
                            *evidence,
                        )
                        .map_err(invalid)?,
                    );
                    output = Some(result.output.clone());
                }
            }
        }
    }

    if !stopped {
        match execution {
            Ok(_) => {
                if let Some((started_trace, _, _)) = pending {
                    let node_id = match &started_trace {
                        NodeTrace::Started { node_id, .. } => Some(node_id.clone()),
                        _ => None,
                    };
                    gaps.push(Gap {
                        node_id,
                        message: format!(
                            "{mode} finished without a completed trace for the started node"
                        ),
                    });
                    status = Status::Failed;
                }
            }
            Err(error) => {
                let evidence = host.evidence();
                let failure = if let Some(reason) = host.blocked() {
                    // A missing or mismatched capture is a local gap. No call was
                    // dispatched, so it must not be reported as an unknown effect.
                    RunFailure {
                        status: Status::Blocked,
                        message: reason,
                        evidence,
                    }
                } else {
                    code_mode_failure(error, evidence)
                };
                if let Some((started_trace, node_started, started_at_ms)) = pending.take() {
                    let elapsed = elapsed_ms(node_started);
                    let node_id = match &started_trace {
                        NodeTrace::Started { node_id, .. } => node_id.clone(),
                        _ => plan.entry.clone(),
                    };
                    let message = format!("node {node_id:?}: {}", failure.message);
                    executed_nodes.push(node_id.clone());
                    steps.push(
                        step_from_trace(
                            &started_trace,
                            None,
                            failure.status.clone(),
                            Some(message.clone()),
                            started_at_ms,
                            elapsed,
                            failure.evidence,
                        )
                        .map_err(invalid)?,
                    );
                    gaps.push(Gap {
                        node_id: Some(node_id),
                        message,
                    });
                } else {
                    gaps.push(Gap {
                        node_id: changed_node.map(str::to_owned),
                        message: failure.message.clone(),
                    });
                }
                status = match failure.status {
                    Status::OutcomeUnknown | Status::Blocked => Status::Blocked,
                    _ => Status::Failed,
                };
            }
        }
    }

    // A failed/blocked recompute still keeps reused upstream steps so the UI can
    // show what was preserved versus what stopped at the edit point.
    let final_output = (status == Status::Completed).then_some(output).flatten();
    Ok(Evaluation {
        id: format!("{mode}:{}:{}", plan.id, version),
        version,
        mode: mode.into(),
        status,
        steps,
        output: final_output,
        gaps,
        elapsed_ms: elapsed_ms(started),
        saved_at_ms: now_ms(),
        executed_nodes,
    })
}

fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}
