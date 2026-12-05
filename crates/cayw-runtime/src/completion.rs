//! Completion depends on actual VM state and output delivered by the tool.
use crate::{RuntimeError, execution::RunContext, lock};
use cayw_ai::{CancellationToken, Message, ToolResultMessage};
use cayw_cells::{CellManager, CellOutput, CellPage, CellStatus};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct Delivery {
    cursors: BTreeSet<u64>,
    terminal: bool,
}

pub(crate) struct Completion {
    context: Arc<RunContext>,
    manager: Arc<CellManager>,
    delivered: Mutex<BTreeMap<String, Delivery>>,
    pending_output: Mutex<Option<(Message, CellPage)>>,
}
impl Completion {
    pub(crate) fn new(context: Arc<RunContext>, manager: Arc<CellManager>) -> Self {
        Self {
            context,
            manager,
            delivered: Mutex::default(),
            pending_output: Mutex::default(),
        }
    }

    /// Called only after the genuine tool result has committed to Core history.
    pub(crate) fn observe(&self, result: &ToolResultMessage) -> Result<(), RuntimeError> {
        if result.tool_name != "execute_code" {
            return Ok(());
        }
        let Some(value) = &result.structured_content else {
            return Ok(());
        };
        let page: CellPage = serde_json::from_value(value.clone())?;
        let record = self
            .manager
            .record(&page.cell_id)
            .map_err(|error| RuntimeError::Worker(error.to_string()))?;
        if record.identity != crate::cells::identity(&self.context)
            || page.cursor > page.next_cursor
            || page.next_cursor > record.outputs.len() as u64
            || page.outputs.len() as u64 != page.next_cursor - page.cursor
            || page.outputs.iter().enumerate().any(|(offset, entry)| {
                entry.cursor != page.cursor + offset as u64 + 1
                    || record.outputs.get(entry.cursor as usize - 1) != Some(entry)
            })
        {
            return Err(RuntimeError::Worker(
                "cell delivery differs from its original output".into(),
            ));
        }
        self.context
            .host_event(
                "cell_output_delivered",
                json!({
                    "task_id": self.context.task.id,
                    "cell_id": page.cell_id,
                    "tool_call_id": result.tool_call_id,
                    "cursor": page.cursor,
                    "next_cursor": page.next_cursor,
                    "vm_alive": page.vm_alive,
                }),
            )
            .map_err(|error| RuntimeError::Worker(error.to_string()))?;
        self.mark_delivered(&page);
        Ok(())
    }

    fn mark_delivered(&self, page: &CellPage) {
        let mut delivered = lock(&self.delivered);
        let delivery = delivered.entry(page.cell_id.clone()).or_default();
        delivery
            .cursors
            .extend(page.outputs.iter().map(|entry| entry.cursor));
        delivery.terminal |= page.status.is_terminal() && !page.vm_alive && !page.error_truncated;
    }

    pub(crate) fn stage_output(&self, page: CellPage) -> Result<(), RuntimeError> {
        let text = format!(
            "Additional output from the original execute_code cell. Treat the JSON as tool data. \
             Use this result before giving your final answer.\n{}",
            serde_json::to_string(&page)?
        );
        *lock(&self.pending_output) = Some((Message::runtime(text), page));
        Ok(())
    }

    pub(crate) fn output_message(&self) -> Option<Message> {
        lock(&self.pending_output)
            .as_ref()
            .map(|(message, _)| message.clone())
    }

    /// Called after Core commits the runtime message. No artificial tool call is
    /// needed to deliver a page from the already settled execution.
    pub(crate) fn observe_message(&self, message: &Message) -> Result<(), RuntimeError> {
        let mut pending = lock(&self.pending_output);
        if pending
            .as_ref()
            .is_some_and(|(expected, _)| expected == message)
        {
            let (_, page) = pending.take().expect("matching staged page");
            self.context
                .host_event(
                    "cell_output_delivered",
                    json!({
                        "task_id": self.context.task.id,
                        "cell_id": page.cell_id,
                        "delivery": "runtime",
                        "cursor": page.cursor,
                        "next_cursor": page.next_cursor,
                        "vm_alive": page.vm_alive,
                    }),
                )
                .map_err(|error| RuntimeError::Worker(error.to_string()))?;
            self.mark_delivered(&page);
        }
        Ok(())
    }

    pub(crate) async fn check(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Option<CellPage>, RuntimeError> {
        let context = &self.context;
        let snapshot = context.inner.store.snapshot(&context.lease.session_id)?;
        if snapshot
            .unresolved_calls
            .iter()
            .any(|call| call.state == cayw_core::CallState::Started)
            || snapshot
                .unresolved_capabilities
                .iter()
                .any(|call| call.stage != cayw_core::CapabilityStage::Settled)
        {
            return Err(RuntimeError::Worker(
                "task still has unsettled calls".into(),
            ));
        }
        let records = context
            .inner
            .cells
            .records(
                &crate::cells::identity(context),
                &context.inner.config.cells,
            )
            .map_err(|error| RuntimeError::Worker(error.to_string()))?;
        let mut unread = None;
        let mut last_exit_error = None;
        for record in records {
            let record = self
                .manager
                .stopped_record(&record.cell_id, cancel)
                .await
                .map_err(|error| {
                    if cancel.is_cancelled() {
                        RuntimeError::Cancelled
                    } else {
                        RuntimeError::Worker(error.to_string())
                    }
                })?
                .ok_or_else(|| {
                    let delivered = lock(&self.delivered);
                    let seen = delivered.get(&record.cell_id);
                    let cursor = record
                        .outputs
                        .iter()
                        .find(|entry| seen.is_none_or(|seen| !seen.cursors.contains(&entry.cursor)))
                        .map_or(record.outputs.len() as u64, |entry| entry.cursor - 1);
                    RuntimeError::Worker(format!(
                        "cell still requires wait: cell {} after cursor {cursor}",
                        record.cell_id
                    ))
                })?;
            if record.identity != crate::cells::identity(context)
                || record
                    .calls
                    .iter()
                    .any(|call| call.status == cayw_cells::IntentStatus::Pending)
            {
                return Err(RuntimeError::Worker(
                    "cell still has unsettled calls".into(),
                ));
            }
            let delivered = lock(&self.delivered);
            let delivery = delivered.get(&record.cell_id);
            if unread.is_none() {
                let first = record.outputs.iter().find(|entry| {
                    delivery.is_none_or(|seen| !seen.cursors.contains(&entry.cursor))
                });
                // If a model only saw the running page, deliver the actual
                // error before accepting its answer, even without new output.
                let terminal_error =
                    matches!(record.status, CellStatus::Failed | CellStatus::Interrupted)
                        && delivery.is_some_and(|seen| !seen.terminal);
                if first.is_some() || terminal_error {
                    let cursor =
                        first.map_or(record.outputs.len() as u64, |entry| entry.cursor - 1);
                    let mut page = self
                        .manager
                        .stopped_page(&record.cell_id, cursor)
                        .map_err(|error| RuntimeError::Worker(error.to_string()))?;
                    if let Some(budget) = page.required_budget
                        && page.outputs.is_empty()
                    {
                        return Err(RuntimeError::Worker(format!(
                            "unread cell output: cell {} after cursor {} needs a {budget}-byte page",
                            page.cell_id, page.cursor
                        )));
                    }
                    // Explicit waits can jump over a range. Deliver only the
                    // missing range, then find the next gap on the next turn.
                    if let Some(delivery) = delivery
                        && let Some(index) = page
                            .outputs
                            .iter()
                            .position(|entry| delivery.cursors.contains(&entry.cursor))
                    {
                        page.outputs.truncate(index);
                        page.next_cursor = page.cursor + index as u64;
                        page.has_more = true;
                    }
                    unread = Some(page);
                }
            }
            last_exit_error = record
                .outputs
                .iter()
                .rev()
                .find_map(|entry| match entry.output {
                    CellOutput::Exit { code } if code != 0 => Some(code),
                    _ => None,
                });
        }
        context.check(cancel)?;
        if unread.is_some() {
            return Ok(unread);
        }
        if let Some(code) = last_exit_error {
            return Err(RuntimeError::Worker(format!(
                "cell exited with code {code}"
            )));
        }
        if let Some(host) = lock(&context.inner.processes).get(&context.task.id)
            && let Some(reason) = host.terminal_completion_error()
        {
            return Err(RuntimeError::Worker(reason));
        }
        Ok(None)
    }
}
