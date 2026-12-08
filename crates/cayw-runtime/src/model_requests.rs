//! Durable model accounting. No tokenizer or price is assumed. A token limit is
//! optional and unlimited by default; every request is recorded either way.
//! With a configured limit, admission needs `used < limit`, where `used` is
//! settled usage plus charged unknown usage plus the reservations of requests
//! without a terminal. Each request reserves a bounded estimate: the serialized
//! input length as a conservative input bound plus a capped output amount.
//! Known usage settles to the reported amount. Unknown usage (cancellation after
//! dispatch, drop, missing or invalid usage, recording failure, crash-abandoned
//! request) is charged its reservation once and released immediately, so it
//! never blocks later requests forever and its record keeps `settled = None`.
//! Only one request may be in flight in a session tree. A trusted host can
//! replace a charge with proven usage through reconciliation; that is the only
//! way to lower it. There is no budget continuation.
use crate::{Inner, Runtime, RuntimeError, execution::RunContext};
use cayw_ai::{
    AssistantEvent, AssistantMessage, AssistantStream, CancellationToken, ModelRequest, Provider,
    ProviderCapacity, StopReason, Usage, UsageStatus,
};
use cayw_core::{AttemptLease, CoreEvent, EventRecord, SessionStore};
use futures::{StreamExt, stream::BoxStream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

const KIND: &str = "model_request";
const RECONCILIATION_KIND: &str = "model_request_reconciliation";
const MAX_LABEL_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRequestTerminal {
    Completed,
    Failed,
    Cancelled,
    /// Cancellation was durably observed before the dispatch marker was
    /// committed. No Provider call can have happened, so this request's own
    /// token hold is released with a known zero consumption. It is never valid
    /// for a request that recorded `Started`.
    CancelledBeforeDispatch,
    Dropped,
    MissingTerminal,
    RecordingFailed,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCostStatus {
    /// No trusted price or monetary settlement is available. None is not zero.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRequestIdentity {
    pub request_id: String,
    pub lease: AttemptLease,
    pub task_id: String,
    pub budget_session_id: String,
    /// One-based model request within this task attempt, not a user-turn count.
    pub turn: u64,
    pub provider: String,
    pub model: String,
}

/// Exact original accounting facts. Reconciliation never rewrites these cursors.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRequestOrigin {
    pub identity: ModelRequestIdentity,
    pub reservation_tokens: u64,
    pub reservation_cursor: Option<u64>,
    pub started_cursor: Option<u64>,
    pub terminal: Option<ModelRequestTerminal>,
    pub terminal_cursor: Option<u64>,
    pub last_cursor: u64,
}

impl From<&ModelRequestRecord> for ModelRequestOrigin {
    fn from(record: &ModelRequestRecord) -> Self {
        Self {
            identity: record.identity.clone(),
            reservation_tokens: record.reservation_tokens,
            reservation_cursor: record.reservation_cursor,
            started_cursor: record.started_cursor,
            terminal: record.terminal,
            terminal_cursor: record.terminal_cursor,
            last_cursor: record.last_cursor,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelRequestReconciledOutcome {
    /// The trusted host proved this exact request never reached the service.
    /// This does not assert a monetary price or authorize another model call.
    NotDispatched { reason: String },
    /// A trusted complete response capture proves this request's final usage.
    /// The report is separate evidence, not a replacement for the original
    /// failed, cancelled or interrupted execution or permission to replay it.
    ReportedUsage { report: ModelUsageObservation },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRequestReconciliation {
    pub expected: ModelRequestOrigin,
    pub actor: String,
    pub evidence: String,
    pub outcome: ModelRequestReconciledOutcome,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRequestReconciliationRecord {
    pub cursor: u64,
    pub reconciliation: ModelRequestReconciliation,
}

/// Trusted host code must authorize the actor and verify evidence for the exact
/// original request. For ReportedUsage it must bind the complete response capture,
/// request/response identities, original Agent event prefix and protocol counters
/// to the supplied final report, including for cancellation or Drop. Local zero
/// defaults, an incomplete capture or actor/evidence text alone prove nothing.
/// No default verifier is installed. Implementations run synchronously under the
/// lifecycle fence and must not call Runtime lifecycle methods or wait for an
/// active execution.
pub trait ModelRequestReconciliationVerifier: Send + Sync {
    fn verify(&self, request: &ModelRequestReconciliation) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelUsageObservation {
    pub event: String,
    pub usage_status: UsageStatus,
    pub usage: Usage,
    /// Protocol counter fields only. Malformed strings/containers are redacted;
    /// numeric values, including rejected negative/fractional values, survive.
    pub usage_fields: BTreeMap<String, Value>,
    pub response_id: Option<String>,
    pub response_model: Option<String>,
    pub stop_reason: StopReason,
    pub metadata_redacted: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRequestObservation {
    pub cursor: u64,
    pub sequence: u64,
    pub observation: ModelUsageObservation,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRequestRecord {
    pub identity: ModelRequestIdentity,
    pub token_limit: Option<u64>,
    /// Admission-time bounded estimate charged if usage stays unknown.
    pub reservation_tokens: u64,
    /// Conservative input bound from the serialized request that was sent.
    pub input_token_bound: Option<u64>,
    /// The output cap sent to the provider, if one was applied.
    pub output_max_tokens: Option<u64>,
    pub reservation_cursor: Option<u64>,
    pub started_cursor: Option<u64>,
    pub last_cursor: u64,
    pub terminal: Option<ModelRequestTerminal>,
    pub terminal_cursor: Option<u64>,
    /// Exact reported usage. `None` means usage is unknown, not zero.
    pub settled_tokens: Option<u64>,
    /// Tokens counted against the limit: reported usage when known, otherwise the
    /// reservation charged once for unknown usage.
    pub charged_tokens: Option<u64>,
    pub outstanding_reservation_tokens: u64,
    pub observations: Vec<ModelRequestObservation>,
    /// A separate host decision; original terminal and observation cursors stay intact.
    pub reconciliation: Option<ModelRequestReconciliationRecord>,
    pub rejection: Option<String>,
    pub cost_status: ModelCostStatus,
    pub cost_amount: Option<String>,
    pub cost_currency: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRequestLedger {
    /// Includes every related root/child/fork record, across tasks and attempts.
    pub budget_session_id: String,
    /// Current trusted host limit. `None` means unlimited.
    pub token_limit: Option<u64>,
    pub settled_tokens: u64,
    /// Reservations held by requests without a terminal in this process.
    pub reserved_tokens: u64,
    /// Reservations already charged once for requests whose usage is unknown.
    pub charged_unknown_tokens: u64,
    pub remaining_tokens: Option<u64>,
    /// Some non-rejected request lacks exact usage. Informational only.
    pub usage_unknown: bool,
    pub overflowed: bool,
    pub requests: Vec<ModelRequestRecord>,
    pub cost_status: ModelCostStatus,
    pub cost_amount: Option<String>,
    pub cost_currency: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case", deny_unknown_fields)]
enum Entry {
    Reserved {
        identity: ModelRequestIdentity,
        tokens: u64,
        token_limit: Option<u64>,
        input_token_bound: u64,
        output_max_tokens: Option<u64>,
    },
    Started {
        request_id: String,
        reservation_cursor: u64,
        previous_cursor: u64,
    },
    Observed {
        request_id: String,
        reservation_cursor: u64,
        previous_cursor: u64,
        observation: ModelUsageObservation,
    },
    Finished {
        request_id: String,
        reservation_cursor: u64,
        previous_cursor: u64,
        terminal: ModelRequestTerminal,
        settled_tokens: Option<u64>,
        charged_tokens: Option<u64>,
        last_received: Option<ModelUsageObservation>,
    },
    Rejected {
        identity: ModelRequestIdentity,
        token_limit: Option<u64>,
        reason: String,
    },
}

fn corrupt() -> RuntimeError {
    RuntimeError::Worker("model request ledger is inconsistent; keep its accounting and inspect the original Core events".into())
}

fn lineage(id: &str, links: &BTreeMap<String, String>) -> Result<String, RuntimeError> {
    let mut seen = BTreeSet::new();
    let mut current = id;
    while let Some(parent) = links.get(current) {
        if !seen.insert(current) {
            return Err(corrupt());
        }
        current = parent;
    }
    Ok(current.into())
}

fn initial(
    identity: ModelRequestIdentity,
    token_limit: Option<u64>,
    tokens: u64,
    cursor: u64,
    rejected: bool,
) -> ModelRequestRecord {
    ModelRequestRecord {
        identity,
        token_limit,
        reservation_tokens: tokens,
        input_token_bound: None,
        output_max_tokens: None,
        reservation_cursor: (!rejected).then_some(cursor),
        started_cursor: None,
        last_cursor: cursor,
        terminal: rejected.then_some(ModelRequestTerminal::Rejected),
        terminal_cursor: rejected.then_some(cursor),
        settled_tokens: None,
        charged_tokens: None,
        outstanding_reservation_tokens: tokens,
        observations: vec![],
        reconciliation: None,
        rejection: None,
        cost_status: ModelCostStatus::Unknown,
        cost_amount: None,
        cost_currency: None,
    }
}

fn apply(
    records: &mut BTreeMap<String, ModelRequestRecord>,
    event: &EventRecord,
    entry: Entry,
) -> Result<(), RuntimeError> {
    match entry {
        Entry::Reserved {
            identity,
            tokens,
            token_limit,
            input_token_bound,
            output_max_tokens,
        } => {
            if input_token_bound == 0
                || output_max_tokens.is_some_and(|limit| limit == 0)
                || token_limit.is_some_and(|limit| tokens == 0 || tokens > limit)
            {
                return Err(corrupt());
            }
            validate_identity(&identity, event)?;
            let id = identity.request_id.clone();
            let mut record = initial(identity, token_limit, tokens, event.cursor, false);
            record.input_token_bound = Some(input_token_bound);
            record.output_max_tokens = output_max_tokens;
            if records.insert(id, record).is_some() {
                return Err(corrupt());
            }
        }
        Entry::Rejected {
            identity,
            token_limit,
            reason,
        } => {
            validate_identity(&identity, event)?;
            let id = identity.request_id.clone();
            let mut record = initial(identity, token_limit, 0, event.cursor, true);
            record.rejection = Some(reason);
            if records.insert(id, record).is_some() {
                return Err(corrupt());
            }
        }
        other => {
            let (id, reservation_cursor, previous_cursor) = match &other {
                Entry::Started {
                    request_id,
                    reservation_cursor,
                    previous_cursor,
                }
                | Entry::Observed {
                    request_id,
                    reservation_cursor,
                    previous_cursor,
                    ..
                }
                | Entry::Finished {
                    request_id,
                    reservation_cursor,
                    previous_cursor,
                    ..
                } => (request_id, *reservation_cursor, *previous_cursor),
                _ => unreachable!(),
            };
            let record = records.get_mut(id).ok_or_else(corrupt)?;
            validate_identity(&record.identity, event)?;
            if record.terminal.is_some()
                || record.reconciliation.is_some()
                || record.reservation_cursor != Some(reservation_cursor)
                || record.last_cursor != previous_cursor
            {
                return Err(corrupt());
            }
            match other {
                Entry::Started { .. } => {
                    if record.started_cursor.replace(event.cursor).is_some() {
                        return Err(corrupt());
                    }
                }
                Entry::Observed { observation, .. } => {
                    if record.started_cursor.is_none() {
                        return Err(corrupt());
                    }
                    record.observations.push(ModelRequestObservation {
                        cursor: event.cursor,
                        sequence: record.observations.len() as u64 + 1,
                        observation,
                    });
                }
                Entry::Finished {
                    terminal,
                    settled_tokens,
                    charged_tokens,
                    last_received,
                    ..
                } => {
                    if terminal == ModelRequestTerminal::CancelledBeforeDispatch {
                        // The reserve committed but dispatch admission never did,
                        // so no Provider call can have happened. Release exactly
                        // this hold with known zero consumption. A Started
                        // marker, usage evidence or any other amount is
                        // inconsistent and must not be interpreted as a release.
                        if record.started_cursor.is_some()
                            || settled_tokens != Some(0)
                            || charged_tokens != Some(0)
                            || last_received.is_some()
                        {
                            return Err(corrupt());
                        }
                        record.outstanding_reservation_tokens = 0;
                        record.settled_tokens = Some(0);
                        record.charged_tokens = Some(0);
                    } else {
                        if let Some(observation) = last_received
                            && record
                                .observations
                                .last()
                                .is_none_or(|last| last.observation != observation)
                        {
                            record.observations.push(ModelRequestObservation {
                                cursor: event.cursor,
                                sequence: record.observations.len() as u64 + 1,
                                observation,
                            });
                        }
                        if terminal == ModelRequestTerminal::Rejected {
                            return Err(corrupt());
                        }
                        match settled_tokens {
                            Some(tokens) => {
                                if record.started_cursor.is_none() {
                                    return Err(corrupt());
                                }
                                let last = record.observations.last().ok_or_else(corrupt)?;
                                // Reported usage may exceed the bounded reservation;
                                // the actual amount settles the request.
                                if terminal_tokens(terminal, &last.observation) != Some(tokens)
                                    || charged_tokens != Some(tokens)
                                {
                                    return Err(corrupt());
                                }
                                record.outstanding_reservation_tokens = 0;
                                record.settled_tokens = Some(tokens);
                                record.charged_tokens = Some(tokens);
                            }
                            None => {
                                // Usage unknown: release the hold, charging the same
                                // bounded reservation once when a limit was applied.
                                if charged_tokens
                                    .is_some_and(|charged| charged != record.reservation_tokens)
                                {
                                    return Err(corrupt());
                                }
                                record.outstanding_reservation_tokens = 0;
                                record.settled_tokens = None;
                                record.charged_tokens = charged_tokens;
                            }
                        }
                    }
                    record.terminal = Some(terminal);
                    record.terminal_cursor = Some(event.cursor);
                }
                _ => unreachable!(),
            }
            record.last_cursor = event.cursor;
        }
    }
    Ok(())
}

fn validate_identity(
    identity: &ModelRequestIdentity,
    event: &EventRecord,
) -> Result<(), RuntimeError> {
    if event.session_id != identity.lease.session_id
        || event.attempt.as_ref() != Some(&identity.lease)
        || identity.turn == 0
        || identity.request_id.is_empty()
        || identity.task_id.is_empty()
        || identity.budget_session_id.is_empty()
    {
        return Err(corrupt());
    }
    Ok(())
}

struct Projection {
    ledger: ModelRequestLedger,
}

fn lineage_links(store: &SessionStore) -> Result<BTreeMap<String, String>, RuntimeError> {
    let sessions = store.list_sessions()?;
    let mut links = BTreeMap::new();
    for snapshot in &sessions {
        for (event_type, host_kind) in [
            ("session_forked", None),
            ("host", Some("agent_child_linked")),
        ] {
            visit_selected(store, snapshot, event_type, host_kind, |event| {
                let parent = match &event.event {
                    CoreEvent::SessionForked {
                        source_session_id, ..
                    } => Some(source_session_id.as_str()),
                    CoreEvent::Host { kind, data } if kind == "agent_child_linked" => Some(
                        data.get("decision").unwrap_or(data)["parent_session"]
                            .as_str()
                            .ok_or_else(corrupt)?,
                    ),
                    _ => None,
                };
                if let Some(parent) = parent
                    && links.insert(snapshot.id.clone(), parent.into()).is_some()
                {
                    return Err(corrupt());
                }
                Ok(())
            })?;
        }
    }
    Ok(links)
}

pub(crate) fn lineage_root(store: &SessionStore, session: &str) -> Result<String, RuntimeError> {
    store.snapshot(session)?;
    let links = lineage_links(store)?;
    lineage(session, &links)
}

/// Discover child/fork links before selecting records. Unrelated roots do not
/// share request/event capacity, and their request payloads are not projected.
/// `live` holds the requests currently in flight in this process; any other
/// request without a terminal is a crash-abandoned reservation that the
/// projection charges once instead of keeping it held forever.
fn project(
    store: &SessionStore,
    session: &str,
    configured_limit: Option<u64>,
    live: &BTreeMap<String, ModelRequestIdentity>,
) -> Result<Projection, RuntimeError> {
    store.snapshot(session)?;
    let sessions = store.list_sessions()?;
    let links = lineage_links(store)?;
    let root = lineage(session, &links)?;
    let mut records = BTreeMap::new();
    for snapshot in &sessions {
        if lineage(&snapshot.id, &links)? != root {
            continue;
        }
        visit_selected(store, snapshot, "host", Some(KIND), |event| {
            if let CoreEvent::Host { kind, data } = &event.event
                && kind == KIND
            {
                apply(
                    &mut records,
                    event,
                    serde_json::from_value(data.clone()).map_err(|_| corrupt())?,
                )?;
            }
            Ok(())
        })?;
    }
    // Host decisions use an idle control event, not the original attempt lease.
    // Project all original facts first so decisions can only bind their final,
    // unchanged request cursor. Decisions never become ordinary Finished rows.
    for snapshot in &sessions {
        if lineage(&snapshot.id, &links)? != root {
            continue;
        }
        visit_selected(
            store,
            snapshot,
            "host",
            Some(RECONCILIATION_KIND),
            |event| apply_reconciliation(store, &mut records, event),
        )?;
    }
    let mut requests = Vec::new();
    // The effective cap is the current trusted host configuration for this
    // session tree. Historical records keep their own `token_limit` as audit
    // facts, but admission uses this current value.
    let token_limit = configured_limit;
    let mut settled_tokens = 0_u64;
    let mut reserved_tokens = 0_u64;
    let mut charged_unknown_tokens = 0_u64;
    let mut usage_unknown = false;
    let mut overflowed = false;
    for record in records.into_values() {
        let canonical = lineage(&record.identity.lease.session_id, &links)?;
        if canonical != record.identity.budget_session_id {
            return Err(corrupt());
        }
        if canonical != root {
            continue;
        }
        let is_live = live.contains_key(&record.identity.request_id);
        let rejected = record.terminal == Some(ModelRequestTerminal::Rejected);
        match record.settled_tokens {
            Some(settled) => {
                overflowed |= settled_tokens.checked_add(settled).is_none();
                settled_tokens = settled_tokens.saturating_add(settled);
            }
            None if rejected => {}
            None if record.terminal.is_some() => {
                // Usage unknown at finish. The charge was persisted so it does
                // not depend on the limit configured when the ledger is read.
                usage_unknown = true;
                let charged = record.charged_tokens.unwrap_or(0);
                overflowed |= charged_unknown_tokens.checked_add(charged).is_none();
                charged_unknown_tokens = charged_unknown_tokens.saturating_add(charged);
            }
            None if is_live => {
                overflowed |= reserved_tokens
                    .checked_add(record.outstanding_reservation_tokens)
                    .is_none();
                reserved_tokens =
                    reserved_tokens.saturating_add(record.outstanding_reservation_tokens);
            }
            None => {
                // Crash-abandoned: no terminal and no live owner. Charge the
                // original bounded reservation once, derived without a write.
                usage_unknown = true;
                let charged = record.reservation_tokens;
                overflowed |= charged_unknown_tokens.checked_add(charged).is_none();
                charged_unknown_tokens = charged_unknown_tokens.saturating_add(charged);
            }
        }
        requests.push(record);
    }
    requests.sort_by(|a, b| {
        (&a.identity.lease.session_id, a.last_cursor)
            .cmp(&(&b.identity.lease.session_id, b.last_cursor))
    });
    let occupied = settled_tokens
        .checked_add(charged_unknown_tokens)
        .and_then(|used| used.checked_add(reserved_tokens));
    overflowed |= occupied.is_none();
    let occupied = occupied.unwrap_or(u64::MAX);
    Ok(Projection {
        ledger: ModelRequestLedger {
            budget_session_id: root,
            token_limit,
            settled_tokens,
            reserved_tokens,
            charged_unknown_tokens,
            remaining_tokens: token_limit.map(|limit| limit.saturating_sub(occupied)),
            usage_unknown,
            overflowed,
            requests,
            cost_status: ModelCostStatus::Unknown,
            cost_amount: None,
            cost_currency: None,
        },
    })
}

fn visit_selected(
    store: &SessionStore,
    snapshot: &cayw_core::SessionSnapshot,
    event_type: &str,
    host_kind: Option<&str>,
    mut accept: impl FnMut(&EventRecord) -> Result<(), RuntimeError>,
) -> Result<(), RuntimeError> {
    let mut cursor = 0;
    while cursor < snapshot.cursor {
        let page = store.events_by_kind(&snapshot.id, cursor, 1000, event_type, host_kind)?;
        if page.is_empty() {
            break;
        }
        for event in page {
            if event.cursor > snapshot.cursor {
                return Ok(());
            }
            cursor = event.cursor;
            accept(&event)?;
        }
    }
    Ok(())
}

pub(crate) fn visit(
    store: &SessionStore,
    snapshot: &cayw_core::SessionSnapshot,
    mut accept: impl FnMut(&EventRecord) -> Result<(), RuntimeError>,
) -> Result<(), RuntimeError> {
    let mut cursor = 0;
    while cursor < snapshot.cursor {
        let page = store.events(&snapshot.id, cursor, 1000)?;
        if page.is_empty() {
            return Err(corrupt());
        }
        for event in page
            .into_iter()
            .take_while(|event| event.cursor <= snapshot.cursor)
        {
            cursor = event.cursor;
            accept(&event)?;
        }
    }
    Ok(())
}

fn read(
    store: &SessionStore,
    session: &str,
    configured_limit: Option<u64>,
    live: &BTreeMap<String, ModelRequestIdentity>,
) -> Result<ModelRequestLedger, RuntimeError> {
    Ok(project(store, session, configured_limit, live)?.ledger)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReconciliationDecision {
    actor: String,
    decision: ModelRequestReconciliation,
}

fn validate_reconciliation(input: &ModelRequestReconciliation) -> Result<(), RuntimeError> {
    if [(&input.actor, 256), (&input.evidence, 64 * 1024)]
        .into_iter()
        .any(|(text, limit)| text.trim().is_empty() || text.len() > limit)
    {
        return Err(RuntimeError::InvalidInput(
            "model request reconciliation requires bounded actor and evidence".into(),
        ));
    }
    match &input.outcome {
        ModelRequestReconciledOutcome::NotDispatched { reason }
            if reason.trim().is_empty() || reason.len() > 4096 =>
        {
            Err(RuntimeError::InvalidInput(
                "model request non-dispatch requires a bounded reason".into(),
            ))
        }
        ModelRequestReconciledOutcome::ReportedUsage { report } => validate_report(report),
        _ => Ok(()),
    }
}

fn invalid_report() -> RuntimeError {
    RuntimeError::InvalidInput(
        "model request reported usage must be complete, consistent and match its original response and limits".into(),
    )
}

fn valid_response_label(value: &Option<String>) -> bool {
    value.as_ref().is_some_and(|text| {
        !text.trim().is_empty()
            && text.len() <= MAX_LABEL_BYTES
            && !text.chars().any(char::is_control)
    })
}

/// The report retains the same nested counter shape as provider observations.
/// Only bounded nonnegative counters are accepted; price and opaque data belong
/// in the trusted evidence, not in this accounting decision.
fn valid_report_fields(fields: &BTreeMap<String, Value>) -> bool {
    fields.len() <= FIELDS.len()
        && fields.iter().all(|(key, value)| {
            let details: &[&str] = match key.as_str() {
                "prompt_tokens_details" => &[
                    "cached_tokens",
                    "cache_write_tokens",
                    "audio_tokens",
                    "cache_creation_input_tokens",
                ],
                "input_tokens_details" => &["cached_tokens", "cache_write_tokens", "audio_tokens"],
                "completion_tokens_details" | "output_tokens_details" => &[
                    "reasoning_tokens",
                    "accepted_prediction_tokens",
                    "rejected_prediction_tokens",
                    "audio_tokens",
                ],
                _ => return FIELDS.contains(&key.as_str()) && value.as_u64().is_some(),
            };
            value.as_object().is_some_and(|object| {
                object.len() <= details.len()
                    && object.iter().all(|(key, value)| {
                        details.contains(&key.as_str())
                            && value.as_u64().is_some()
                            // The Chat adapter retains this counter but does not
                            // use it as an alias for cache_write_tokens.
                            && (key != "cache_creation_input_tokens"
                                || value.as_u64() == Some(0))
                    })
            })
        })
}

fn report_counter(fields: &BTreeMap<String, Value>, key: &str) -> Option<u64> {
    fields.get(key)?.as_u64()
}

fn report_detail(fields: &BTreeMap<String, Value>, object: &str, key: &str) -> u64 {
    fields
        .get(object)
        .and_then(|value| value.get(key))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// Normalize the supported protocol counters with checked arithmetic. The
/// trusted verifier must additionally prove that these are the exact final
/// counters from the complete capture, rather than a local default or estimate.
fn reported_counters(fields: &BTreeMap<String, Value>) -> Option<Usage> {
    let mut usage = Usage::default();
    let chat = fields.contains_key("prompt_tokens") || fields.contains_key("completion_tokens");
    let tokens = fields.contains_key("input_tokens") || fields.contains_key("output_tokens");
    let gemini =
        fields.contains_key("promptTokenCount") || fields.contains_key("candidatesTokenCount");
    if usize::from(chat) + usize::from(tokens) + usize::from(gemini) != 1 {
        return None;
    }
    let allowed: &[&str] = if chat {
        &[
            "prompt_tokens",
            "completion_tokens",
            "total_tokens",
            "prompt_tokens_details",
            "completion_tokens_details",
        ]
    } else if gemini {
        &[
            "promptTokenCount",
            "candidatesTokenCount",
            "cachedContentTokenCount",
            "thoughtsTokenCount",
            "toolUsePromptTokenCount",
            "totalTokenCount",
        ]
    } else {
        &[
            "input_tokens",
            "output_tokens",
            "total_tokens",
            "input_tokens_details",
            "output_tokens_details",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ]
    };
    if fields.keys().any(|key| !allowed.contains(&key.as_str())) {
        return None;
    }
    if chat {
        let prompt = report_counter(fields, "prompt_tokens")?;
        usage.output = report_counter(fields, "completion_tokens")?;
        usage.cache_read = report_detail(fields, "prompt_tokens_details", "cached_tokens");
        usage.cache_write = report_detail(fields, "prompt_tokens_details", "cache_write_tokens");
        usage.reasoning = report_detail(fields, "completion_tokens_details", "reasoning_tokens");
        usage.input = prompt
            .checked_sub(usage.cache_read)?
            .checked_sub(usage.cache_write)?;
    } else if gemini {
        let prompt = report_counter(fields, "promptTokenCount")?;
        usage.cache_read = report_counter(fields, "cachedContentTokenCount").unwrap_or(0);
        usage.reasoning = report_counter(fields, "thoughtsTokenCount").unwrap_or(0);
        usage.input = prompt
            .checked_sub(usage.cache_read)?
            .checked_add(report_counter(fields, "toolUsePromptTokenCount").unwrap_or(0))?;
        usage.output =
            report_counter(fields, "candidatesTokenCount")?.checked_add(usage.reasoning)?;
    } else {
        usage.input = report_counter(fields, "input_tokens")?;
        usage.output = report_counter(fields, "output_tokens")?;
        if fields.contains_key("cache_read_input_tokens")
            || fields.contains_key("cache_creation_input_tokens")
        {
            if fields.contains_key("input_tokens_details")
                || fields.contains_key("output_tokens_details")
            {
                return None;
            }
            usage.cache_read = report_counter(fields, "cache_read_input_tokens").unwrap_or(0);
            usage.cache_write = report_counter(fields, "cache_creation_input_tokens").unwrap_or(0);
        } else {
            usage.cache_read = report_detail(fields, "input_tokens_details", "cached_tokens");
            usage.cache_write = report_detail(fields, "input_tokens_details", "cache_write_tokens");
            usage.reasoning = report_detail(fields, "output_tokens_details", "reasoning_tokens");
            usage.input = usage
                .input
                .checked_sub(usage.cache_read)?
                .checked_sub(usage.cache_write)?;
        }
    }
    usage.total_tokens = usage
        .input
        .checked_add(usage.output)?
        .checked_add(usage.cache_read)?
        .checked_add(usage.cache_write)?;
    if usage.reasoning > usage.output
        || report_counter(fields, "total_tokens").is_some_and(|total| total != usage.total_tokens)
        || report_counter(fields, "totalTokenCount")
            .is_some_and(|total| total != usage.total_tokens)
    {
        return None;
    }
    Some(usage)
}

fn validate_report(report: &ModelUsageObservation) -> Result<(), RuntimeError> {
    let terminal = matches!(
        (report.event.as_str(), report.stop_reason),
        (
            "done",
            StopReason::Stop | StopReason::Length | StopReason::ToolUse
        ) | ("error", StopReason::Error)
    );
    if !terminal
        || report.usage_status != UsageStatus::Reported
        || report.metadata_redacted
        || !valid_response_label(&report.response_id)
        || !valid_response_label(&report.response_model)
        || checked_tokens(&report.usage).is_none()
        || !valid_report_fields(&report.usage_fields)
        || reported_counters(&report.usage_fields).as_ref() != Some(&report.usage)
    {
        return Err(invalid_report());
    }
    Ok(())
}

fn no_dispatch_observation(observation: &ModelUsageObservation) -> bool {
    matches!(observation.event.as_str(), "start" | "error")
        && observation.usage_status == UsageStatus::Unknown
        && observation.usage == Usage::default()
        && observation.usage_fields.is_empty()
        && observation.response_id.is_none()
        && observation.response_model.is_none()
        && !observation.metadata_redacted
        && matches!(
            observation.stop_reason,
            StopReason::Pending | StopReason::Error | StopReason::Aborted
        )
}

fn unreconciled_hold(record: &ModelRequestRecord) -> Result<(), RuntimeError> {
    if record.reconciliation.is_some()
        || record.settled_tokens.is_some()
        || record.rejection.is_some()
        || matches!(
            record.terminal,
            Some(
                ModelRequestTerminal::Completed
                    | ModelRequestTerminal::CancelledBeforeDispatch
                    | ModelRequestTerminal::Rejected
            )
        )
    {
        return Err(RuntimeError::InvalidInput(
            "model request reconciliation contradicts its original settlement or reservation"
                .into(),
        ));
    }
    Ok(())
}

fn no_dispatch_message(message: &AssistantMessage) -> bool {
    message.content.is_empty()
        && message.provider_metadata.is_empty()
        && message.usage_status == UsageStatus::Unknown
        && message.usage == Usage::default()
        && message.usage_fields.is_empty()
        && message.response_id.is_none()
        && message.response_model.is_none()
        && matches!(
            message.stop_reason,
            StopReason::Pending | StopReason::Error | StopReason::Aborted
        )
}

/// Accounting observations deliberately omit content. Check the original Agent
/// events too, through this request's MessageEnd and before the next model turn.
fn verify_no_response(
    store: &SessionStore,
    record: &ModelRequestRecord,
) -> Result<(), RuntimeError> {
    let snapshot = store.snapshot(&record.identity.lease.session_id)?;
    let mut next_request = false;
    visit_selected(store, &snapshot, "agent", None, |event| {
        if next_request
            || event.cursor <= record.reservation_cursor.ok_or_else(corrupt)?
            || event.attempt.as_ref() != Some(&record.identity.lease)
        {
            return Ok(());
        }
        let CoreEvent::Agent { event } = &event.event else {
            return Ok(());
        };
        use cayw_agent::AgentEvent;
        let message = match event.as_ref() {
            AgentEvent::MessageStart {
                message: cayw_ai::Message::Assistant(_),
            } => {
                next_request = true;
                None
            }
            AgentEvent::MessageUpdate { event } => event.snapshot(),
            AgentEvent::TurnEnd { message, .. }
            | AgentEvent::MessageEnd {
                message: cayw_ai::Message::Assistant(message),
            } => Some(message),
            _ => None,
        };
        if message.is_some_and(|message| !no_dispatch_message(message)) {
            return Err(RuntimeError::InvalidInput(
                "model request non-dispatch contradicts its original Agent response".into(),
            ));
        }
        Ok(())
    })
}

fn usage_prefix(previous: &Usage, report: &Usage) -> bool {
    let input = |usage: &Usage| {
        usage
            .input
            .checked_add(usage.cache_read)?
            .checked_add(usage.cache_write)
    };
    input(previous)
        .zip(input(report))
        .is_some_and(|(previous, report)| previous <= report)
        && previous.output <= report.output
        && previous.cache_read <= report.cache_read
        && previous.cache_write <= report.cache_write
        && previous.reasoning <= report.reasoning
        && previous.total_tokens <= report.total_tokens
}

fn counter_prefix(previous: &Value, report: Option<&Value>) -> bool {
    match previous {
        Value::Null => true,
        Value::Number(number) => number
            .as_u64()
            .zip(report.and_then(Value::as_u64))
            .is_some_and(|(previous, report)| previous <= report),
        Value::Object(previous) => report.and_then(Value::as_object).is_some_and(|report| {
            previous
                .iter()
                .all(|(key, value)| counter_prefix(value, report.get(key)))
        }),
        _ => false,
    }
}

fn verify_reported_observation(
    previous: &ModelUsageObservation,
    report: &ModelUsageObservation,
) -> Result<(), RuntimeError> {
    if previous.metadata_redacted
        || previous.usage_status == UsageStatus::Invalid
        || (previous.usage_status == UsageStatus::Reported
            && checked_tokens(&previous.usage).is_none())
        || previous
            .response_id
            .as_ref()
            .is_some_and(|id| Some(id) != report.response_id.as_ref())
        || previous
            .response_model
            .as_ref()
            .is_some_and(|model| Some(model) != report.response_model.as_ref())
        || (matches!(
            previous.stop_reason,
            StopReason::Stop | StopReason::Length | StopReason::ToolUse
        ) && previous.stop_reason != report.stop_reason)
        || !usage_prefix(&previous.usage, &report.usage)
        || previous
            .usage_fields
            .iter()
            .any(|(key, value)| !counter_prefix(value, report.usage_fields.get(key)))
    {
        return Err(invalid_report());
    }
    Ok(())
}

fn verify_reported_response(
    store: &SessionStore,
    record: &ModelRequestRecord,
    report: &ModelUsageObservation,
) -> Result<(), RuntimeError> {
    let snapshot = store.snapshot(&record.identity.lease.session_id)?;
    let mut next_request = false;
    visit_selected(store, &snapshot, "agent", None, |event| {
        if next_request
            || event.cursor <= record.reservation_cursor.ok_or_else(corrupt)?
            || event.attempt.as_ref() != Some(&record.identity.lease)
        {
            return Ok(());
        }
        let CoreEvent::Agent { event } = &event.event else {
            return Ok(());
        };
        use cayw_agent::AgentEvent;
        let message = match event.as_ref() {
            AgentEvent::MessageStart {
                message: cayw_ai::Message::Assistant(_),
            } => {
                next_request = true;
                return Ok(());
            }
            AgentEvent::MessageUpdate { event } => {
                if let Some(message) = event.snapshot() {
                    message
                } else {
                    if let Some(observed) = observation(event) {
                        verify_reported_observation(&observed, report)?;
                    }
                    return Ok(());
                }
            }
            AgentEvent::TurnEnd { message, .. }
            | AgentEvent::MessageEnd {
                message: cayw_ai::Message::Assistant(message),
            } => message,
            _ => return Ok(()),
        };
        if message.provider != record.identity.provider || message.model != record.identity.model {
            return Err(invalid_report());
        }
        verify_reported_observation(&message_observation("usage_update", message), report)
    })
}

fn reconciliation_tokens(
    store: &SessionStore,
    record: &ModelRequestRecord,
    outcome: &ModelRequestReconciledOutcome,
) -> Result<u64, RuntimeError> {
    unreconciled_hold(record)?;
    match outcome {
        ModelRequestReconciledOutcome::NotDispatched { .. } => {
            if record
                .observations
                .iter()
                .any(|entry| !no_dispatch_observation(&entry.observation))
            {
                return Err(RuntimeError::InvalidInput(
                    "model request non-dispatch contradicts its original usage or response observations".into(),
                ));
            }
            verify_no_response(store, record)?;
            Ok(0)
        }
        ModelRequestReconciledOutcome::ReportedUsage { report } => {
            validate_report(report)?;
            let tokens = checked_tokens(&report.usage).ok_or_else(invalid_report)?;
            // The trusted report may exceed the original bounded reservation or
            // configured limit; proven usage is the authority.
            if record.started_cursor.is_none()
                || record
                    .output_max_tokens
                    .is_some_and(|limit| report.usage.output > limit)
            {
                return Err(invalid_report());
            }
            for entry in &record.observations {
                verify_reported_observation(&entry.observation, report)?;
            }
            verify_reported_response(store, record, report)?;
            Ok(tokens)
        }
    }
}

fn apply_reconciliation(
    store: &SessionStore,
    records: &mut BTreeMap<String, ModelRequestRecord>,
    event: &EventRecord,
) -> Result<(), RuntimeError> {
    let CoreEvent::Host { kind, data } = &event.event else {
        return Err(corrupt());
    };
    let decision: ReconciliationDecision =
        serde_json::from_value(data.clone()).map_err(|_| corrupt())?;
    let input = decision.decision;
    let record = records
        .get_mut(&input.expected.identity.request_id)
        .ok_or_else(corrupt)?;
    if kind != RECONCILIATION_KIND
        || decision.actor != input.actor
        || event.attempt.is_some()
        || event.session_id != record.identity.lease.session_id
        || event.cursor <= record.last_cursor
        || input.expected != ModelRequestOrigin::from(&*record)
    {
        return Err(corrupt());
    }
    validate_reconciliation(&input).map_err(|_| corrupt())?;
    let tokens = reconciliation_tokens(store, record, &input.outcome).map_err(|_| corrupt())?;
    record.settled_tokens = Some(tokens);
    record.charged_tokens = Some(tokens);
    record.outstanding_reservation_tokens = 0;
    record.reconciliation = Some(ModelRequestReconciliationRecord {
        cursor: event.cursor,
        reconciliation: input,
    });
    Ok(())
}

impl Runtime {
    /// Append a trusted decision for one stopped, unsettled model request.
    /// This releases only that request's token hold. It never resumes a task,
    /// replaces original history, clears other unknowns or reports a price.
    pub async fn reconcile_model_request(
        &self,
        input: ModelRequestReconciliation,
    ) -> Result<ModelRequestReconciliationRecord, RuntimeError> {
        validate_reconciliation(&input)?;
        let session = &input.expected.identity.lease.session_id;
        let budget = {
            let _coordinate = self.inner.coordination.enter()?;
            lineage_root(&self.inner.store, session)?
        };
        let _budget = self
            .inner
            .budget_lock(&budget)
            .try_lock_owned()
            .map_err(|_| RuntimeError::Busy)?;
        let _coordinate = self.inner.coordination.enter()?;
        if lineage_root(&self.inner.store, session)? != budget
            || input.expected.identity.budget_session_id != budget
        {
            return Err(RuntimeError::InvalidInput(
                "model request reconciliation changed its budget identity".into(),
            ));
        }
        let live = self.inner.in_flight_requests();
        let projection = project(&self.inner.store, session, self.model_token_limit(), &live)?;
        let record = projection
            .ledger
            .requests
            .iter()
            .find(|record| record.identity.request_id == input.expected.identity.request_id)
            .ok_or_else(|| RuntimeError::InvalidInput("original model request is absent".into()))?;
        if input.expected != ModelRequestOrigin::from(record) {
            return Err(RuntimeError::InvalidInput(
                "model request reconciliation changed its original identity or cursors".into(),
            ));
        }
        if let Some(existing) = &record.reconciliation {
            return if existing.reconciliation == input {
                Ok(existing.clone())
            } else {
                Err(RuntimeError::InvalidInput(
                    "model request already has a different reconciliation".into(),
                ))
            };
        }
        unreconciled_hold(record)?;
        let _owners = self.stopped_model_budget(&budget)?;
        let snapshot = self.inner.store.snapshot(session)?;
        let task = self.inner.queue.get(&record.identity.task_id)?;
        if task.session_id != *session
            || task.attempt_id.as_deref() != Some(&record.identity.lease.attempt_id)
            || task.worker_id.as_deref() != Some(&record.identity.lease.worker_id)
        {
            return Err(RuntimeError::InvalidInput(
                "model request reconciliation differs from its original Task".into(),
            ));
        }
        reconciliation_tokens(&self.inner.store, record, &input.outcome)?;
        let verifier = self
            .inner
            .config
            .model_request_reconciliation_verifier
            .as_ref()
            .ok_or_else(|| {
                RuntimeError::InvalidInput(
                    "model request reconciliation requires a trusted host verifier".into(),
                )
            })?;
        let data = serde_json::to_value(&input)?;
        if let Some(max_event_bytes) = self.inner.config.max_event_bytes
            && serde_json::to_vec(&json!({"actor": input.actor, "decision": data}))?.len()
                > max_event_bytes
        {
            return Err(RuntimeError::Budget("model accounting event byte"));
        }
        verifier.verify(&input).map_err(|_| {
            RuntimeError::InvalidInput(
                "trusted host verifier rejected model request reconciliation".into(),
            )
        })?;
        let event = self.inner.store.append_control_event(
            session,
            snapshot.cursor,
            None,
            &input.actor,
            RECONCILIATION_KIND,
            data,
        )?;
        self.inner.changed.notify_waiters();
        Ok(ModelRequestReconciliationRecord {
            cursor: event.cursor,
            reconciliation: input,
        })
    }

    /// Keep every execution owner in this budget tree stopped until the decision
    /// commits. Queue records and file locks cover independent Runtime instances.
    fn stopped_model_budget(
        &self,
        budget: &str,
    ) -> Result<Vec<crate::coordination::FileLock>, RuntimeError> {
        let links = lineage_links(&self.inner.store)?;
        let mut owners = Vec::new();
        for snapshot in self.inner.store.list_sessions()? {
            if lineage(&snapshot.id, &links)? != budget {
                continue;
            }
            if snapshot.attempt.is_some()
                || crate::lock(&self.inner.active).contains_key(&snapshot.id)
            {
                return Err(RuntimeError::Busy);
            }
            for task in self.inner.queue.list(&snapshot.id)? {
                if task.holds_slot
                    || matches!(
                        task.state,
                        crate::TaskState::Running
                            | crate::TaskState::WaitingApproval
                            | crate::TaskState::Draining
                    )
                    || (task.state == crate::TaskState::Queued && task.worker_id.is_some())
                {
                    return Err(RuntimeError::Busy);
                }
                owners.push(self.inner.coordination.task(&task.id)?);
            }
        }
        Ok(owners)
    }

    fn model_token_limit(&self) -> Option<u64> {
        [
            self.inner.config.max_total_tokens,
            self.inner
                .config
                .local_agents
                .as_ref()
                .and_then(|agents| agents.shared_total_tokens),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Read-only ledger for the complete persistent session budget lineage.
    /// Missing prices stay unknown even when reported tokens have settled.
    pub fn model_requests(&self, session: &str) -> Result<ModelRequestLedger, RuntimeError> {
        let _coordinate = self.inner.coordination.enter()?;
        read(
            &self.inner.store,
            session,
            self.model_token_limit(),
            &self.inner.in_flight_requests(),
        )
    }
}

fn append(inner: &Inner, lease: &AttemptLease, entry: &Entry) -> Result<u64, RuntimeError> {
    let data = serde_json::to_value(entry)?;
    if let Some(max_event_bytes) = inner.config.max_event_bytes
        && serde_json::to_vec(&data)?.len() > max_event_bytes
    {
        return Err(RuntimeError::Budget("model accounting event byte"));
    }
    let event = inner.store.append_host_event(lease, KIND, data)?;
    inner.changed.notify_waiters();
    Ok(event.cursor)
}

fn checked_tokens(usage: &Usage) -> Option<u64> {
    let total = usage
        .input
        .checked_add(usage.output)?
        .checked_add(usage.cache_read)?
        .checked_add(usage.cache_write)?;
    (total == usage.total_tokens && usage.reasoning <= usage.output).then_some(total)
}

fn terminal_tokens(
    terminal: ModelRequestTerminal,
    observation: &ModelUsageObservation,
) -> Option<u64> {
    let terminal_matches = match terminal {
        ModelRequestTerminal::Completed => {
            observation.event == "done"
                && matches!(
                    observation.stop_reason,
                    StopReason::Stop | StopReason::Length | StopReason::ToolUse
                )
        }
        ModelRequestTerminal::Failed => {
            observation.event == "error" && observation.stop_reason == StopReason::Error
        }
        _ => false,
    };
    if terminal_matches && observation.usage_status == UsageStatus::Reported {
        checked_tokens(&observation.usage)
    } else {
        None
    }
}

fn label(text: &str) -> (String, bool) {
    let mut result = String::new();
    let mut redacted = false;
    for character in text.chars() {
        if character.is_control() || result.len() + character.len_utf8() > MAX_LABEL_BYTES {
            redacted = true;
            continue;
        }
        result.push(character);
    }
    (result, redacted)
}

const FIELDS: &[&str] = &[
    "prompt_tokens",
    "completion_tokens",
    "total_tokens",
    "prompt_tokens_details",
    "completion_tokens_details",
    "cached_tokens",
    "cache_write_tokens",
    "reasoning_tokens",
    "accepted_prediction_tokens",
    "rejected_prediction_tokens",
    "audio_tokens",
    "input_tokens",
    "output_tokens",
    "input_tokens_details",
    "output_tokens_details",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
    "promptTokenCount",
    "candidatesTokenCount",
    "cachedContentTokenCount",
    "thoughtsTokenCount",
    "toolUsePromptTokenCount",
    "totalTokenCount",
];
fn counter_value(value: &Value, depth: usize, redacted: &mut bool) -> Value {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
        Value::Object(object) if depth < 2 && object.len() <= 32 => {
            let mut result = serde_json::Map::new();
            for (key, value) in object {
                if FIELDS.contains(&key.as_str()) {
                    result.insert(key.clone(), counter_value(value, depth + 1, redacted));
                } else {
                    *redacted = true;
                }
            }
            Value::Object(result)
        }
        _ => {
            *redacted = true;
            let kind = match value {
                Value::String(_) => "string",
                Value::Array(_) => "array",
                _ => "object",
            };
            json!({"redacted_type":kind})
        }
    }
}

fn observation(event: &AssistantEvent) -> Option<ModelUsageObservation> {
    let name = match event {
        AssistantEvent::Snapshot { .. } => "snapshot",
        AssistantEvent::Start { .. } => "start",
        AssistantEvent::TextStart { .. } => "text_start",
        AssistantEvent::TextDelta { .. } => "text_delta",
        AssistantEvent::TextEnd { .. } => "text_end",
        AssistantEvent::ThinkingStart { .. } => "thinking_start",
        AssistantEvent::ThinkingDelta { .. } => "thinking_delta",
        AssistantEvent::ThinkingEnd { .. } => "thinking_end",
        AssistantEvent::ToolCallStart { .. } => "tool_call_start",
        AssistantEvent::ToolCallDelta { .. } => "tool_call_delta",
        AssistantEvent::ToolCallEnd { .. } => "tool_call_end",
        AssistantEvent::UsageUpdate { .. } => "usage_update",
        AssistantEvent::Done { .. } => "done",
        AssistantEvent::Error { .. } => "error",
    };
    if let Some(message) = event.snapshot() {
        return Some(message_observation(name, message));
    }
    if let AssistantEvent::UsageUpdate {
        usage,
        usage_status,
        usage_fields,
        response_id,
        response_model,
    } = event
    {
        let message = AssistantMessage {
            usage: usage.clone(),
            usage_status: *usage_status,
            usage_fields: usage_fields.clone(),
            response_id: response_id.clone(),
            response_model: response_model.clone(),
            content: vec![],
            provider: String::new(),
            model: String::new(),
            provider_metadata: BTreeMap::new(),
            stop_reason: StopReason::Pending,
            error_message: None,
            retry_after_ms: None,
            timestamp: 0,
            duration_ms: None,
        };
        return Some(message_observation(name, &message));
    }
    None
}

fn message_observation(event: &str, message: &AssistantMessage) -> ModelUsageObservation {
    let mut metadata_redacted = false;
    let mut usage_fields = BTreeMap::new();
    for (key, value) in &message.usage_fields {
        if FIELDS.contains(&key.as_str()) {
            usage_fields.insert(key.clone(), counter_value(value, 0, &mut metadata_redacted));
        } else {
            metadata_redacted = true;
        }
    }
    let mut response_label = |value: &Option<String>| {
        value.as_ref().map(|value| {
            let (value, redacted) = label(value);
            metadata_redacted |= redacted;
            value
        })
    };
    let response_id = response_label(&message.response_id);
    let response_model = response_label(&message.response_model);
    ModelUsageObservation {
        event: event.into(),
        usage_status: message.usage_status,
        usage: message.usage.clone(),
        usage_fields,
        response_id,
        response_model,
        stop_reason: message.stop_reason,
        metadata_redacted,
    }
}

pub(crate) struct AccountedProvider {
    context: Arc<RunContext>,
    turn: Arc<AtomicU64>,
}
impl AccountedProvider {
    pub(crate) fn new(context: Arc<RunContext>) -> Self {
        Self {
            context,
            turn: Arc::new(AtomicU64::new(0)),
        }
    }
}

struct RequestGuard {
    context: Arc<RunContext>,
    id: String,
    reservation: u64,
    cursor: u64,
    tokens: u64,
    observations: usize,
    started: bool,
    finished: bool,
    recording_failed: bool,
    last_received: Option<ModelUsageObservation>,
    last_persisted: Option<ModelUsageObservation>,
    _permit: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl RequestGuard {
    async fn lock_budget(
        context: &RunContext,
        cancel: &CancellationToken,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, RuntimeError> {
        context.check(&context.cancel)?;
        if context.cancel.is_cancelled() || cancel.is_cancelled() {
            return Err(RuntimeError::Cancelled);
        }
        if context
            .inner
            .queue
            .model_cancelled(&context.task, &context.lease)?
        {
            return Err(RuntimeError::Cancelled);
        }
        let budget_session_id = lineage_root(&context.inner.store, &context.lease.session_id)?;
        let budget_lock = context.inner.budget_lock(&budget_session_id);
        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(RuntimeError::Cancelled),
            _ = context.cancel.cancelled() => return Err(RuntimeError::Cancelled),
            permit = budget_lock.lock_owned() => permit,
        };
        context.check(&context.cancel)?;
        if context.cancel.is_cancelled() || cancel.is_cancelled() {
            return Err(RuntimeError::Cancelled);
        }
        if context
            .inner
            .queue
            .model_cancelled(&context.task, &context.lease)?
        {
            return Err(RuntimeError::Cancelled);
        }
        Ok(permit)
    }

    #[cfg(test)]
    fn reserve_test(
        context: Arc<RunContext>,
        request: &mut ModelRequest,
        id: String,
        turn: u64,
    ) -> Result<Self, RuntimeError> {
        let budget_session_id = lineage_root(&context.inner.store, &context.lease.session_id)?;
        let budget_lock = context.inner.budget_lock(&budget_session_id);
        let permit = budget_lock
            .try_lock_owned()
            .map_err(|_| RuntimeError::Busy)?;
        Self::reserve(context, request, id, turn, permit)
    }

    fn reserve(
        context: Arc<RunContext>,
        request: &mut ModelRequest,
        id: String,
        turn: u64,
        permit: tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<Self, RuntimeError> {
        context.check(&context.cancel)?;
        let _coordinate = context.inner.coordination.enter()?;
        if context
            .inner
            .queue
            .model_cancelled(&context.task, &context.lease)?
            || context.cancel.is_cancelled()
        {
            return Err(RuntimeError::Cancelled);
        }
        context.inner.store.validate_lease(&context.lease)?;
        if request.options.max_tokens == Some(0) || request.model.max_output_tokens == Some(0) {
            return Err(RuntimeError::InvalidInput(
                "model output token limit must be positive".into(),
            ));
        }
        let live = context.inner.in_flight_requests();
        let projection = project(
            &context.inner.store,
            &context.lease.session_id,
            context.scope.token_limit(),
            &live,
        )?;
        let ledger = projection.ledger;
        let limit = context.scope.token_limit();
        let used = ledger
            .settled_tokens
            .checked_add(ledger.charged_unknown_tokens)
            .and_then(|used| used.checked_add(ledger.reserved_tokens))
            .ok_or_else(|| RuntimeError::Budget("model token budget overflow"))?;
        context.scope.tokens().store(used, Ordering::Release);
        let identity = ModelRequestIdentity {
            request_id: id.clone(),
            lease: context.lease.clone(),
            task_id: context.task.id.clone(),
            budget_session_id: ledger.budget_session_id,
            turn,
            provider: request.model.provider.clone(),
            model: request.model.id.clone(),
        };
        let invalid_identity = [&identity.provider, &identity.model]
            .into_iter()
            .any(|text| text.is_empty() || text.chars().any(|c| c.is_control()));
        if invalid_identity {
            return Err(RuntimeError::InvalidInput(
                "model identity must be nonempty and contain no control characters".into(),
            ));
        }
        if let Some(limit) = limit
            && (ledger.overflowed || used >= limit)
        {
            append(
                &context.inner,
                &context.lease,
                &Entry::Rejected {
                    identity,
                    token_limit: Some(limit),
                    reason: "model_token_budget_exhausted".into(),
                },
            )?;
            return Err(RuntimeError::Budget("model token reservation"));
        }
        let runtime = Runtime {
            inner: context.inner.clone(),
        };
        request.messages = if context.inner.config.main_session {
            runtime.main_session_input_messages(&context.lease.session_id, &request.messages)?
        } else {
            runtime.model_input_messages(&context.lease.session_id, &request.messages)?
        };
        // The serialized request (system prompt and tool definitions included)
        // is a conservative upper bound on input tokens, never an estimate below
        // the real cost.
        let input_token_bound = serde_json::to_vec(&request)?.len().max(1) as u64;
        let requested_output = request
            .options
            .max_tokens
            .or(request.model.max_output_tokens);
        let (reservation_tokens, output_max_tokens) = match limit {
            None => (0, requested_output),
            Some(limit) => {
                let remaining = limit - used;
                let output_cap = requested_output.unwrap_or(remaining).min(remaining).max(1);
                let reservation = input_token_bound.saturating_add(output_cap).min(remaining);
                request.options.max_tokens = Some(output_cap);
                (reservation, Some(output_cap))
            }
        };
        let cursor = append(
            &context.inner,
            &context.lease,
            &Entry::Reserved {
                identity: identity.clone(),
                tokens: reservation_tokens,
                token_limit: limit,
                input_token_bound,
                output_max_tokens,
            },
        )?;
        context.inner.mark_in_flight(identity);
        let new_occupied = used.saturating_add(reservation_tokens);
        context
            .scope
            .tokens()
            .store(new_occupied, Ordering::Release);
        drop(_coordinate);
        Ok(Self {
            context,
            id,
            reservation: cursor,
            cursor,
            tokens: reservation_tokens,
            observations: 0,
            started: false,
            finished: false,
            recording_failed: false,
            last_received: None,
            last_persisted: None,
            _permit: Some(permit),
        })
    }
    fn record(&mut self, mut entry: Entry) -> Result<Option<u64>, RuntimeError> {
        let result = (|| {
            let _coordinate = self.context.inner.coordination.enter()?;
            // Peer cancellation and this commit use the same process-shared
            // fence. A local CancellationToken is not the durable authority.
            let cancelled = self
                .context
                .inner
                .queue
                .model_cancelled(&self.context.task, &self.context.lease)?;
            if cancelled {
                self.context.cancel.cancel();
            }
            if let Entry::Observed { observation, .. } = &entry
                && !self.recording_failed
                && !matches!(observation.event.as_str(), "done" | "error")
                && self.last_persisted.as_ref() == Some(observation)
            {
                // Agent events retain every text fragment. Repeated accounting
                // metadata needs no new row, but still checks durable ownership.
                self.context
                    .inner
                    .store
                    .validate_lease(&self.context.lease)?;
                return Ok(None);
            }
            if matches!(entry, Entry::Started { .. }) {
                if cancelled || self.context.cancel.is_cancelled() {
                    return Err(RuntimeError::Cancelled);
                }
                self.context.inner.queue.check(&self.context.task)?;
            }
            let charged = match &mut entry {
                Entry::Finished {
                    terminal,
                    settled_tokens,
                    charged_tokens,
                    ..
                } => {
                    // A pre-dispatch release is itself the durable record of the
                    // cancellation. It is only legal before the dispatch marker
                    // and must not be downgraded back into an unsettled hold.
                    let releasing =
                        *terminal == ModelRequestTerminal::CancelledBeforeDispatch && !self.started;
                    if *terminal == ModelRequestTerminal::CancelledBeforeDispatch && !releasing {
                        // Never let a post-dispatch call claim a pre-dispatch
                        // release; retain it conservatively instead.
                        *terminal = ModelRequestTerminal::Cancelled;
                        *settled_tokens = None;
                    } else if (cancelled || self.context.cancel.is_cancelled()) && !releasing {
                        *terminal = ModelRequestTerminal::Cancelled;
                        *settled_tokens = None;
                    }
                    // Known usage settles its actual amount. Unknown usage is
                    // charged the bounded reservation once, when a limit exists,
                    // and released immediately.
                    let charged = match *settled_tokens {
                        Some(tokens) => Some(tokens),
                        None if self.context.scope.token_limit().is_some() => Some(self.tokens),
                        None => None,
                    };
                    *charged_tokens = charged;
                    charged
                }
                _ => None,
            };
            // This request owns its cursor chain. Append only the new fact;
            // projecting all earlier usage on each delta makes long streams quadratic.
            let cursor = append(&self.context.inner, &self.context.lease, &entry)?;
            self.cursor = cursor;
            if let Entry::Observed { observation, .. } = entry {
                self.last_persisted = Some(observation);
            }
            Ok(charged)
        })();
        if result
            .as_ref()
            .is_err_and(|error| !matches!(error, RuntimeError::Cancelled))
        {
            self.recording_failed = true;
        }
        result
    }
    fn start(&mut self) -> Result<(), RuntimeError> {
        // This synchronous commit is dispatch admission. A later cancel cannot
        // undo an admitted external request, but it can never settle its hold.
        self.record(Entry::Started {
            request_id: self.id.clone(),
            reservation_cursor: self.reservation,
            previous_cursor: self.cursor,
        })?;
        self.started = true;
        Ok(())
    }
    /// Releases the reservation of a request whose durable cancellation was
    /// observed before the dispatch marker. Only valid before `start()`.
    fn release_cancelled_before_dispatch(&mut self) -> Result<(), RuntimeError> {
        if self.started {
            return Err(RuntimeError::Worker(
                "post-dispatch cancellation cannot release model reservation".into(),
            ));
        }
        self.finish(ModelRequestTerminal::CancelledBeforeDispatch, Some(0))
    }
    /// Record one accounting observation. Invalid usage stays visible as
    /// invalid metadata; it never aborts the response or claims a terminal.
    fn observe(&mut self, event: &AssistantEvent) -> Result<(), RuntimeError> {
        let Some(mut value) = observation(event) else {
            // Content-only deltas need no usage row, but keep the same durable
            // cancellation and ownership checks as coalesced observations.
            let _coordinate = self.context.inner.coordination.enter()?;
            if self
                .context
                .inner
                .queue
                .model_cancelled(&self.context.task, &self.context.lease)?
            {
                self.context.cancel.cancel();
            }
            self.context
                .inner
                .store
                .validate_lease(&self.context.lease)?;
            return Ok(());
        };
        if value.usage_status == UsageStatus::Invalid
            || (value.usage_status == UsageStatus::Reported
                && checked_tokens(&value.usage).is_none())
        {
            value.usage_status = UsageStatus::Invalid;
        }
        self.last_received = Some(value.clone());
        self.record(Entry::Observed {
            request_id: self.id.clone(),
            reservation_cursor: self.reservation,
            previous_cursor: self.cursor,
            observation: value,
        })?;
        self.observations += 1;
        Ok(())
    }
    fn finish(
        &mut self,
        terminal: ModelRequestTerminal,
        settled_tokens: Option<u64>,
    ) -> Result<(), RuntimeError> {
        let result = self.record(Entry::Finished {
            request_id: self.id.clone(),
            reservation_cursor: self.reservation,
            previous_cursor: self.cursor,
            terminal,
            settled_tokens,
            charged_tokens: None,
            last_received: self.last_received.clone(),
        });
        // The durable terminal (when committed) already carries the charge, so
        // the request is no longer live even if this local commit failed.
        self.context.inner.clear_in_flight(&self.id);
        self.finished = result.is_ok();
        if let Some(tokens) = result? {
            // Update only the shared in-memory hold; a later read failure must
            // not charge the same request twice.
            let _ = self.context.scope.tokens().fetch_update(
                Ordering::AcqRel,
                Ordering::Acquire,
                |occupied| occupied.checked_sub(self.tokens)?.checked_add(tokens),
            );
        }
        self._permit.take();
        Ok(())
    }
}
impl Drop for RequestGuard {
    fn drop(&mut self) {
        if !self.finished {
            // A guard dropped before the dispatch marker provably never reached
            // a Provider and releases with known zero consumption. Any other
            // drop records a terminal with unknown usage, charged once when a
            // limit exists.
            let durably_cancelled = self.context.cancel.is_cancelled()
                || matches!(
                    self.context
                        .inner
                        .queue
                        .model_cancelled(&self.context.task, &self.context.lease),
                    Ok(true)
                );
            let released_before_dispatch =
                !self.started && !self.recording_failed && durably_cancelled;
            let terminal = if self.recording_failed {
                ModelRequestTerminal::RecordingFailed
            } else if released_before_dispatch {
                ModelRequestTerminal::CancelledBeforeDispatch
            } else if durably_cancelled {
                ModelRequestTerminal::Cancelled
            } else {
                ModelRequestTerminal::Dropped
            };
            let settled = released_before_dispatch.then_some(0);
            if self.finish(terminal, settled).is_err() {
                self.context.model_recording_failed();
            }
        }
        self._permit.take();
    }
}

fn error_message(message: &AssistantMessage, reason: &'static str) -> AssistantEvent {
    let mut message = message.clone().failure(StopReason::Error, reason);
    message.retry_after_ms = None;
    AssistantEvent::Error { message }
}
impl Provider for AccountedProvider {
    fn stream(&self, request: ModelRequest, cancel: CancellationToken) -> AssistantStream {
        let turn = self.turn.fetch_add(1, Ordering::AcqRel) + 1;
        let context = self.context.clone();
        let capacity = context.selection.provider.capacity();
        if request.model.provider != "magpie" {
            return accounted_request(context, request, cancel, turn, capacity, None);
        }
        // An SDK may supply its own adapter without a shared route. Its retry
        // still uses the same admission path for this model round.
        let capacity = capacity.unwrap_or_default();
        let turn_counter = self.turn.clone();
        async_stream::stream! {
            let mut first = accounted_request(context.clone(), request.clone(), cancel.clone(), turn, Some(capacity.clone()), None);
            while let Some(event) = first.next().await {
                if let AssistantEvent::Error { message } = &event
                    && message.stop_reason == StopReason::Error
                    && message.retry_after_ms.is_some()
                {
                    // The first request is closed and recorded. Keep the same
                    // input for one re-admission; RFC 9110 §9.2.2 advises against
                    // automatically retrying a failed automatic retry.
                    drop(first);
                    let turn = turn_counter.fetch_add(1, Ordering::AcqRel) + 1;
                    let mut retry = accounted_request(context, request, cancel, turn, Some(capacity), message.error_message.clone());
                    while let Some(event) = retry.next().await {
                        yield event;
                    }
                    return;
                }
                yield event;
            }
        }.boxed()
    }
}

pub(crate) fn model_retry_at(message: &AssistantMessage) -> Option<tokio::time::Instant> {
    if message.stop_reason != StopReason::Error
        || !message.content.is_empty()
        || message.usage_status != UsageStatus::Unknown
    {
        return None;
    }
    tokio::time::Instant::now().checked_add(Duration::from_millis(message.retry_after_ms?))
}

fn accounted_request(
    context: Arc<RunContext>,
    mut request: ModelRequest,
    cancel: CancellationToken,
    turn: u64,
    capacity: Option<Arc<ProviderCapacity>>,
    wait_reason: Option<String>,
) -> AssistantStream {
    let id = uuid::Uuid::new_v4().to_string();
    let stream:BoxStream<'static,AssistantEvent>=async_stream::stream! {
            let mut partial = AssistantMessage::new(&request.model);
            let mut waiting_shown = false;
            let (mut activity, mut admission, reservation) = loop {
                if let Some(capacity) = &capacity
                    && let Some(until) = capacity.blocked_until()
                {
                    if let Err(error) = context.activity.park_model_wait(&context) {
                        let _ = context.record_error(error);
                        yield error_message(&partial, "model wait could not update scheduler activity");
                        return;
                    }
                    if !waiting_shown {
                        let mut waiting = AssistantMessage::new(&request.model);
                        waiting.retry_after_ms = until
                            .checked_duration_since(tokio::time::Instant::now())
                            .and_then(|delay| u64::try_from(delay.as_millis()).ok());
                        waiting.error_message = Some(wait_reason.clone().unwrap_or_else(|| "Waiting for model request capacity".into()));
                        yield AssistantEvent::Snapshot { message: waiting };
                        waiting_shown = true;
                    }
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {},
                        _ = context.cancel.cancelled() => {},
                        _ = capacity.wait_ready() => continue,
                    }
                    yield AssistantEvent::Error {
                        message: partial.failure(StopReason::Aborted, "model request cancelled while waiting for capacity"),
                    };
                    return;
                }
                let mut activity = match crate::scheduler::Activity::model(&context, &cancel).await {
                    Ok(activity) => activity,
                    Err(error) => {
                        let _ = context.record_error(error);
                        yield error_message(&partial, "model request has no scheduler admission");
                        return;
                    }
                };
                let permit = match RequestGuard::lock_budget(&context, &cancel).await {
                    Ok(permit) => permit,
                    Err(error) => break (activity, None, Err(error)),
                };
                let admission = capacity.as_ref().and_then(|capacity| capacity.try_start());
                if capacity.is_some() && admission.is_none() {
                    // The route changed while this task waited for its workspace
                    // slot or budget lock. Neither should be held during the wait.
                    drop(permit);
                    if let Err(error) = activity.finish() {
                        let _ = context.record_error(error);
                        yield error_message(&partial, "model wait could not update scheduler activity");
                        return;
                    }
                    continue;
                }
                let reservation = RequestGuard::reserve(context.clone(), &mut request, id, turn, permit);
                break (activity, admission, reservation);
            };
            let mut guard = match reservation {
                Ok(guard) => guard,
                Err(error) => {
                    drop(admission);
                    if !matches!(error, RuntimeError::Budget(_) | RuntimeError::Cancelled | RuntimeError::InvalidInput(_)) {
                        context.model_recording_failed();
                    }
                    if matches!(error, RuntimeError::Cancelled) {
                        yield AssistantEvent::Error {
                            message: partial.failure(
                                StopReason::Aborted,
                                "model request cancelled before admission",
                            ),
                        };
                    } else {
                        yield error_message(&partial, "model request was refused before provider invocation; inspect its persistent ledger and budget");
                    }
                    return;
                }
            };
            // `start()` checks the durable queue fence and the owner token at
            // commit time. A per-request cancellation observed before the
            // marker is equally provably undispatched.
            if cancel.is_cancelled() {
                drop(admission);
                if guard.release_cancelled_before_dispatch().is_err() {
                    context.model_recording_failed();
                    yield AssistantEvent::Error {message:partial.failure(StopReason::Aborted,"model request cancelled before dispatch admission; its unused reservation could not be released")};
                } else {
                    yield AssistantEvent::Error {message:partial.failure(StopReason::Aborted,"model request cancelled before dispatch admission; unused reservation released")};
                }
                return;
            }
            if let Err(error) = guard.start() {
                drop(admission);
                if matches!(error,RuntimeError::Cancelled) {
                    if guard.release_cancelled_before_dispatch().is_err() {
                        context.model_recording_failed();
                        yield AssistantEvent::Error {message:partial.failure(StopReason::Aborted,"model request cancelled before dispatch admission; its unused reservation could not be released")};
                    } else {
                        yield AssistantEvent::Error {message:partial.failure(StopReason::Aborted,"model request cancelled before dispatch admission; unused reservation released")};
                    }
                } else {
                    context.model_recording_failed();
                    let _ = guard.finish(ModelRequestTerminal::RecordingFailed,None);
                    yield error_message(&partial,"model request recording failed before provider invocation");
                }
                return;
            }
            // Everything before `start()` is provably undispatched and releases
            // its own hold there. Once the durable `Started` marker exists, the
            // request is treated as possibly dispatched: a later cancellation
            // aborts the adapter through `provider_cancel`, and its unknown
            // usage is charged once from the bounded reservation.
            let provider_cancel=cancel.child_token();
            let _cancel_on_drop=provider_cancel.clone().drop_guard();
            let mut upstream=context.selection.provider.stream(request,provider_cancel.clone());
            let mut received_output = false;
            while let Some(mut event)=upstream.next().await {
                let mut retry_at = None;
                if let AssistantEvent::Error { message } = &mut event {
                    if !received_output && admission.is_some() {
                        retry_at = model_retry_at(message);
                    }
                    if retry_at.is_none() {
                        message.retry_after_ms = None;
                    }
                }
                received_output |= !matches!(event, AssistantEvent::Start { .. });
                if event.apply_to(&mut partial).is_err() {
                    provider_cancel.cancel();
                    drop(upstream);
                    drop(admission);
                    let _ = guard.finish(ModelRequestTerminal::Failed, None);
                    yield error_message(&partial, "provider event does not match its content block");
                    return;
                }
                // Share the refusal before recording the terminal can release
                // the budget lock for another request on the same route.
                if let Some(retry_at) = retry_at
                    && let Some(admission) = &admission
                {
                    admission.defer_until(retry_at);
                }
                // Invalid usage is still recorded as invalid metadata; it never
                // aborts the response. Settlement then treats usage as unknown.
                if guard.observe(&event).is_err() {
                    context.model_recording_failed();
                    let _ = guard.finish(ModelRequestTerminal::RecordingFailed,None);
                    provider_cancel.cancel();
                    drop(upstream);
                    drop(admission);
                    yield error_message(&partial,"model event recording failed; unknown usage is charged once");
                    return;
                }
                if event.is_terminal() {
                    let message=&partial;
                    let successful=matches!(event,AssistantEvent::Done{..}) && matches!(message.stop_reason,StopReason::Stop|StopReason::Length|StopReason::ToolUse) && !cancel.is_cancelled() && !context.cancel.is_cancelled();
                    let terminal=if successful {ModelRequestTerminal::Completed} else if message.stop_reason==StopReason::Aborted||cancel.is_cancelled()||context.cancel.is_cancelled() {ModelRequestTerminal::Cancelled} else {ModelRequestTerminal::Failed};
                    let settlement = guard.last_received.as_ref().and_then(|last| terminal_tokens(terminal, last));
                    if guard.finish(terminal,settlement).is_err() {
                        context.model_recording_failed();
                        let _ = guard.finish(ModelRequestTerminal::RecordingFailed,None);
                        provider_cancel.cancel();
                        drop(upstream);
                        drop(admission);
                        yield error_message(&partial,"model terminal recording failed; unknown usage is charged once");
                        return;
                    }
                    drop(upstream);
                    let cancelled = context.cancel.is_cancelled() || cancel.is_cancelled();
                    if successful && !cancelled && let Some(admission) = &mut admission {
                        admission.confirm();
                    }
                    drop(admission);
                    if let Err(error) = activity.finish() {
                        let _ = context.record_error(error);
                        yield error_message(&partial,"model completion could not update scheduler activity");
                        return;
                    }
                    if context.cancel.is_cancelled() || cancel.is_cancelled() {
                        partial.retry_after_ms = None;
                        yield AssistantEvent::Error {message:partial.failure(StopReason::Aborted,"model request cancelled; unknown usage is charged once")};
                    } else {
                        yield event;
                    }
                    return;
                }
                yield event;
            }
            drop(upstream);
            drop(admission);
            if guard.finish(ModelRequestTerminal::MissingTerminal,None).is_err() {context.model_recording_failed();}
            yield error_message(&partial,"model stream ended without a terminal; unknown usage is charged once");
        }.boxed();
    stream
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RuntimeConfig, queue::TaskLease};
    use cayw_ai::{Model, StreamOptions};

    struct UnreachableProvider;
    impl Provider for UnreachableProvider {
        fn stream(&self, _: ModelRequest, _: CancellationToken) -> AssistantStream {
            panic!("provider must not run");
        }
    }
    fn context(root: &std::path::Path) -> (Runtime, Arc<RunContext>, ModelRequest) {
        context_with_limit(root, Some(1000))
    }

    fn context_with_limit(
        root: &std::path::Path,
        max_total_tokens: Option<u64>,
    ) -> (Runtime, Arc<RunContext>, ModelRequest) {
        std::fs::create_dir(root.join("workspace")).unwrap();
        let model = Model::new("fixture", "accounting-guard");
        let runtime = Runtime::open(
            root.join("session.db"),
            root.join("workspace"),
            Arc::new(UnreachableProvider),
            model.clone(),
            RuntimeConfig {
                max_total_tokens,
                ..Default::default()
            },
        )
        .unwrap();
        let session = runtime.create(None).unwrap();
        let task = runtime.enqueue(&session.id, "guard fixture").unwrap();
        let worker = runtime.inner.queue.claim(&task.id).unwrap();
        assert!(runtime.inner.queue.admit(&worker, 4).unwrap());
        let lease = runtime
            .inner
            .store
            .begin_attempt(&session.id, &worker.worker)
            .unwrap();
        runtime
            .inner
            .queue
            .attach(&worker, &lease.attempt_id)
            .unwrap();
        let context = Arc::new(RunContext::model_fixture(
            runtime.inner.clone(),
            lease,
            TaskLease {
                id: worker.id,
                worker: worker.worker,
                fence: worker.fence,
            },
        ));
        let request = ModelRequest {
            model,
            messages: vec![cayw_ai::Message::user("guard fixture")],
            options: StreamOptions::default(),
        };
        (runtime, context, request)
    }

    fn checkpoint_event(message: &AssistantMessage) -> AssistantEvent {
        AssistantEvent::Snapshot {
            message: message.clone(),
        }
    }

    fn request_guard(context: &Arc<RunContext>, request: &mut ModelRequest) -> RequestGuard {
        RequestGuard::reserve_test(
            context.clone(),
            request,
            uuid::Uuid::new_v4().to_string(),
            1,
        )
        .unwrap()
    }

    fn request_identity(
        context: &Arc<RunContext>,
        request: &ModelRequest,
        request_id: String,
    ) -> ModelRequestIdentity {
        ModelRequestIdentity {
            request_id,
            lease: context.lease.clone(),
            task_id: context.task.id.clone(),
            budget_session_id: context.lease.session_id.clone(),
            turn: 1,
            provider: request.model.provider.clone(),
            model: request.model.id.clone(),
        }
    }

    fn reopen_runtime(root: &std::path::Path, model: &Model, max_total_tokens: u64) -> Runtime {
        Runtime::open(
            root.join("session.db"),
            root.join("workspace"),
            Arc::new(UnreachableProvider),
            model.clone(),
            RuntimeConfig {
                max_total_tokens: Some(max_total_tokens),
                ..Default::default()
            },
        )
        .unwrap()
    }

    fn reopen_ledger(root: &std::path::Path, session: &str) -> ModelRequestLedger {
        let store = SessionStore::open(root.join("session.db")).unwrap();
        read(&store, session, Some(1000), &BTreeMap::new()).unwrap()
    }

    #[test]
    fn trusted_report_replaces_a_dropped_requests_charge_with_proven_usage() {
        struct CompleteCapture;
        impl ModelRequestReconciliationVerifier for CompleteCapture {
            fn verify(&self, input: &ModelRequestReconciliation) -> Result<(), String> {
                if input.evidence == "complete synthetic capture" {
                    Ok(())
                } else {
                    Err("capture is incomplete".into())
                }
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        let mut message = AssistantMessage::new(&request.model);
        message.response_id = Some("drop-response".into());
        message.response_model = Some("drop-model".into());
        guard.observe(&checkpoint_event(&message)).unwrap();
        drop(guard);
        let session = &context.lease.session_id;
        let original_ledger = runtime.model_requests(session).unwrap();
        let original = original_ledger.requests[0].clone();
        assert_eq!(original.terminal, Some(ModelRequestTerminal::Dropped));
        assert_eq!(original.settled_tokens, None);
        assert_eq!(original.charged_tokens, Some(1000));
        assert_eq!(original_ledger.reserved_tokens, 0);
        assert_eq!(original_ledger.charged_unknown_tokens, 1000);
        assert!(original_ledger.usage_unknown);
        runtime
            .inner
            .queue
            .finish(
                &context.task,
                crate::queue::TaskTerminal::Failed,
                Some("synthetic dropped execution".into()),
                |_| Ok(()),
            )
            .unwrap();
        runtime.store().finish_attempt(&context.lease).unwrap();
        let peer = Runtime::open(
            temp.path().join("session.db"),
            temp.path().join("workspace"),
            Arc::new(UnreachableProvider),
            request.model.clone(),
            RuntimeConfig {
                max_total_tokens: Some(1000),
                model_request_reconciliation_verifier: Some(Arc::new(CompleteCapture)),
                ..Default::default()
            },
        )
        .unwrap();
        let report = ModelUsageObservation {
            event: "done".into(),
            usage_status: UsageStatus::Reported,
            usage: Usage {
                input: 4,
                output: 2,
                total_tokens: 6,
                ..Default::default()
            },
            usage_fields: BTreeMap::from([
                ("input_tokens".into(), json!(4)),
                ("output_tokens".into(), json!(2)),
            ]),
            response_id: message.response_id,
            response_model: message.response_model,
            stop_reason: StopReason::Stop,
            metadata_redacted: false,
        };
        let mut input = ModelRequestReconciliation {
            expected: ModelRequestOrigin::from(&original),
            actor: "fixture-host".into(),
            evidence: "incomplete synthetic capture".into(),
            outcome: ModelRequestReconciledOutcome::ReportedUsage { report },
        };
        assert!(futures::executor::block_on(peer.reconcile_model_request(input.clone())).is_err());
        assert_eq!(peer.model_requests(session).unwrap().requests[0], original);
        input.evidence = "complete synthetic capture".into();
        let before = runtime.store().snapshot(session).unwrap();
        let task = runtime.task(&context.task.id).unwrap();
        let result = futures::executor::block_on(peer.reconcile_model_request(input)).unwrap();
        let after = runtime.model_requests(session).unwrap();
        let mut expected = original;
        expected.settled_tokens = Some(6);
        expected.charged_tokens = Some(6);
        expected.outstanding_reservation_tokens = 0;
        expected.reconciliation = Some(result.clone());
        assert_eq!(after.requests, vec![expected]);
        assert_eq!(after.settled_tokens, 6);
        assert_eq!(after.reserved_tokens, 0);
        assert_eq!(after.charged_unknown_tokens, 0);
        assert_eq!(after.remaining_tokens, Some(994));
        assert!(!after.usage_unknown);
        assert_eq!(runtime.task(&context.task.id).unwrap(), task);
        let mut expected_snapshot = before;
        expected_snapshot.cursor = result.cursor;
        assert_eq!(
            runtime.store().snapshot(session).unwrap(),
            expected_snapshot
        );
    }

    #[test]
    fn consecutive_equal_observations_keep_every_metadata_change_and_return() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        let mut message = AssistantMessage::new(&request.model);
        let mut events = vec![checkpoint_event(&message)];
        events.push(AssistantEvent::TextEnd {
            index: 0,
            partial: message.clone(),
        });
        // A -> B -> A must retain the second A.
        events.push(checkpoint_event(&message));
        message.usage_status = UsageStatus::Partial;
        events.push(checkpoint_event(&message));
        message.usage.input = 4;
        message.usage.total_tokens = 4;
        events.push(checkpoint_event(&message));
        message.usage_fields.insert("input_tokens".into(), json!(4));
        events.push(checkpoint_event(&message));
        message.response_id = Some("original-response".into());
        events.push(checkpoint_event(&message));
        message.response_model = Some("original-model".into());
        events.push(checkpoint_event(&message));
        message.stop_reason = StopReason::Length;
        events.push(checkpoint_event(&message));
        message.usage_fields.insert("unrecognized".into(), json!(1));
        events.push(checkpoint_event(&message));
        let expected = events.iter().filter_map(observation).collect::<Vec<_>>();
        assert!(expected.windows(2).all(|pair| pair[0] != pair[1]));
        for event in &events {
            guard.observe(event).unwrap();
            let cursor = runtime
                .store()
                .snapshot(&context.lease.session_id)
                .unwrap()
                .cursor;
            guard.observe(event).unwrap();
            assert_eq!(
                runtime
                    .store()
                    .snapshot(&context.lease.session_id)
                    .unwrap()
                    .cursor,
                cursor
            );
        }
        assert_eq!(guard.observations, events.len() * 2);
        guard
            .finish(ModelRequestTerminal::MissingTerminal, None)
            .unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(
            ledger.requests[0]
                .observations
                .iter()
                .map(|entry| entry.observation.clone())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 1000);
        assert_eq!(ledger.settled_tokens, 0);
        assert!(ledger.usage_unknown);
        assert_eq!(
            reopen_ledger(temp.path(), &context.lease.session_id),
            ledger
        );
    }

    #[test]
    fn equal_terminal_observations_are_never_coalesced() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        let mut message = AssistantMessage::new(&request.model);
        message.stop_reason = StopReason::Stop;
        let done = AssistantEvent::Done {
            message: message.clone(),
        };
        let error = AssistantEvent::Error {
            message: message.failure(StopReason::Error, "synthetic failure"),
        };
        for event in [&done, &done, &error, &error] {
            guard.observe(event).unwrap();
        }
        guard.finish(ModelRequestTerminal::Failed, None).unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(
            ledger.requests[0]
                .observations
                .iter()
                .map(|entry| entry.observation.event.as_str())
                .collect::<Vec<_>>(),
            ["done", "done", "error", "error"]
        );
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 1000);
    }

    #[test]
    fn content_delta_preserves_peer_cancel_checks_without_a_usage_observation() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let peer = reopen_runtime(temp.path(), &request.model, 1000);
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        let event = AssistantEvent::TextDelta {
            index: 0,
            delta: "content".into(),
        };
        guard.observe(&event).unwrap();
        assert_eq!(guard.observations, 0);
        assert!(
            peer.cancel(&peer.task(&context.task.id).unwrap().cancel_target())
                .unwrap()
        );
        guard.observe(&event).unwrap();
        assert!(context.cancel.is_cancelled());
        assert_eq!(guard.observations, 0);
        guard.finish(ModelRequestTerminal::Cancelled, None).unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert!(ledger.requests[0].observations.is_empty());
        assert_eq!(
            ledger.requests[0].terminal,
            Some(ModelRequestTerminal::Cancelled)
        );
    }

    #[test]
    fn equal_observation_observes_peer_cancel_before_releasing_its_hold() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let peer = reopen_runtime(temp.path(), &request.model, 1000);
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        let mut message = AssistantMessage::new(&request.model);
        message.usage = Usage {
            input: 4,
            output: 4,
            total_tokens: 8,
            ..Default::default()
        };
        message.usage_status = UsageStatus::Reported;
        let event = checkpoint_event(&message);
        guard.observe(&event).unwrap();
        assert!(
            peer.cancel(&peer.task(&context.task.id).unwrap().cancel_target())
                .unwrap()
        );
        assert!(!context.cancel.is_cancelled());
        guard.observe(&event).unwrap();
        assert!(context.cancel.is_cancelled());
        assert!(!guard.recording_failed);
        guard
            .finish(ModelRequestTerminal::Completed, Some(8))
            .unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(ledger.requests[0].observations.len(), 1);
        assert_eq!(ledger.requests[0].identity.lease, context.lease);
        assert_eq!(
            ledger.requests[0].terminal,
            Some(ModelRequestTerminal::Cancelled)
        );
        assert_eq!(ledger.requests[0].settled_tokens, None);
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 1000);
        assert_eq!(ledger.remaining_tokens, Some(0));
        assert!(ledger.usage_unknown);
        assert_eq!(ledger.cost_status, ModelCostStatus::Unknown);
        assert!(ledger.cost_amount.is_none() && ledger.cost_currency.is_none());
    }

    #[test]
    fn equal_observation_rejects_a_recovered_core_lease() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        let event = checkpoint_event(&AssistantMessage::new(&request.model));
        guard.observe(&event).unwrap();
        runtime.store().recover(&context.lease.session_id).unwrap();
        let recovered = runtime.store().snapshot(&context.lease.session_id).unwrap();
        assert!(!context.cancel.is_cancelled());
        assert!(guard.observe(&event).is_err());
        assert!(guard.recording_failed);
        drop(guard);
        assert!(crate::lock(&context.model_recording_error).is_some());
        assert!(!context.unknown.load(Ordering::Acquire));
        assert_eq!(
            runtime.store().snapshot(&context.lease.session_id).unwrap(),
            recovered
        );
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(ledger.requests[0].observations.len(), 1);
        assert_eq!(ledger.requests[0].terminal, None);
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 1000);
        assert_eq!(ledger.remaining_tokens, Some(0));
        assert!(ledger.usage_unknown);
    }

    #[test]
    fn received_observations_cross_the_previous_quota_and_keep_the_terminal() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        let mut message = AssistantMessage::new(&request.model);
        guard.observe(&checkpoint_event(&message)).unwrap();
        // Exercise the former received-count boundary without thousands of disk writes.
        guard.observations = 65_535;
        guard.observe(&checkpoint_event(&message)).unwrap();
        message.response_id = Some("received-after-old-quota".into());
        guard.observe(&checkpoint_event(&message)).unwrap();
        assert_eq!(guard.observations, 65_537);
        guard
            .finish(ModelRequestTerminal::MissingTerminal, None)
            .unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(ledger.requests[0].observations.len(), 2);
        assert_eq!(
            ledger.requests[0].observations[1].observation.response_id,
            message.response_id
        );
        assert_eq!(
            ledger.requests[0].terminal,
            Some(ModelRequestTerminal::MissingTerminal)
        );
        assert_eq!(ledger.reserved_tokens, 0);
    }

    #[test]
    fn recording_failure_cannot_be_hidden_by_an_equal_previous_observation() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        let message = AssistantMessage::new(&request.model);
        let first = checkpoint_event(&message);
        guard.observe(&first).unwrap();
        let db = rusqlite::Connection::open(temp.path().join("session.db")).unwrap();
        db.execute_batch("CREATE TRIGGER observed_fixture_failure BEFORE INSERT ON core_events WHEN json_extract(NEW.record,'$.event.kind')='model_request' AND json_extract(NEW.record,'$.event.data.record')='observed' BEGIN SELECT RAISE(ABORT,'observation write fixture'); END;").unwrap();
        let mut changed = message.clone();
        changed.response_id = Some("failed-write".into());
        assert!(guard.observe(&checkpoint_event(&changed)).is_err());
        assert!(guard.recording_failed);
        assert!(guard.observe(&first).is_err());
        guard
            .finish(ModelRequestTerminal::RecordingFailed, None)
            .unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(ledger.requests[0].observations.len(), 1);
        assert_eq!(
            ledger.requests[0].terminal,
            Some(ModelRequestTerminal::RecordingFailed)
        );
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 1000);
        assert!(ledger.usage_unknown);
        assert!(!context.unknown.load(Ordering::Acquire));
    }

    #[test]
    fn invalid_and_excess_usage_are_recorded_without_aborting() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, first_context, mut request) = context(temp.path());
        let mut guard = request_guard(&first_context, &mut request);
        guard.start().unwrap();
        let mut message = AssistantMessage::new(&request.model);
        message.usage = Usage {
            input: 4,
            output: 4,
            total_tokens: 1,
            ..Default::default()
        };
        message.usage_status = UsageStatus::Reported;
        message.stop_reason = StopReason::Stop;
        let done = AssistantEvent::Done {
            message: message.clone(),
        };
        guard.observe(&done).unwrap();
        guard.observe(&done).unwrap();
        assert!(!guard.recording_failed, "invalid usage must not abort");
        guard.finish(ModelRequestTerminal::Completed, None).unwrap();
        let ledger = runtime
            .model_requests(&first_context.lease.session_id)
            .unwrap();
        assert_eq!(ledger.requests[0].observations.len(), 2);
        assert_eq!(
            ledger.requests[0].terminal,
            Some(ModelRequestTerminal::Completed)
        );
        assert_eq!(ledger.requests[0].settled_tokens, None);
        assert_eq!(ledger.requests[0].charged_tokens, Some(1000));
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 1000);
        assert!(ledger.usage_unknown);
        assert!(!first_context.unknown.load(Ordering::Acquire));

        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        let mut message = AssistantMessage::new(&request.model);
        message.usage = Usage {
            input: 1001,
            total_tokens: 1001,
            ..Default::default()
        };
        message.usage_status = UsageStatus::Reported;
        message.stop_reason = StopReason::Stop;
        let done = AssistantEvent::Done { message };
        guard.observe(&done).unwrap();
        guard.observe(&done).unwrap();
        assert!(!guard.recording_failed, "excess usage must not abort");
        guard
            .finish(ModelRequestTerminal::Completed, Some(1001))
            .unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(
            ledger.requests[0].terminal,
            Some(ModelRequestTerminal::Completed)
        );
        assert_eq!(ledger.requests[0].settled_tokens, Some(1001));
        assert_eq!(ledger.requests[0].charged_tokens, Some(1001));
        assert_eq!(ledger.settled_tokens, 1001);
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 0);
        assert_eq!(ledger.remaining_tokens, Some(0));
        assert!(!ledger.usage_unknown);
    }

    #[test]
    fn stale_lease_drop_preserves_the_original_reservation_without_tool_unknown() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let mut guard = request_guard(&context, &mut request);
        let id = guard.id.clone();
        guard.start().unwrap();
        runtime.store().recover(&context.lease.session_id).unwrap();
        let recovered = runtime.store().snapshot(&context.lease.session_id).unwrap();
        drop(guard);
        assert!(crate::lock(&context.model_recording_error).is_some());
        assert!(!context.unknown.load(Ordering::Acquire));
        assert_eq!(
            runtime.store().snapshot(&context.lease.session_id).unwrap(),
            recovered
        );
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(ledger.requests[0].identity.request_id, id);
        assert_eq!(ledger.requests[0].terminal, None);
        assert!(ledger.usage_unknown);
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 1000);
        assert_eq!(ledger.remaining_tokens, Some(0));
        // The effective cap is the trusted configured value. Reopen with the
        // same allocation to compare the durable ledger itself.
        assert_eq!(
            reopen_ledger(temp.path(), &context.lease.session_id),
            ledger
        );
    }
    #[test]
    fn committed_peer_cancel_before_started_releases_only_its_unused_hold() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let peer = reopen_runtime(temp.path(), &request.model, 1000);
        let mut guard = request_guard(&context, &mut request);
        assert!(!context.cancel.is_cancelled());
        assert!(
            peer.cancel(&peer.task(&context.task.id).unwrap().cancel_target())
                .unwrap()
        );
        assert!(peer.task(&context.task.id).unwrap().cancel_requested);
        assert!(!context.cancel.is_cancelled());
        assert!(
            matches!(guard.start(), Err(RuntimeError::Cancelled)),
            "persistent cancel must prevent Started even while the owner token is false"
        );
        assert!(!guard.started);
        guard.release_cancelled_before_dispatch().unwrap();
        assert!(guard.finished);
        drop(guard);
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        let record = &ledger.requests[0];
        assert_eq!(record.started_cursor, None);
        assert_eq!(
            record.terminal,
            Some(ModelRequestTerminal::CancelledBeforeDispatch)
        );
        assert_eq!(
            record.settled_tokens,
            Some(0),
            "a request that never crossed the dispatch marker consumed no tokens"
        );
        assert_eq!(record.outstanding_reservation_tokens, 0);
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.settled_tokens, 0);
        assert_eq!(
            ledger.remaining_tokens,
            Some(1000),
            "the same lineage can admit its next model request"
        );
        assert!(!ledger.usage_unknown);
        assert!(!context.unknown.load(Ordering::Acquire));
        assert_eq!(
            reopen_ledger(temp.path(), &context.lease.session_id),
            ledger,
            "the release must survive reopening the durable ledger"
        );
    }

    #[test]
    fn abandoned_reservation_is_charged_once_and_released() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, request) = context(temp.path());
        // Simulate a crash after the durable reservation and before any
        // terminal. The dead owner is no longer live, so the projection charges
        // the bounded reservation once instead of holding it forever.
        let identity = request_identity(&context, &request, uuid::Uuid::new_v4().to_string());
        append(
            &context.inner,
            &context.lease,
            &Entry::Reserved {
                identity,
                tokens: 1000,
                token_limit: Some(1000),
                input_token_bound: 984,
                output_max_tokens: Some(16),
            },
        )
        .unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(ledger.requests[0].started_cursor, None);
        assert_eq!(ledger.requests[0].terminal, None);
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 1000);
        assert_eq!(ledger.remaining_tokens, Some(0));
        assert!(ledger.usage_unknown);
        assert_eq!(
            reopen_ledger(temp.path(), &context.lease.session_id),
            ledger
        );
    }

    #[test]
    fn release_is_refused_after_the_dispatch_marker() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        assert!(matches!(
            guard.release_cancelled_before_dispatch(),
            Err(RuntimeError::Worker(_))
        ));
        assert!(guard.started && !guard.finished);
        guard.finish(ModelRequestTerminal::Cancelled, None).unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 1000);
        assert_eq!(
            ledger.requests[0].terminal,
            Some(ModelRequestTerminal::Cancelled)
        );
        assert!(ledger.usage_unknown);
    }

    #[test]
    fn recorded_dispatch_marker_rejects_a_pre_dispatch_release_event() {
        let temp = tempfile::tempdir().unwrap();
        let (_runtime, context, request) = context(temp.path());
        let id = uuid::Uuid::new_v4().to_string();
        let identity = request_identity(&context, &request, id.clone());
        let reservation = append(
            &context.inner,
            &context.lease,
            &Entry::Reserved {
                identity,
                tokens: 1000,
                token_limit: Some(1000),
                input_token_bound: 984,
                output_max_tokens: Some(16),
            },
        )
        .unwrap();
        let started = append(
            &context.inner,
            &context.lease,
            &Entry::Started {
                request_id: id.clone(),
                reservation_cursor: reservation,
                previous_cursor: reservation,
            },
        )
        .unwrap();
        append(
            &context.inner,
            &context.lease,
            &Entry::Finished {
                request_id: id,
                reservation_cursor: reservation,
                previous_cursor: started,
                terminal: ModelRequestTerminal::CancelledBeforeDispatch,
                settled_tokens: Some(0),
                charged_tokens: Some(0),
                last_received: None,
            },
        )
        .unwrap();
        let store = SessionStore::open(temp.path().join("session.db")).unwrap();
        assert!(
            read(
                &store,
                &context.lease.session_id,
                Some(1000),
                &BTreeMap::new()
            )
            .is_err(),
            "a request with a durable Started marker must never release as pre-dispatch"
        );
    }

    #[test]
    fn trusted_configuration_increase_raises_the_same_session_limit_after_settlement() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let session = context.lease.session_id.clone();
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        let mut message = AssistantMessage::new(&request.model);
        message.usage = Usage {
            input: 4,
            output: 4,
            total_tokens: 8,
            ..Default::default()
        };
        message.usage_status = UsageStatus::Reported;
        message.stop_reason = StopReason::Stop;
        guard.observe(&AssistantEvent::Done { message }).unwrap();
        guard
            .finish(ModelRequestTerminal::Completed, Some(8))
            .unwrap();
        drop(guard);
        let lower = runtime.model_requests(&session).unwrap();
        assert_eq!(lower.token_limit, Some(1000));
        assert_eq!(lower.settled_tokens, 8);
        assert_eq!(lower.remaining_tokens, Some(992));
        assert_eq!(lower.requests[0].token_limit, Some(1000));
        drop(runtime);
        // A trusted host explicitly allocates a larger budget before reopening
        // the original session tree. Consumption and the original record facts
        // stay intact; only the effective cap is raised.
        let raised = reopen_runtime(temp.path(), &request.model, 2000);
        let ledger = raised.model_requests(&session).unwrap();
        assert_eq!(ledger.token_limit, Some(2000));
        assert_eq!(ledger.settled_tokens, 8);
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.remaining_tokens, Some(1992));
        assert!(!ledger.usage_unknown);
        assert_eq!(ledger.requests, lower.requests);
        assert_eq!(ledger.requests[0].token_limit, Some(1000));
    }

    #[test]
    fn long_model_identity_is_preserved_by_admission() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        request.model.id = "route/".repeat(100);
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        guard.finish(ModelRequestTerminal::Failed, None).unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(ledger.requests[0].identity.model, request.model.id);
    }

    #[test]
    fn replay_accepts_histories_beyond_old_request_observation_and_event_counts() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, request) = context(temp.path());
        let identity = request_identity(&context, &request, "long-request".into());
        let reserved = Entry::Reserved {
            identity: identity.clone(),
            tokens: 0,
            token_limit: None,
            input_token_bound: 1,
            output_max_tokens: None,
        };
        let cursor = append(&context.inner, &context.lease, &reserved).unwrap();
        let mut event = runtime
            .store()
            .events(&context.lease.session_id, cursor - 1, 1)
            .unwrap()
            .pop()
            .unwrap();
        let mut records = BTreeMap::new();
        apply(&mut records, &event, reserved).unwrap();
        let reservation_cursor = event.cursor;
        event.cursor += 1;
        apply(
            &mut records,
            &event,
            Entry::Started {
                request_id: identity.request_id.clone(),
                reservation_cursor,
                previous_cursor: reservation_cursor,
            },
        )
        .unwrap();
        let observed = message_observation("usage_update", &AssistantMessage::new(&request.model));
        for _ in 0..262_145 {
            let previous_cursor = event.cursor;
            event.cursor += 1;
            apply(
                &mut records,
                &event,
                Entry::Observed {
                    request_id: identity.request_id.clone(),
                    reservation_cursor,
                    previous_cursor,
                    observation: observed.clone(),
                },
            )
            .unwrap();
        }
        assert_eq!(records[&identity.request_id].observations.len(), 262_145);
        for index in 0..4096 {
            event.cursor += 1;
            let mut identity = identity.clone();
            identity.request_id = format!("other-request-{index}");
            apply(
                &mut records,
                &event,
                Entry::Reserved {
                    identity,
                    tokens: 0,
                    token_limit: None,
                    input_token_bound: 1,
                    output_max_tokens: None,
                },
            )
            .unwrap();
        }
        assert_eq!(records.len(), 4097);
    }

    #[test]
    fn append_preserves_changed_usage_and_terminal_without_rescanning_the_ledger() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        let mut message = AssistantMessage::new(&request.model);
        message.usage = Usage {
            input: 4,
            output: 4,
            total_tokens: 8,
            ..Default::default()
        };
        message.usage_status = UsageStatus::Reported;
        guard
            .observe(&AssistantEvent::usage_update(&message))
            .unwrap();
        guard
            .observe(&AssistantEvent::usage_update(&message))
            .unwrap();
        message.usage.output = 5;
        message.usage.total_tokens = 9;
        message.stop_reason = StopReason::Stop;
        guard.observe(&AssistantEvent::Done { message }).unwrap();
        guard
            .finish(ModelRequestTerminal::Completed, Some(9))
            .unwrap();
        drop(guard);
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(
            ledger.requests[0]
                .observations
                .iter()
                .map(|entry| entry.observation.usage.total_tokens)
                .collect::<Vec<_>>(),
            [8, 9]
        );
        assert_eq!(
            ledger.requests[0].terminal,
            Some(ModelRequestTerminal::Completed)
        );
        assert_eq!(ledger.settled_tokens, 9);
        let mut next = request_guard(&context, &mut request);
        next.start().unwrap();
        next.finish(ModelRequestTerminal::Failed, None).unwrap();
    }

    #[test]
    fn an_existing_tool_unknown_survives_a_model_recording_error() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        let mut guard = request_guard(&context, &mut request);
        guard.start().unwrap();
        context.unknown.store(true, Ordering::Release);
        let before = runtime.store().snapshot(&context.lease.session_id).unwrap();
        let db = rusqlite::Connection::open(temp.path().join("session.db")).unwrap();
        db.execute_batch("CREATE TRIGGER model_unknown_failure BEFORE INSERT ON core_events WHEN json_extract(NEW.record,'$.event.kind')='model_request' AND json_extract(NEW.record,'$.event.data.record') IN ('observed','finished') BEGIN SELECT RAISE(ABORT,'existing unknown fixture'); END;").unwrap();
        let event = AssistantEvent::Done {
            message: AssistantMessage::new(&request.model),
        };
        assert!(guard.observe(&event).is_err());
        context.model_recording_failed();
        assert!(
            guard
                .finish(ModelRequestTerminal::RecordingFailed, None)
                .is_err()
        );
        drop(guard);
        assert!(context.unknown.load(Ordering::Acquire));
        assert!(crate::lock(&context.model_recording_error).is_some());
        assert_eq!(
            runtime.store().snapshot(&context.lease.session_id).unwrap(),
            before
        );
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 1000);
        assert_eq!(ledger.remaining_tokens, Some(0));
        assert!(ledger.usage_unknown);
    }

    #[tokio::test]
    async fn already_cancelled_stream_does_not_dispatch_or_leave_a_reservation() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, request) = context(temp.path());
        let cancel = CancellationToken::new();
        cancel.cancel();
        let provider = AccountedProvider::new(context.clone());
        let events = provider.stream(request, cancel).collect::<Vec<_>>().await;
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], AssistantEvent::Error { .. }));
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert!(ledger.requests.is_empty());
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.remaining_tokens, Some(1000));
        assert!(!ledger.usage_unknown);
        assert_eq!(
            reopen_ledger(temp.path(), &context.lease.session_id),
            ledger
        );
    }

    #[tokio::test]
    async fn provider_refusal_during_budget_wait_prevents_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, request) = context(temp.path());
        let capacity = Arc::new(ProviderCapacity::default());
        let in_flight = capacity.try_start().unwrap();
        let budget_lock = context.inner.budget_lock(&context.lease.session_id);
        let budget_hold = budget_lock.lock().await;
        let cancel = CancellationToken::new();
        let mut stream = accounted_request(
            context.clone(),
            request,
            cancel.clone(),
            1,
            Some(capacity.clone()),
            None,
        );
        let mut next = stream.next();
        assert!(futures::poll!(&mut next).is_pending());

        // A different request can report a refusal while this one waits for
        // the budget lock. Keep the recovery request open while releasing it.
        in_flight.defer_until(tokio::time::Instant::now());
        let _probe = capacity.try_start().unwrap();
        drop(budget_hold);
        assert!(matches!(
            next.await,
            Some(AssistantEvent::Snapshot { message }) if message.stop_reason == StopReason::Pending
        ));
        assert!(!runtime.task(&context.task.id).unwrap().holds_slot);
        assert!(
            runtime
                .model_requests(&context.lease.session_id)
                .unwrap()
                .requests
                .is_empty()
        );
        cancel.cancel();
        assert!(matches!(
            stream.next().await,
            Some(AssistantEvent::Error { message }) if message.stop_reason == StopReason::Aborted
        ));
    }

    #[tokio::test]
    async fn retained_error_stream_has_a_recorded_terminal_before_yield() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, request) = context(temp.path());
        let connection = rusqlite::Connection::open(temp.path().join("session.db")).unwrap();
        connection.execute_batch("CREATE TRIGGER model_start_fixture BEFORE INSERT ON core_events WHEN json_extract(NEW.record,'$.event.type')='host' AND json_extract(NEW.record,'$.event.kind')='model_request' AND json_extract(NEW.record,'$.event.data.record')='started' BEGIN SELECT RAISE(ABORT,'start recording fixture'); END;").unwrap();
        let capacity = Arc::new(ProviderCapacity::default());
        capacity
            .try_start()
            .unwrap()
            .defer_until(tokio::time::Instant::now());
        let mut stream = accounted_request(
            context.clone(),
            request,
            CancellationToken::new(),
            1,
            Some(capacity.clone()),
            None,
        );
        assert!(matches!(
            stream.next().await,
            Some(AssistantEvent::Error { message }) if message.retry_after_ms.is_none()
        ));
        assert!(capacity.try_start().is_some());
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(
            ledger.requests[0].terminal,
            Some(ModelRequestTerminal::RecordingFailed)
        );
        assert!(ledger.requests[0].terminal_cursor.is_some());
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 1000);
        assert!(ledger.usage_unknown);
        assert!(!context.unknown.load(Ordering::Acquire));
        drop(stream);
        assert_eq!(
            runtime.model_requests(&context.lease.session_id).unwrap(),
            ledger
        );
    }

    #[test]
    fn unlimited_ledger_does_not_charge_or_block_after_a_dispatched_cancellation() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context_with_limit(temp.path(), None);
        let mut guard = request_guard(&context, &mut request);
        assert_eq!(request.options.max_tokens, None);
        guard.start().unwrap();
        let mut message = AssistantMessage::new(&request.model);
        message.usage = Usage {
            input: 4,
            output: 4,
            total_tokens: 8,
            ..Default::default()
        };
        message.usage_status = UsageStatus::Reported;
        message.stop_reason = StopReason::Stop;
        guard.observe(&AssistantEvent::Done { message }).unwrap();
        guard.finish(ModelRequestTerminal::Cancelled, None).unwrap();
        let first = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(first.token_limit, None);
        assert_eq!(first.remaining_tokens, None);
        assert_eq!(first.reserved_tokens, 0);
        assert_eq!(first.charged_unknown_tokens, 0);
        assert_eq!(first.settled_tokens, 0);
        assert!(first.usage_unknown);
        assert_eq!(
            first.requests[0].terminal,
            Some(ModelRequestTerminal::Cancelled)
        );
        assert_eq!(first.requests[0].settled_tokens, None);
        assert_eq!(first.requests[0].charged_tokens, None);
        // Without a configured limit a cancelled request with unknown usage is
        // recorded but never blocks the next request.
        let mut second = request_guard(&context, &mut request);
        second.start().unwrap();
        second
            .finish(ModelRequestTerminal::Cancelled, None)
            .unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(ledger.requests.len(), 2);
        assert!(ledger.requests.iter().all(|record| {
            record.terminal == Some(ModelRequestTerminal::Cancelled)
                && record.settled_tokens.is_none()
                && record.charged_tokens.is_none()
        }));
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 0);
        assert_eq!(ledger.settled_tokens, 0);
        assert!(ledger.usage_unknown);
    }

    #[test]
    fn unknown_usage_charges_the_bounded_reservation_and_releases_the_hold() {
        const LIMIT: u64 = 1_000_000;
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context_with_limit(temp.path(), Some(LIMIT));
        request.options.max_tokens = Some(16);
        let mut guard = request_guard(&context, &mut request);
        let reserved = runtime
            .model_requests(&context.lease.session_id)
            .unwrap()
            .requests[0]
            .reservation_tokens;
        assert!(reserved > 0 && reserved < LIMIT);
        assert_eq!(request.options.max_tokens, Some(16));
        guard.start().unwrap();
        guard.finish(ModelRequestTerminal::Cancelled, None).unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        let record = &ledger.requests[0];
        assert_eq!(
            record.input_token_bound.unwrap().saturating_add(16),
            reserved
        );
        assert_eq!(record.output_max_tokens, Some(16));
        assert_eq!(record.settled_tokens, None);
        assert_eq!(record.charged_tokens, Some(reserved));
        assert_eq!(record.outstanding_reservation_tokens, 0);
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, reserved);
        assert_eq!(ledger.remaining_tokens, Some(LIMIT - reserved));
        assert!(ledger.usage_unknown);
        // `used < limit`, so the next request is still admitted. Its own
        // reservation consumes exactly the remaining amount.
        request.options.max_tokens = None;
        let mut second = request_guard(&context, &mut request);
        second.start().unwrap();
        second
            .finish(ModelRequestTerminal::Cancelled, None)
            .unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(ledger.requests.len(), 2);
        assert_eq!(ledger.charged_unknown_tokens, LIMIT);
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.remaining_tokens, Some(0));
        // Once `used >= limit` the next admission is rejected and records the
        // rejection without a provider reservation.
        let mut third_request = request;
        let error = match RequestGuard::reserve_test(
            context.clone(),
            &mut third_request,
            uuid::Uuid::new_v4().to_string(),
            3,
        ) {
            Ok(_) => panic!("the configured limit must refuse this request"),
            Err(error) => error,
        };
        assert!(matches!(error, RuntimeError::Budget(_)));
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(ledger.requests.len(), 3);
        assert_eq!(
            ledger.requests[2].terminal,
            Some(ModelRequestTerminal::Rejected)
        );
        assert_eq!(
            ledger.requests[2].rejection.as_deref(),
            Some("model_token_budget_exhausted")
        );
        assert_eq!(ledger.remaining_tokens, Some(0));
    }

    #[test]
    fn reported_usage_above_the_reservation_settles_the_actual_amount() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, context, mut request) = context(temp.path());
        request.options.max_tokens = Some(16);
        let mut guard = request_guard(&context, &mut request);
        let reserved = runtime
            .model_requests(&context.lease.session_id)
            .unwrap()
            .requests[0]
            .reservation_tokens;
        assert!(reserved < 1001);
        guard.start().unwrap();
        let mut message = AssistantMessage::new(&request.model);
        message.usage = Usage {
            input: 1001,
            total_tokens: 1001,
            ..Default::default()
        };
        message.usage_status = UsageStatus::Reported;
        message.stop_reason = StopReason::Stop;
        guard.observe(&AssistantEvent::Done { message }).unwrap();
        assert!(!guard.recording_failed);
        guard
            .finish(ModelRequestTerminal::Completed, Some(1001))
            .unwrap();
        let ledger = runtime.model_requests(&context.lease.session_id).unwrap();
        assert_eq!(
            ledger.requests[0].terminal,
            Some(ModelRequestTerminal::Completed)
        );
        assert_eq!(ledger.requests[0].settled_tokens, Some(1001));
        assert_eq!(ledger.requests[0].charged_tokens, Some(1001));
        assert_eq!(ledger.settled_tokens, 1001);
        assert_eq!(ledger.reserved_tokens, 0);
        assert_eq!(ledger.charged_unknown_tokens, 0);
        assert_eq!(ledger.remaining_tokens, Some(0));
        assert!(!ledger.usage_unknown);
    }
}
