//! Synthetic model replies; numeric validation, Luau, file writes and storage are real.
use cayw_ai::{
    AssistantEvent, AssistantMessage, AssistantStream, CancellationToken, Content, Message, Model,
    ModelRequest, Provider, StopReason, ToolCall, Usage, UsageStatus, content_text,
};
use cayw_core::{CoreEvent, SessionState};
use cayw_runtime::{Runtime, RuntimeConfig, ScopedPermission, TaskState};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct NumericArguments {
    turn: AtomicUsize,
    invalid_yield_time: Value,
}

impl Provider for NumericArguments {
    fn stream(&self, request: ModelRequest, _: CancellationToken) -> AssistantStream {
        let mut message = AssistantMessage::new(&request.model);
        message.usage = Usage {
            input: 4,
            output: 4,
            total_tokens: 8,
            ..Default::default()
        };
        message.usage_status = UsageStatus::Reported;
        let previous_result = || {
            request
                .messages
                .iter()
                .rev()
                .find_map(|message| match message {
                    Message::ToolResult(result) => Some(result),
                    _ => None,
                })
                .unwrap()
        };
        let turn = self.turn.fetch_add(1, Ordering::SeqCst);
        let (call_id, arguments) = match turn {
            0 | 1 => {
                let (id, yield_time_ms) = if turn == 0 {
                    ("invalid-launch", self.invalid_yield_time.clone())
                } else {
                    let rejected = previous_result();
                    assert_eq!(rejected.tool_call_id, "invalid-launch");
                    assert!(rejected.is_error);
                    assert!(
                        content_text(&rejected.content)
                            .contains("/yield_time_ms: expected an unsigned JSON integer")
                    );
                    ("launch", json!(30000))
                };
                (
                    id,
                    json!({
                        "action": "exec",
                        "script": "yield_control(); return cayw.call('fs.write', {path='numeric.txt', content='written'})",
                        "yield_time_ms": yield_time_ms,
                        "max_output_tokens": 8192
                    }),
                )
            }
            2 => {
                let previous = previous_result();
                assert!(!previous.is_error, "launch failed: {previous:?}");
                let page = previous.structured_content.as_ref().unwrap();
                assert_eq!(page["status"], "yielded");
                (
                    "resume",
                    json!({
                        "action": "wait", "cell_id": page["cell_id"], "cursor": 0,
                        "yield_time_ms": 30000, "max_output_tokens": 8192,
                        "continue_execution": true
                    }),
                )
            }
            3 => {
                let previous = previous_result();
                assert!(!previous.is_error, "wait failed: {previous:?}");
                assert_eq!(
                    previous.structured_content.as_ref().unwrap()["status"],
                    "completed"
                );
                message.stop_reason = StopReason::Stop;
                message.content.push(Content::text("written"));
                return Box::pin(futures::stream::iter([AssistantEvent::Done { message }]));
            }
            _ => panic!("the corrected arguments should finish without another repair turn"),
        };
        message.stop_reason = StopReason::ToolUse;
        message.content.push(Content::ToolCall(ToolCall::new(
            call_id,
            "execute_code",
            arguments,
        )));
        Box::pin(futures::stream::iter([AssistantEvent::Done { message }]))
    }
}

#[tokio::test]
async fn rejects_numeric_string_and_accepts_correction_in_the_same_task() {
    execute_and_wait(json!("30000.0")).await;
}

#[tokio::test]
async fn rejects_integral_float_and_accepts_correction_in_the_same_task() {
    execute_and_wait(json!(30000.0)).await;
}

async fn execute_and_wait(invalid_yield_time: Value) {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let provider = Arc::new(NumericArguments {
        turn: AtomicUsize::new(0),
        invalid_yield_time: invalid_yield_time.clone(),
    });
    let settings = RuntimeConfig {
        permissions: vec![ScopedPermission::exact(
            "fs.write",
            json!({"path":"numeric.txt","content":"written"}),
        )],
        ..Default::default()
    };
    let open = || {
        Runtime::open(
            directory.path().join("session.db"),
            &workspace,
            provider.clone(),
            Model::new("fixture", "numeric-arguments"),
            settings.clone(),
        )
        .unwrap()
    };
    let runtime = open();
    let id = runtime.create(None).unwrap().id;
    let completed = runtime
        .prompt(&id, "resume the cell and write", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(completed.state, SessionState::Idle);
    assert!(completed.unresolved_calls.is_empty());
    assert!(completed.unresolved_capabilities.is_empty());
    let tasks = runtime.tasks(&id).unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].state, TaskState::Completed);
    assert_eq!(provider.turn.load(Ordering::SeqCst), 4);
    assert_eq!(
        std::fs::read_to_string(workspace.join("numeric.txt")).unwrap(),
        "written"
    );

    let original_arguments = |id: &str| {
        completed
            .messages
            .iter()
            .find_map(|message| match message {
                Message::Assistant(message) => message.content.iter().find_map(|part| match part {
                    Content::ToolCall(call) if call.id == id => Some(&call.arguments),
                    _ => None,
                }),
                _ => None,
            })
            .unwrap()
    };
    assert_eq!(
        original_arguments("invalid-launch")["yield_time_ms"],
        invalid_yield_time
    );
    assert_eq!(original_arguments("launch")["yield_time_ms"], json!(30000));
    let raw_wait = original_arguments("resume");
    assert_eq!(raw_wait["cursor"], json!(0));
    assert_eq!(raw_wait["max_output_tokens"], json!(8192));
    let events = runtime.events(&id, 0, 1000).unwrap();
    let launches = events
        .iter()
        .filter_map(|record| match &record.event {
            CoreEvent::ExecutionStarted { execution } => Some(execution.parent_call_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(launches, ["launch"]);
    let binding = events
        .iter()
        .find_map(|record| match &record.event {
            CoreEvent::ExecutionWaitRegistered { binding } => Some(binding),
            _ => None,
        })
        .unwrap();
    assert_eq!(&binding.arguments, raw_wait);
    assert_eq!(binding.call_id, "resume");
    drop(runtime);
    let reopened = open();
    assert_eq!(reopened.get(&id).unwrap(), completed);
    assert_eq!(provider.turn.load(Ordering::SeqCst), 4);
}
