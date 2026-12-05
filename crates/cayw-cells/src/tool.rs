use crate::*;
use async_trait::async_trait;
use cayw_agent::{AgentTool, ExecutionMode, ToolContext, ToolResult};
use cayw_ai::ToolDefinition;
use cayw_codemode::CapabilityStop;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

/// The single model-visible entry. Runtime must register this instead of
/// `cayw_codemode::CodeModeTool`; registering both is an integration error.
/// Session/task/attempt are fixed by the manager, never model-controlled.
pub struct CellTool {
    manager: Arc<CellManager>,
}
impl CellTool {
    pub fn new(manager: Arc<CellManager>) -> Self {
        Self { manager }
    }
    pub fn manager(&self) -> &Arc<CellManager> {
        &self.manager
    }
    fn default_yield_time_ms(&self) -> u64 {
        self.manager
            .limits()
            .max_yield_time
            // Without a host cap, use the full accepted wait range instead of
            // imposing a polling interval. Output, permission waits, explicit
            // yield_control, completion and cancellation still wake the caller.
            .map_or(u64::MAX, |max| {
                u64::try_from(max.as_millis()).unwrap_or(u64::MAX)
            })
    }
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Exec {
        script: String,
        #[serde(default)]
        yield_time_ms: Option<u64>,
        #[serde(default)]
        max_output_tokens: Option<usize>,
    },
    ExecGraph {
        plan: cayw_codemode::graph::GraphPlan,
        #[serde(default)]
        yield_time_ms: Option<u64>,
        #[serde(default)]
        max_output_tokens: Option<usize>,
    },
    Wait {
        cell_id: String,
        cursor: u64,
        #[serde(default)]
        yield_time_ms: Option<u64>,
        #[serde(default)]
        max_output_tokens: Option<usize>,
        #[serde(default = "continue_default")]
        continue_execution: bool,
    },
}
fn continue_default() -> bool {
    true
}
#[async_trait]
impl AgentTool for CellTool {
    fn definition(&self) -> ToolDefinition {
        let limits = self.manager.limits();
        let script = json!({"type":"string","minLength":1});
        let script_byte_note = match limits.script_bytes {
            Some(max) => format!(" The script is limited to {max} UTF-8 bytes."),
            None => String::new(),
        };
        let default_yield_ms = self.default_yield_time_ms();
        let mut yield_time_ms = json!({"type":"integer","minimum":0});
        if let Some(max) = limits.max_yield_time {
            yield_time_ms["maximum"] = json!(u64::try_from(max.as_millis()).unwrap_or(u64::MAX));
            yield_time_ms["default"] = json!(default_yield_ms);
        }
        let page = limits.default_page_tokens();
        let mut max_output_tokens = json!({"type":"integer","minimum":0,"default":page});
        if let Some(max) = limits.max_output_tokens {
            max_output_tokens["maximum"] = json!(max);
        }
        let omitted_wait = match limits.max_yield_time {
            Some(_) => format!("omitted yield_time_ms uses the host's {default_yield_ms} ms cap"),
            None => "omitted yield_time_ms waits for output, a pending permission, yield_control, completion or cancellation".into(),
        };
        let omitted_page =
            format!("{omitted_wait}; omitted max_output_tokens uses a {page}-byte page.");
        let node = json!({
            "type":"object", "additionalProperties":false,
            "properties":{
                "id":{"type":"string","description":"Unique node ID within this plan. Used by entry and edges."},
                "label":{"type":"string"},
                "module":{"type":"string","description":"Name of the module this node belongs to."},
                "implementation":{"type":"string","description":"Implementation label (for example, luau) or workspace-relative source reference."},
                "source":{"type":"string","description":"Luau function body with input, state, params and context. Return {output=..., state=...} and optionally a nonempty branch string. Use cayw.null for JSON null. Call cayw.call inside this body for host operations that belong to this node."},
                "params":{"description":"Optional JSON value passed as the node's params argument."},
                "input_pointer":{"type":"string","description":"Optional JSON pointer relative to plan.input at the entry node or the preceding node's output at later nodes. Omit it or use an empty string to receive the whole value. For example, with plan.input={\"items\":[\"a\"]}, use /items to receive the list or /items/0 to receive its first item. A pointer that does not resolve fails the execution."}
            }, "required":["id","label","module","implementation","source"]
        });
        let edge = json!({
            "type":"object", "additionalProperties":false,
            "properties":{
                "from":{"type":"string","description":"Source node ID."},
                "to":{"type":"string","description":"Destination node ID."},
                "branch":{"type":["string","null"],"description":"Match the branch returned by the source node. Omit or use null for its default edge."}
            },
            "required":["from","to"]
        });
        let plan = json!({
            "type":"object", "additionalProperties":false,
            "description":"CAYW graph plan. All nodes must be reachable from entry and edges must be acyclic.",
            "properties":{
                "id":{"type":"string"},"label":{"type":"string"},
                "entry":{"type":"string","description":"ID of the first node."},
                "nodes":{"type":"array","items":node},"edges":{"type":"array","items":edge},
                "input":{"description":"Initial JSON value supplied to the entry node before input_pointer is applied."},
                "initial_state":{"description":"Initial JSON state. Each node's returned state is passed to the next node."},
                "context":{"description":"JSON context supplied to every node."}
            }, "required":["id","label","entry","nodes","edges","input","initial_state","context"]
        });
        ToolDefinition {
            name: "execute_code".into(),
            description: "Execute or wait for one bounded Luau cell. Arguments are a JSON object. cursor, yield_time_ms and max_output_tokens require unsigned JSON integers, not strings or floats. Example exec arguments: {\"action\":\"exec\",\"script\":\"return 1 + 1\"}. Use action=exec_graph with plan to compile and execute a graph in one cell. Both execution actions create a globally unique cell_id; wait reads incremental output after cursor without replay. yield_time_ms and max_output_tokens are optional: ".to_owned() + &omitted_page + " yield_time_ms returns early without cancelling the managed VM. wait resumes yield_control unless continue_execution=false. Use action=\"wait\" with the same cell_id and cursor=next_cursor to continue a live cell or read more while working. At final answer, Runtime checks the original execution and delivers unread terminal output; do not repeat a wait just to confirm an already stopped execution, and never replay exec to recover output. Helpers inside the Luau script: store(key,value,expected_version), load(key), text(string), image(mime,base64), audio(mime,base64), notify(message,completed,total), exit(code), yield_control(), toolDefinition(name), tool_search(query,limit). store(key,value,expected_version) requires all 3 arguments: expected_version is mandatory; pass 0 for a new key, or the version returned by load(key).version when updating an existing key. load(key) returns an object with version and value, or null if absent. ALL_TOOLS is a read-only array of tool names. toolDefinition and tool_search are Luau functions, not external tool names. Use return or cayw.emit(value) for JSON values, including tables. pcall/xpcall handle ordinary known errors; cancellation, exhausted budgets, unknown effects and exit still stop the cell. Pure computation coroutines and per-cell globals are available. Await host tools from the main script. print, io, os, package, require and math.tointeger are unavailable. Use ordinary Luau operators and bounded string/table/math/utf8 functions. Invoke host tools with cayw.call(name,args); each invocation is authorized. Do not register any other execute_code tool. max_output_tokens is a serialized UTF-8 BYTE budget, not provider token usage. A page too small for the next item returns the execution receipt and required_budget with unchanged cursor; receipt metadata may exceed the requested budget. Restart recovers durable records, never a Lua stack. No automatic replay." + &script_byte_note,
            parameters: json!({"type":"object","oneOf":[
                {"type":"object","properties":{"action":{"const":"exec"},"script":script,"yield_time_ms":yield_time_ms,"max_output_tokens":max_output_tokens},"required":["action","script"],"additionalProperties":false},
                {"type":"object","properties":{"action":{"const":"exec_graph"},"plan":plan,"yield_time_ms":yield_time_ms,"max_output_tokens":max_output_tokens},"required":["action","plan"],"additionalProperties":false},
                {"type":"object","properties":{"action":{"const":"wait"},"cell_id":{"type":"string","minLength":1,"maxLength":128},"cursor":{"type":"integer","minimum":0},"yield_time_ms":yield_time_ms,"max_output_tokens":max_output_tokens,"continue_execution":{"type":"boolean"}},"required":["action","cell_id","cursor"],"additionalProperties":false}
            ]}),
        }
    }
    fn prepare_arguments(&self, arguments: serde_json::Value) -> Result<serde_json::Value, String> {
        // JSON Schema accepts integral floats as integers; the wire format for
        // these fields is an unsigned JSON integer, not a coercion.
        for field in ["cursor", "yield_time_ms", "max_output_tokens"] {
            if let Some(value) = arguments.get(field)
                && !value.is_u64()
            {
                return Err(format!("/{field}: expected an unsigned JSON integer"));
            }
        }
        Ok(arguments)
    }
    fn execution_mode(&self) -> Option<ExecutionMode> {
        Some(ExecutionMode::Sequential)
    }
    fn shutdown_grace(&self) -> std::time::Duration {
        self.manager.shutdown_grace() + std::time::Duration::from_secs(2)
    }
    async fn execute(&self, context: ToolContext) -> Result<ToolResult, String> {
        let action = match serde_json::from_value::<Action>(context.arguments) {
            Ok(action) => action,
            Err(error) => return Ok(ToolResult::error(bounded_error(&error.to_string()))),
        };
        let yield_ms = |value: Option<u64>| value.unwrap_or_else(|| self.default_yield_time_ms());
        let output_tokens = |value: Option<usize>| {
            value.unwrap_or_else(|| self.manager.limits().default_page_tokens())
        };
        let exec = |script, yield_time_ms, max_output_tokens| {
            self.manager.exec(
                ExecRequest {
                    script,
                    yield_time_ms: yield_ms(yield_time_ms),
                    max_output_tokens: output_tokens(max_output_tokens),
                },
                &context.call_id,
                context.cancel.clone(),
            )
        };
        let page = match action {
            Action::Exec {
                script,
                yield_time_ms,
                max_output_tokens,
            } => exec(script, yield_time_ms, max_output_tokens).await,
            Action::ExecGraph {
                plan,
                yield_time_ms,
                max_output_tokens,
            } => {
                let script = match cayw_codemode::graph::script_for_plan(&plan) {
                    Ok(script) => script,
                    Err(error) => return Ok(ToolResult::error(bounded_error(&error.to_string()))),
                };
                exec(script, yield_time_ms, max_output_tokens).await
            }
            Action::Wait {
                cell_id,
                cursor,
                yield_time_ms,
                max_output_tokens,
                continue_execution,
            } => {
                self.manager
                    .wait(
                        WaitRequest {
                            cell_id,
                            cursor,
                            yield_time_ms: yield_ms(yield_time_ms),
                            max_output_tokens: output_tokens(max_output_tokens),
                            continue_execution,
                        },
                        context.cancel,
                    )
                    .await
            }
        };
        match page {
            Ok(page) => {
                let outcome_unknown = page.outcome_unknown;
                let terminate = outcome_unknown
                    || page.status == CellStatus::Cancelled
                    || page.stop.is_some_and(|stop| stop != CapabilityStop::Exited);
                let is_error = outcome_unknown
                    || matches!(
                        page.status,
                        CellStatus::Failed | CellStatus::Cancelled | CellStatus::Interrupted
                    );
                // Images/audio remain typed in structured_content. In particular
                // cayw-ai has no audio content variant; never pretend audio was
                // delivered to a provider as native audio.
                let structured = serde_json::to_value(&page).map_err(|e| e.to_string())?;
                let text = serde_json::to_string(&page).map_err(|e| e.to_string())?;
                let result = ToolResult {
                    is_error,
                    terminate,
                    outcome_unknown,
                    structured_content: Some(structured),
                    ..ToolResult::text(text)
                };
                Ok(result)
            }
            Err(error) => {
                let frozen = matches!(error, CellError::Frozen);
                Ok(ToolResult {
                    outcome_unknown: frozen,
                    terminate: frozen,
                    ..ToolResult::error(bounded_error(&error.to_string()))
                })
            }
        }
    }
}
