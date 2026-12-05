//! Reads one real Runtime event log through the plugin collector.
//!
//! The model provider is never called. Large events are synthetic host records.

use cayw_ai::{
    AssistantEvent, AssistantMessage, AssistantStream, CancellationToken, Content, Message, Model,
    ModelRequest, Provider, StopReason, ToolCall, Usage, UsageStatus,
};
use cayw_runtime::{Runtime, RuntimeConfig};
use cayw_trace_debug::TraceStore;
use serde_json::json;
use std::{error::Error, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[allow(dead_code)]
#[path = "../src/main.rs"]
mod plugin;

struct NoRequests;
impl Provider for NoRequests {
    fn stream(&self, _: ModelRequest, _: CancellationToken) -> AssistantStream {
        panic!("this event read must not request a model")
    }
}

#[tokio::test]
async fn large_event_pages_are_read_without_skipping() -> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace)?;
    let runtime = Runtime::open(
        root.path().join("core.sqlite"),
        &workspace,
        Arc::new(NoRequests),
        Model::new("synthetic", "no-generation"),
        RuntimeConfig::default(),
    )?;
    let session = runtime.create(Some("large event page".into()))?.id;
    let mut cursor = runtime.events(&session, 0, 32)?.last().unwrap().cursor;
    for _ in 0..24 {
        cursor = runtime
            .store()
            .append_control_event(
                &session,
                cursor,
                None,
                "review-host",
                "review-page",
                json!({"text": "x".repeat(48 * 1024)}),
            )?
            .cursor;
    }
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let token = "issue31-observe-page-token-0123456789abcd";
    let cancel = tokio_util::sync::CancellationToken::new();
    let server = tokio::spawn(cayw_ipc::serve(
        listener,
        Arc::new(runtime),
        cayw_ipc::ServerConfig::new(token),
        cancel.clone(),
    ));
    let store = TraceStore::open(root.path().join("trace.json"))?;
    let collector = tokio::spawn(plugin::observe(
        store.clone(),
        address,
        token.into(),
        session.clone(),
        None,
        cancel.clone(),
    ));

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let saved = loop {
        let document = store.snapshot().unwrap();
        let after = document.sessions.get(&session).map(|capture| capture.after);
        if after == Some(cursor) {
            break document;
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "collector stopped at {after:?}: {:?}",
                document
                    .sessions
                    .get(&session)
                    .and_then(|capture| capture.error.clone())
            )
            .into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    assert_eq!(saved.events.len(), cursor as usize);
    assert_eq!(
        saved
            .events
            .iter()
            .map(|event| event.cursor)
            .collect::<Vec<_>>(),
        (1..=cursor).collect::<Vec<_>>()
    );
    assert!(saved.sessions[&session].error.is_none());
    assert_eq!(
        saved
            .events
            .iter()
            .filter(|event| matches!(
                &event.event,
                cayw_core::CoreEvent::Host { kind, .. } if kind == "review-page"
            ))
            .count(),
        24
    );

    cancel.cancel();
    collector.await??;
    server.await??;
    Ok(())
}

struct SubmitGraph(serde_json::Value);

impl Provider for SubmitGraph {
    fn stream(&self, request: ModelRequest, _: CancellationToken) -> AssistantStream {
        let mut message = AssistantMessage::new(&request.model);
        message.usage = Usage {
            input: 1,
            output: 1,
            total_tokens: 2,
            ..Default::default()
        };
        message.usage_status = UsageStatus::Reported;
        let arguments = match request.messages.last() {
            Some(Message::ToolResult(result)) => {
                assert!(!result.is_error, "{result:?}");
                let page: cayw_cells::CellPage =
                    serde_json::from_value(result.structured_content.clone().unwrap()).unwrap();
                (page.vm_alive || page.has_more).then(|| {
                    json!({
                        "action":"wait", "cell_id":page.cell_id, "cursor":page.next_cursor,
                    })
                })
            }
            _ => Some(json!({"action":"exec_graph","plan":self.0})),
        };
        if let Some(arguments) = arguments {
            message.stop_reason = StopReason::ToolUse;
            message.content.push(Content::ToolCall(ToolCall::new(
                format!("graph-{}", request.messages.len()),
                "execute_code",
                arguments,
            )));
        } else {
            message.stop_reason = StopReason::Stop;
            message.content.push(Content::text("Graph finished"));
        }
        Box::pin(futures::stream::iter([AssistantEvent::Done { message }]))
    }
}

#[tokio::test]
async fn a_submitted_plan_runs_as_exact_source_and_trace_observes_the_host_call() {
    let dir = TempDir::new().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("input.txt"), "entry input").unwrap();
    let plan = json!({
        "id":"graph", "label":"Read and report", "entry":"read",
        "nodes":[
            {"id":"read", "label":"Read", "module":"input", "implementation":"input.txt",
             "source":"return {output=cayw.call('fs.read',{path='input.txt'}),state=state}\n"},
            {"id":"report", "label":"Report", "module":"output", "implementation":"input.txt",
             "source":"return {output=input,state=state}"}
        ],
        "edges":[{"from":"read","to":"report"}], "input":{}, "context":[], "initial_state":null
    });
    let typed_plan = serde_json::from_value(plan.clone()).unwrap();
    let script = cayw_trace_debug::engine::script_for_plan(&typed_plan).unwrap();
    assert!(script.ends_with('\n'));
    let runtime = Runtime::open(
        dir.path().join("core.sqlite"),
        &workspace,
        Arc::new(SubmitGraph(plan)),
        Model::new("fixture", "submit-graph"),
        RuntimeConfig {
            permissions: vec![cayw_runtime::ScopedPermission::exact(
                "fs.read",
                json!({"path":"input.txt"}),
            )],
            ..Default::default()
        },
    )
    .unwrap();
    let session = runtime.create(None).unwrap().id;
    let view = runtime
        .prompt(&session, "run", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        runtime.tasks(&session).unwrap()[0].state,
        cayw_runtime::TaskState::Completed
    );
    let [execution] = view.executions.as_slice() else {
        panic!("expected one execution")
    };
    use sha2::{Digest, Sha256};
    assert_eq!(
        execution.source_hash,
        format!("sha256:{:x}", Sha256::digest(script.as_bytes()))
    );
    let trace =
        TraceStore::open_with_workspace(dir.path().join("trace.sqlite"), &workspace).unwrap();
    trace
        .ingest(&runtime.events(&session, 0, 1000).unwrap())
        .unwrap();
    let document = trace.snapshot().unwrap();
    let project = &document.projects[&execution.execution_id];
    assert!(project.trace_error.is_none(), "{:?}", project.trace_error);
    assert_eq!(project.revisions[0].plan, typed_plan);
    let observed = project.latest().unwrap();
    assert_eq!(observed.status, cayw_trace_debug::Status::Completed);
    assert_eq!(
        observed
            .steps
            .iter()
            .map(|step| step.node_id.as_str())
            .collect::<Vec<_>>(),
        ["read", "report"]
    );
    assert!(
        observed
            .steps
            .iter()
            .all(|step| step.status == cayw_trace_debug::Status::Completed)
    );
    assert!(project.calls.iter().any(|call| {
        call.name == "fs.read"
            && call.node_id.as_deref() == Some("read")
            && matches!(
                call.outcome,
                Some(cayw_core::CapabilityOutcome::Completed { .. })
            )
    }));
}
