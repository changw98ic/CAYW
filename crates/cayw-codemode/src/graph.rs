//! Compile graph plans to the same bounded Luau used by ordinary cells.
use crate::{CapabilityError, CapabilityHost, CodeMode, Limits};
use async_trait::async_trait;
use cayw_ai::{CancellationToken, ToolDefinition};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct CompileError(String);

pub const TRACE_SCHEMA: &str = "cayw.trace.v1";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: String,
    pub label: String,
    pub module: String,
    pub source: String,
    #[serde(default)]
    pub params: Value,
    /// Optional JSON pointer into the incoming output; empty means the whole input.
    #[serde(default)]
    pub input_pointer: String,
    pub implementation: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphPlan {
    pub id: String,
    pub label: String,
    pub entry: String,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub input: Value,
    pub initial_state: Value,
    pub context: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeResult {
    pub output: Value,
    pub state: Value,
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NodeTrace {
    Manifest {
        plan: GraphPlan,
    },
    Started {
        node_id: String,
        input: Value,
        state_before: Value,
        #[serde(default)]
        context_before: Value,
        #[serde(default)]
        seed: Option<Value>,
    },
    Completed {
        node_id: String,
        result: NodeResult,
        elapsed_ms: f64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceEnvelope {
    pub schema: String,
    pub trace: NodeTrace,
}

const MAX_IDENTIFIER_BYTES: usize = 256;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

fn invalid(message: impl Into<String>) -> CompileError {
    CompileError(message.into())
}

struct NoHost;

#[async_trait]
impl CapabilityHost for NoHost {
    fn capabilities(&self) -> Vec<ToolDefinition> {
        Vec::new()
    }

    async fn call(
        &self,
        _: &str,
        _: Value,
        _: CancellationToken,
    ) -> Result<Value, CapabilityError> {
        Err(CapabilityError::new(
            "source validation never calls the Host",
        ))
    }
}

fn validate_node_source(source: &str) -> Result<(), CompileError> {
    let mode = CodeMode::new(Arc::new(NoHost), Limits::default())
        .map_err(|error| invalid(error.to_string()))?;
    mode.validate_source(source)
        .map_err(|error| invalid(error.to_string()))
}

fn node_api_script() -> String {
    format!(
        r#"local __node_api = (function()
  local runtime_api = cayw
  local api = {{call=runtime_api.call, null=runtime_api.null, array=runtime_api.array}}
  api.emit = function(value)
    if type(value) == "table" and value.schema == "{TRACE_SCHEMA}" then
      error("node output uses the reserved trace schema")
    end
    return runtime_api.emit(value)
  end
  return table.freeze(api)
end)()
local __node_globals = table.freeze({{cayw=__node_api}})
"#
    )
}

/// Structural checks that must pass before a plan is rendered or replayed.
pub fn validate_plan(plan: &GraphPlan) -> Result<(), CompileError> {
    if plan.id.is_empty() || plan.id.len() > MAX_IDENTIFIER_BYTES {
        return Err(invalid("plan id must contain 1..=256 bytes"));
    }
    if plan.nodes.is_empty() {
        return Err(invalid("plan must contain at least one node"));
    }
    check_json(&plan.input, "plan input")?;
    check_json(&plan.initial_state, "plan initial_state")?;
    check_json(&plan.context, "plan context")?;

    let mut by_id: BTreeMap<&str, &Node> = BTreeMap::new();
    for node in &plan.nodes {
        if node.id.is_empty() || node.id.len() > MAX_IDENTIFIER_BYTES {
            return Err(invalid("node id must contain 1..=256 bytes"));
        }
        if node.id.chars().any(|c| c.is_control()) {
            return Err(invalid(format!(
                "node id {:?} contains control characters",
                node.id
            )));
        }
        if by_id.insert(node.id.as_str(), node).is_some() {
            return Err(invalid(format!("duplicate node id {:?}", node.id)));
        }
        check_json(&node.params, &format!("params of node {:?}", node.id))?;
        validate_pointer(&node.input_pointer)
            .map_err(|error| invalid(format!("node {:?}: {error}", node.id)))?;
    }
    if !by_id.contains_key(plan.entry.as_str()) {
        return Err(invalid(format!(
            "entry {:?} does not name a node",
            plan.entry
        )));
    }

    let mut adjacency: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut seen_edges: BTreeSet<(String, Option<String>)> = BTreeSet::new();
    let mut default_edges: BTreeSet<String> = BTreeSet::new();
    for edge in &plan.edges {
        if !by_id.contains_key(edge.from.as_str()) {
            return Err(invalid(format!(
                "edge source {:?} does not name a node",
                edge.from
            )));
        }
        if !by_id.contains_key(edge.to.as_str()) {
            return Err(invalid(format!(
                "edge target {:?} does not name a node",
                edge.to
            )));
        }
        if edge.branch.as_deref() == Some("") {
            return Err(invalid(format!(
                "edge {:?} -> {:?} has an empty branch",
                edge.from, edge.to
            )));
        }
        let key = (edge.from.clone(), edge.branch.clone());
        if !seen_edges.insert(key) {
            return Err(invalid(format!(
                "node {:?} has duplicate edges for branch {:?}",
                edge.from, edge.branch
            )));
        }
        if edge.branch.is_none() && !default_edges.insert(edge.from.clone()) {
            return Err(invalid(format!(
                "node {:?} has more than one default edge",
                edge.from
            )));
        }
        adjacency
            .entry(edge.from.clone())
            .or_default()
            .push(edge.to.clone());
    }

    // Every node must be reachable from the entry and no edge may close a cycle.
    let mut reachable: BTreeSet<&str> = BTreeSet::new();
    let mut queue = VecDeque::from([plan.entry.as_str()]);
    while let Some(current) = queue.pop_front() {
        if !reachable.insert(current) {
            continue;
        }
        if let Some(next) = adjacency.get(current) {
            for target in next {
                queue.push_back(target.as_str());
            }
        }
    }
    if let Some(missing) = by_id.keys().find(|id| !reachable.contains(*id)) {
        return Err(invalid(format!(
            "node {missing:?} is unreachable from the entry"
        )));
    }
    let mut colors: BTreeMap<&str, u8> = BTreeMap::new();
    if let Some(node) = find_cycle(plan.entry.as_str(), &adjacency, &mut colors) {
        return Err(invalid(format!(
            "plan contains a cycle through node {node:?}"
        )));
    }
    Ok(())
}

fn find_cycle<'a>(
    node: &'a str,
    adjacency: &'a BTreeMap<String, Vec<String>>,
    colors: &mut BTreeMap<&'a str, u8>,
) -> Option<String> {
    match colors.get(node).copied().unwrap_or(0) {
        1 => return Some(node.to_owned()),
        2 => return None,
        _ => {}
    }
    colors.insert(node, 1);
    if let Some(targets) = adjacency.get(node) {
        for target in targets {
            if let Some(cycle) = find_cycle(target, adjacency, colors) {
                return Some(cycle);
            }
        }
    }
    colors.insert(node, 2);
    None
}

fn validate_pointer(pointer: &str) -> Result<(), String> {
    if pointer.is_empty() {
        return Ok(());
    }
    if !pointer.starts_with('/') {
        return Err("input_pointer must be empty or start with '/'".into());
    }
    for token in pointer[1..].split('/') {
        let bytes = token.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'~' {
                if index + 1 >= bytes.len() || !matches!(bytes[index + 1], b'0' | b'1') {
                    return Err("input_pointer contains an invalid '~' escape".into());
                }
                index += 2;
            } else {
                index += 1;
            }
        }
    }
    Ok(())
}

fn check_number(number: &serde_json::Number, label: &str) -> Result<(), CompileError> {
    if let Some(value) = number.as_i64() {
        if value.unsigned_abs() > MAX_SAFE_INTEGER {
            return Err(invalid(format!(
                "{label} contains an integer that Luau cannot represent exactly"
            )));
        }
    } else if let Some(value) = number.as_u64() {
        if value > MAX_SAFE_INTEGER {
            return Err(invalid(format!(
                "{label} contains an integer that Luau cannot represent exactly"
            )));
        }
    } else if number.as_f64().is_none_or(|value| !value.is_finite()) {
        return Err(invalid(format!("{label} contains a non-finite number")));
    }
    Ok(())
}

pub fn check_json(value: &Value, label: &str) -> Result<(), CompileError> {
    let mut stack = vec![value];
    while let Some(current) = stack.pop() {
        match current {
            Value::Number(number) => check_number(number, label)?,
            Value::Array(items) => {
                for item in items {
                    stack.push(item);
                }
            }
            Value::Object(fields) => {
                for item in fields.values() {
                    stack.push(item);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn push_luau_string(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            character if (character as u32) < 0x20 || character as u32 == 0x7f => {
                out.push_str(&format!("\\{:03}", character as u32));
            }
            character => out.push(character),
        }
    }
    out.push('"');
}

/// Renders a checked JSON value as a Luau expression. Strings are always quoted
/// literals; nothing is interpolated into surrounding source text.
fn luau_literal(value: &Value) -> Result<String, CompileError> {
    check_json(value, "injected value")?;
    let mut out = String::new();
    write_luau(&mut out, value);
    Ok(out)
}

fn write_luau(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("cayw.null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                out.push_str(&value.to_string());
            } else if let Some(value) = number.as_u64() {
                out.push_str(&value.to_string());
            } else if let Some(value) = number.as_f64() {
                let rendered = format!("{value:?}");
                out.push_str(&rendered);
                if !rendered.contains(['.', 'e', 'E']) {
                    out.push_str(".0");
                }
            } else {
                out.push('0');
            }
        }
        Value::String(text) => push_luau_string(out, text),
        Value::Array(items) => {
            out.push_str("cayw.array({");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_luau(out, item);
            }
            out.push_str("})");
        }
        Value::Object(fields) => {
            out.push('{');
            for (index, (key, item)) in fields.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push('[');
                push_luau_string(out, key);
                out.push_str("]=");
                write_luau(out, item);
            }
            out.push('}');
        }
    }
}

/// The complete Luau program for the real Runtime execution. Each `started`
/// trace records the incoming value *before* `input_pointer` mapping so a later
/// local run can re-map it after the pointer changes, plus a shared-table `seed`
/// so local recompute can restore context mutations and object identity without
/// re-executing upstream bodies.
pub fn script_for_plan(plan: &GraphPlan) -> Result<String, CompileError> {
    validate_plan(plan)?;
    script_for_plan_validated(plan)
}

pub fn script_for_plan_validated(plan: &GraphPlan) -> Result<String, CompileError> {
    script_from_validated(
        plan,
        &plan.entry,
        SeedSpec::Values {
            incoming: &plan.input,
            state: &plan.initial_state,
            context: &plan.context,
        },
        "complete graph execution",
    )
}

/// Local recompute script: starts at `start_node` with a captured shared seed.
/// Upstream node functions are not invoked. Callers must supply a seed for
/// non-entry starts; plain JSON Values are only used for entry-node edits.
pub fn script_for_local_recompute_validated(
    plan: &GraphPlan,
    start_node: &str,
    seed: SeedSpec<'_>,
) -> Result<String, CompileError> {
    if !plan.nodes.iter().any(|node| node.id == start_node) {
        return Err(invalid(format!(
            "local recompute start node {start_node:?} is not in the plan"
        )));
    }
    script_from_validated(plan, start_node, seed, "local recompute from edited node")
}

pub enum SeedSpec<'a> {
    /// Plain JSON snapshots (no shared identity). Only for entry-node edits,
    /// where there is no upstream shared-table identity to restore.
    Values {
        incoming: &'a Value,
        state: &'a Value,
        context: &'a Value,
    },
    /// Shared-table seed captured at the edited node's original start.
    Shared(&'a Value),
}

fn script_from_validated(
    plan: &GraphPlan,
    start_node: &str,
    seed: SeedSpec<'_>,
    banner: &str,
) -> Result<String, CompileError> {
    for node in &plan.nodes {
        validate_node_source(&node.source)?;
    }
    let manifest = serde_json::to_value(TraceEnvelope {
        schema: TRACE_SCHEMA.into(),
        trace: NodeTrace::Manifest { plan: plan.clone() },
    })
    .map_err(|error| invalid(format!("plan manifest cannot be encoded: {error}")))?;

    let mut script = String::new();
    script.push_str(&format!(
        "-- cayw-trace-debug: {banner}\n\
         -- The sandbox exposes no clock, so completed.elapsed_ms is 0 here;\n\
         -- the capture layer derives node duration from event timestamps.\n"
    ));
    // Compile node functions before declaring any runner locals. A node cannot
    // name or replace the runner's emitter, graph, validator or program counter.
    script.push_str("local __build_nodes = function(cayw, _G)\nreturn {\n");
    for node in &plan.nodes {
        script.push('[');
        push_luau_string(&mut script, &node.id);
        script.push_str("] = function(input, state, params, context)\n");
        script.push_str(&node.source);
        script.push_str("\nend,\n");
    }
    script.push_str("}\nend\n");
    script.push_str("cayw.emit(");
    script.push_str(&luau_literal(&manifest)?);
    script.push_str(")\n");

    script.push_str(
        "local function __resolve(root, pointer)\n\
         if pointer == \"\" then return root end\n\
         local current = root\n\
         local position = 2\n\
         local length = string.len(pointer)\n\
         while position <= length + 1 do\n\
           local slash = string.find(pointer, \"/\", position, true)\n\
           local segment\n\
           if slash == nil then\n\
             segment = string.sub(pointer, position)\n\
             position = length + 2\n\
           else\n\
             segment = string.sub(pointer, position, slash - 1)\n\
             position = slash + 1\n\
           end\n\
           segment = string.gsub(string.gsub(segment, \"~1\", \"/\"), \"~0\", \"~\")\n\
           if type(current) ~= \"table\" then error(\"input_pointer does not resolve\") end\n\
           local direct = current[segment]\n\
           if direct == nil and string.match(segment, \"^%d+$\") then\n\
             direct = current[tonumber(segment) + 1]\n\
           end\n\
           if direct == nil then error(\"input_pointer does not resolve\") end\n\
           current = direct\n\
         end\n\
         return current\n\
         end\n",
    );

    script.push_str(&node_api_script());
    // Seed encode/decode: preserve Luau table identity across JSON so local
    // recompute can skip upstream bodies without losing context mutations or
    // shared input/state/context references.
    script.push_str(
        "local function __is_array(value)\n\
         if type(value) ~= \"table\" then return false end\n\
         local ok, mt = pcall(getmetatable, value)\n\
         if not ok or mt == nil then return false end\n\
         local probe = cayw.array({})\n\
         local ok2, pmt = pcall(getmetatable, probe)\n\
         return ok2 and mt == pmt\n\
         end\n\
         local function __encode_seed(input, state, context)\n\
         local seen = {}\n\
         local tables = {}\n\
         local next_id = 0\n\
         local function walk(value)\n\
           if value == nil or value == cayw.null then return cayw.null end\n\
           local ty = type(value)\n\
           if ty ~= \"table\" then return value end\n\
           local existing = seen[value]\n\
           if existing ~= nil then return {[\"$ref\"] = existing} end\n\
           next_id = next_id + 1\n\
           local id = tostring(next_id)\n\
           seen[value] = id\n\
           if __is_array(value) then\n\
             local items = {}\n\
             for i, item in ipairs(value) do items[i] = walk(item) end\n\
             tables[id] = {[\"$array\"] = true, [\"$items\"] = cayw.array(items)}\n\
           else\n\
             local fields = {}\n\
             for key, item in pairs(value) do fields[key] = walk(item) end\n\
             tables[id] = fields\n\
           end\n\
           return {[\"$ref\"] = id}\n\
         end\n\
         return {tables = tables, roots = {input = walk(input), state = walk(state), context = walk(context)}}\n\
         end\n\
         local function __decode_seed(seed)\n\
         local tables = seed.tables\n\
         local cache = {}\n\
         local function resolve(node)\n\
           if node == nil or node == cayw.null then return cayw.null end\n\
           if type(node) ~= \"table\" then return node end\n\
           local ref = node[\"$ref\"]\n\
           if ref == nil then return node end\n\
           if cache[ref] ~= nil then return cache[ref] end\n\
           local enc = tables[ref]\n\
           if enc == nil then error(\"seed is missing table \" .. tostring(ref)) end\n\
           if enc[\"$array\"] == true then\n\
             local items = {}\n\
             cache[ref] = items\n\
             for i, item in ipairs(enc[\"$items\"]) do items[i] = resolve(item) end\n\
             return cayw.array(items)\n\
           end\n\
           local obj = {}\n\
           cache[ref] = obj\n\
           for key, item in pairs(enc) do obj[key] = resolve(item) end\n\
           return obj\n\
         end\n\
         return resolve(seed.roots.input), resolve(seed.roots.state), resolve(seed.roots.context)\n\
         end\n",
    );
    script.push_str(
        "local __nodes = __build_nodes(__node_api, __node_globals)\n__build_nodes = nil\n",
    );

    script.push_str("local __params = {\n");
    for node in &plan.nodes {
        script.push('[');
        push_luau_string(&mut script, &node.id);
        script.push_str("]=");
        script.push_str(&luau_literal(&node.params)?);
        script.push_str(",\n");
    }
    script.push_str("}\n");

    script.push_str("local __pointers = {\n");
    for node in &plan.nodes {
        if !node.input_pointer.is_empty() {
            script.push('[');
            push_luau_string(&mut script, &node.id);
            script.push_str("]=");
            push_luau_string(&mut script, &node.input_pointer);
            script.push_str(",\n");
        }
    }
    script.push_str("}\n");

    script.push_str("local __branches = {}\n");
    script.push_str("local __defaults = {}\n");
    script.push_str("local __outgoing = {}\n");
    for edge in &plan.edges {
        script.push_str("__outgoing[");
        push_luau_string(&mut script, &edge.from);
        script.push_str("]=true\n");
        match &edge.branch {
            Some(branch) => {
                script.push_str("__branches[");
                push_luau_string(&mut script, &edge.from);
                script.push_str("]=__branches[");
                push_luau_string(&mut script, &edge.from);
                script.push_str("] or {}\n__branches[");
                push_luau_string(&mut script, &edge.from);
                script.push_str("][");
                push_luau_string(&mut script, branch);
                script.push_str("]=");
                push_luau_string(&mut script, &edge.to);
                script.push('\n');
            }
            None => {
                script.push_str("__defaults[");
                push_luau_string(&mut script, &edge.from);
                script.push_str("]=");
                push_luau_string(&mut script, &edge.to);
                script.push('\n');
            }
        }
    }

    match seed {
        SeedSpec::Values {
            incoming,
            state,
            context,
        } => {
            script.push_str("local __incoming = ");
            script.push_str(&luau_literal(incoming)?);
            script.push_str("\nlocal __state = ");
            script.push_str(&luau_literal(state)?);
            script.push_str("\nlocal __context = ");
            script.push_str(&luau_literal(context)?);
            script.push('\n');
        }
        SeedSpec::Shared(seed_value) => {
            script.push_str("local __incoming, __state, __context = __decode_seed(");
            script.push_str(&luau_literal(seed_value)?);
            script.push_str(")\n");
        }
    }
    script.push_str("local __current = ");
    push_luau_string(&mut script, start_node);
    script.push('\n');

    script.push_str(
        "local __visited = {}\n\
         local __last = nil\n\
         while __current ~= nil do\n\
           if __visited[__current] then error(\"repeated node: \" .. tostring(__current)) end\n\
           __visited[__current] = true\n\
         ",
    );
    script.push_str(
        "  local __fn = __nodes[__current]\n\
           if __fn == nil then error(\"missing node: \" .. tostring(__current)) end\n\
           cayw.emit({schema = \"",
    );
    script.push_str(TRACE_SCHEMA);
    script.push_str(
        "\", trace = {kind = \"started\", node_id = __current, input = __incoming, state_before = __state, context_before = __context, seed = __encode_seed(__incoming, __state, __context)}})\n\
           local __pointer = __pointers[__current]\n\
           local __mapped = __incoming\n\
           if __pointer ~= nil then __mapped = __resolve(__incoming, __pointer) end\n\
           local __result = __fn(__mapped, __state, __params[__current], __context)\n\
           if type(__result) ~= \"table\" then error(\"node \" .. __current .. \" must return a table\") end\n\
           if __result.output == nil then error(\"node \" .. __current .. \" must return output\") end\n\
           if __result.state == nil then error(\"node \" .. __current .. \" must return state\") end\n\
           local __branch = __result.branch\n\
           if __branch == cayw.null then __branch = nil end\n\
           if __branch ~= nil and type(__branch) ~= \"string\" then error(\"node \" .. __current .. \" branch must be a string\") end\n\
           if __branch == \"\" then error(\"node \" .. __current .. \" branch must not be empty\") end\n\
           for __field in pairs(__result) do\n\
             if __field ~= \"output\" and __field ~= \"state\" and __field ~= \"branch\" then error(\"node \" .. __current .. \" returned unexpected field \" .. tostring(__field)) end\n\
           end\n\
           local __next = nil\n\
           if __branch == nil then\n\
             __next = __defaults[__current]\n\
             if __next == nil and __outgoing[__current] then error(\"no default edge from \" .. __current) end\n\
           else\n\
             local __edges = __branches[__current]\n\
             if __edges ~= nil then __next = __edges[__branch] end\n\
             if __next == nil then error(\"no edge for branch \" .. __branch .. \" from \" .. __current) end\n\
           end\n\
           cayw.emit({schema = \"",
    );
    script.push_str(TRACE_SCHEMA);
    script.push_str(
        "\", trace = {kind = \"completed\", node_id = __current, result = __result, elapsed_ms = 0}})\n\
           __state = __result.state\n\
           __incoming = __result.output\n\
           __last = __result\n\
           __current = __next\n\
         end\n\
         return __last\n",
    );
    Ok(script)
}
