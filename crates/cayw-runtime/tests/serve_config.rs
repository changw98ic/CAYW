#![cfg(target_os = "macos")]
use cayw_host::ProcessIdentity;
use cayw_ipc::Client;
use cayw_runtime::{HeadlessConfig, RuntimeConfig, ScopedPermission, local_cli::save_config};
use serde_json::{Value, json};
use std::{os::unix::fs::PermissionsExt, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

const TOKEN: &str = "headless-config-local-test-token";
const WATCHDOG: Duration = Duration::from_secs(20);

fn configuration(root: &Path, permissions: bool) -> Value {
    json!({
        "budgets": {"max_total_tokens": 2048,"max_turns": 8,
            "max_run_time_ms": 90000,"max_capability_calls": 8,
            "max_capability_bytes": 1048576,"host_wait_ms": 60000,
            "host_call_timeout_ms": 60000},
        "profiles": {"tree": {"kind":"test",
            "program":env!("CARGO_BIN_EXE_cayw-runtime-process-fixture"),
            "args":["tree",root],"env":{"PRIVATE_PROFILE_VALUE":"must-not-appear-in-startup"},
            "timeout_ms":60000,"max_output_bytes":4096,"allow_filter":false,
            "io":{"kind":"pipes"}}},
        "permissions": if permissions {json!([{"capability":"test.run","arguments":{"profile":"tree"}}])} else {json!([])}
    })
}

#[test]
fn public_configuration_maps_fixed_profiles_budgets_and_exact_permissions_without_execution() {
    let root = tempfile::tempdir().unwrap();
    let mut input = configuration(root.path(), true);
    input["budgets"]["host_wait_ms"] = json!(45000);
    input["budgets"]["host_call_timeout_ms"] = json!(50000);
    input["permissions"].as_array_mut().unwrap().push(json!({
        "capability":"fs.write", "arguments":{"path":"fixed.txt","content":"fixed content"}
    }));
    let path = root.path().join("config.json");
    std::fs::write(&path, serde_json::to_vec(&input).unwrap()).unwrap();
    let config = HeadlessConfig::load(path)
        .unwrap()
        .into_runtime_config()
        .unwrap();
    assert_eq!(config.max_total_tokens, Some(2048));
    assert_eq!(config.max_turns, Some(8));
    assert_eq!(config.max_run_time, Some(Duration::from_millis(90000)));
    assert_eq!(config.max_capability_calls, Some(8));
    assert_eq!(config.max_capability_bytes, Some(1048576));
    assert_eq!(
        config.codemode.host_wait,
        Some(Duration::from_millis(45000))
    );
    assert_eq!(config.host.call_timeout, Some(Duration::from_millis(50000)));
    let profile = &config.host.profiles["tree"];
    assert_eq!(profile.kind, cayw_host::ProfileKind::Test);
    assert_eq!(
        profile.program,
        Path::new(env!("CARGO_BIN_EXE_cayw-runtime-process-fixture"))
    );
    assert_eq!(profile.args, ["tree", root.path().to_str().unwrap()]);
    assert_eq!(
        profile.env["PRIVATE_PROFILE_VALUE"],
        "must-not-appear-in-startup"
    );
    assert_eq!(profile.timeout, Some(Duration::from_millis(60000)));
    assert_eq!(profile.max_output_bytes, Some(4096));
    assert!(!profile.allow_filter);
    assert!(matches!(profile.io, cayw_host::ProcessIo::Pipes));
    assert!(config.host.terminal_handoffs.is_none());
    for (actual, expected) in config.permissions.iter().zip([
        ScopedPermission::exact("test.run", json!({"profile":"tree"})),
        ScopedPermission::exact(
            "fs.write",
            json!({"content":"fixed content","path":"fixed.txt"}),
        ),
    ]) {
        assert_eq!(actual.capability, expected.capability);
        assert_eq!(actual.scope, expected.scope);
    }
    assert_eq!(config.permissions.len(), 2);
    assert!(!root.path().join("leader.pid").exists());
    assert!(!root.path().join("leaf.pid").exists());
    assert!(!root.path().join("session.db").exists());
}

#[test]
fn runtime_service_permissions_use_the_dispatch_catalog_and_strict_arguments() {
    let root = tempfile::tempdir().unwrap();
    let permissions = json!([
        {"capability":"plan.update","arguments":{"expected_version":0,"steps":[
            {"id":"review","text":"Review the integrated change","status":"in_progress"}
        ]}},
        {"capability":"user.ask","arguments":{"question":"Which file needs review?"}},
        {"capability":"cells.store","arguments":{"key":"review","value":{"ready":true},"expected_version":0}},
        {"capability":"cells.load","arguments":{"key":"review"}}
    ]);
    let path = root.path().join("config.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({"permissions":permissions})).unwrap(),
    )
    .unwrap();
    let config = HeadlessConfig::load(&path)
        .unwrap()
        .into_runtime_config()
        .unwrap();
    let runtime = cayw_runtime::Runtime::open(
        root.path().join("sessions.db"),
        root.path(),
        std::sync::Arc::new(cayw_runtime::fixture::OfflineProvider::default()),
        cayw_ai::Model::new("fixture", "configuration"),
        config.clone(),
    )
    .unwrap();
    let catalog = runtime.capabilities().unwrap();
    for (configured, permission) in config
        .permissions
        .iter()
        .zip(permissions.as_array().unwrap())
    {
        assert_eq!(
            configured.capability,
            permission["capability"].as_str().unwrap()
        );
        assert_eq!(
            configured.scope,
            ScopedPermission::exact(
                permission["capability"].as_str().unwrap(),
                permission["arguments"].clone()
            )
            .scope
        );
        let definition = catalog
            .iter()
            .find(|entry| entry.name == configured.capability)
            .unwrap();
        cayw_ai::ArgumentValidator::new(&definition.parameters)
            .unwrap()
            .validate(&permission["arguments"])
            .unwrap();
    }
    assert_eq!(config.permissions.len(), 4);
    assert!(runtime.list().unwrap().is_empty());

    for (capability, arguments) in [
        (
            "plan.update",
            json!({"expected_version":0,"steps":[],"extra":true}),
        ),
        (
            "plan.update",
            json!({"expected_version":0,"steps":[{"id":"bad","text":"Bad state","status":"done"}]}),
        ),
        ("cells.load", json!({"key":"review","extra":true})),
        (
            "agent.run",
            json!({"prompt":"Local agents remain disabled"}),
        ),
    ] {
        let input = json!({"permissions":[{"capability":capability,"arguments":arguments}]});
        assert!(
            serde_json::from_value::<HeadlessConfig>(input)
                .unwrap()
                .into_runtime_config()
                .is_err(),
            "invalid or unavailable {capability} must be rejected"
        );
    }
}

#[test]
fn omitted_settings_keep_runtime_defaults_and_grant_no_permissions() {
    let defaults = RuntimeConfig::default();
    for (input, tokens) in [
        (json!({}), defaults.max_total_tokens),
        (json!({"budgets":{"max_total_tokens":73}}), Some(73)),
    ] {
        let config = serde_json::from_value::<HeadlessConfig>(input)
            .unwrap()
            .into_runtime_config()
            .unwrap();
        assert_eq!(config.max_total_tokens, tokens);
        assert_eq!(config.max_turns, defaults.max_turns);
        assert_eq!(config.max_run_time, defaults.max_run_time);
        assert_eq!(config.max_capability_calls, defaults.max_capability_calls);
        assert_eq!(config.max_capability_bytes, defaults.max_capability_bytes);
        assert_eq!(config.codemode.host_wait, defaults.codemode.host_wait);
        assert_eq!(config.host.call_timeout, defaults.host.call_timeout);
        assert!(config.host.profiles.is_empty());
        assert!(config.permissions.is_empty());
    }
}

#[test]
fn headless_config_loads_optional_web_access_and_vision_options() {
    let input = json!({
        "web_access": {
            "search": "fixture",
            "limits": {
                "max_body_bytes": 1048576,
                "max_extract_chars": 50000,
                "default_search_limit": 3,
                "max_search_limit": 10
            }
        },
        "vision": {
            "input_bytes": 4194304,
            "output_bytes": 4194304,
            "max_image_bytes": 8388608
        }
    });
    let headless = serde_json::from_value::<HeadlessConfig>(input).unwrap();
    assert!(headless.web_access().is_some());
    assert!(headless.vision().is_some());

    let config = headless.into_runtime_config().unwrap();
    assert!(config.host.web_access.is_some());
    let web_opts = config.host.web_access.as_ref().unwrap();
    assert_eq!(web_opts.search, cayw_web_access::SearchBackend::Fixture);
    assert_eq!(web_opts.limits.max_body_bytes, 1048576);

    assert!(config.host.vision.is_some());
    let vision_limits = config.host.vision.unwrap();
    assert_eq!(vision_limits.max_image_bytes, Some(8388608));
}

#[cfg(feature = "pi-compat")]
#[tokio::test]
async fn configured_pi_host_is_visible_through_the_running_ipc_server() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start_with_options(
        root.path(),
        json!({"pi_compat":{"enabled":true,"fixture":true}}),
        "unused-offline-provider",
        &["--offline"],
    )
    .await;
    assert_eq!(server.ready["configuration"]["pi_compat_enabled"], true);
    assert_eq!(server.ready["configuration"]["pi_installed"], 1);
    let capabilities = server
        .client
        .request("capabilities.list", json!({}))
        .await
        .unwrap();
    assert!(
        capabilities
            .as_array()
            .unwrap()
            .iter()
            .any(|definition| { definition["name"] == "pi_fixture.echo" })
    );
    server.stop().await;
}

#[cfg(feature = "pi-compat")]
#[tokio::test]
async fn cli_pi_flag_enables_external_catalog_before_permission_validation() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start_with_options(
        root.path(),
        json!({"permissions":[{"capability":"mcp.call","arguments":{
            "server":"cayw-pi-fixture","tool":"pi_fixture.echo","arguments":{"text":"flag"}
        }}]}),
        "unused-offline-provider",
        &["--offline", "--pi-compat"],
    )
    .await;
    assert_eq!(server.ready["configuration"]["pi_compat_enabled"], true);
    assert_eq!(server.ready["configuration"]["pi_installed"], 1);
    assert_eq!(server.ready["configuration"]["exact_permission_count"], 1);
    server.stop().await;
}

#[cfg(feature = "pi-compat")]
#[tokio::test]
async fn configured_npm_pi_extension_runs_through_authenticated_ipc_and_host() {
    let root = tempfile::tempdir().unwrap();
    let (base, provider) = provider_with_script(
        true,
        "local result = cayw.call('mcp.call',{server='@earendil-works/pi-coding-agent',tool='hello',arguments={name='CAYW'}}); yield_control(); return result",
    )
    .await;
    let server = Server::start(
        root.path(),
        json!({
            "pi_compat":{"enabled":true,"npm_hello":true},
            "permissions":[{"capability":"mcp.call","arguments":{
                "server":"@earendil-works/pi-coding-agent",
                "tool":"hello","arguments":{"name":"CAYW"}
            }}]
        }),
        &base,
    )
    .await;
    assert_eq!(server.ready["configuration"]["pi_installed"], 1);
    let id = server.session().await;
    let view = tokio::time::timeout(WATCHDOG, prompt(&server, &id).await)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(view["state"], "idle");
    let requests = tokio::time::timeout(WATCHDOG, provider)
        .await
        .unwrap()
        .unwrap();
    assert!(
        requests.len() >= 3,
        "the explicit yield requires a wait turn"
    );
    let first_page = cell_page(&requests[1]);
    assert_eq!(first_page.status, cayw_cells::CellStatus::Yielded);
    assert!(first_page.vm_alive);
    let final_page = cell_page(requests.last().unwrap());
    assert_eq!(final_page.cell_id, first_page.cell_id);
    assert_eq!(final_page.status, cayw_cells::CellStatus::Completed);
    assert!(!final_page.vm_alive);
    assert!(!final_page.has_more);
    let [output] = final_page.outputs.as_slice() else {
        panic!("expected the Pi extension's result in the final tool page: {final_page:?}");
    };
    let cayw_cells::CellOutput::Json { value } = &output.output else {
        panic!("expected a JSON Pi extension result: {output:?}");
    };
    assert_eq!(value["request"]["target"], "hello");
    assert_eq!(value["value"]["text"], "Hello, CAYW!");
    assert_eq!(value["value"]["pi_extension_api"], true);
    let events = server
        .client
        .request(
            "session.events",
            json!({"session_id":id,"after":0,"limit":1000}),
        )
        .await
        .unwrap();
    let events = events.as_array().unwrap();
    let started: Vec<_> = events
        .iter()
        .filter(|row| {
            row["event"]["type"] == "capability_started"
                && row["event"]["call"]["name"] == "mcp.call"
        })
        .collect();
    assert_eq!(started.len(), 1, "waiting must not replay the Host call");
    let started = started[0];
    let settled = events
        .iter()
        .find(|row| {
            row["event"]["type"] == "capability_settled"
                && row["event"]["call"]["key"] == started["event"]["call"]["key"]
        })
        .expect("the same Host call has a durable terminal");
    assert_eq!(settled["event"]["call"]["outcome"]["type"], "completed");
    assert!(
        settled["event"]["call"]["outcome"]
            .to_string()
            .contains("Hello, CAYW!")
    );
    server.stop().await;
}

struct Server {
    child: tokio::process::Child,
    client: Client,
    ready: Value,
}
impl Server {
    async fn start(root: &Path, config: Value, base: &str) -> Self {
        Self::start_with_options(root, config, base, &[]).await
    }
    async fn start_with_options(root: &Path, config: Value, base: &str, options: &[&str]) -> Self {
        Self::start_with_command(root, config, base, options, |_| {}).await
    }
    async fn start_with_command(
        root: &Path,
        mut config: Value,
        base: &str,
        options: &[&str],
        configure: impl FnOnce(&mut tokio::process::Command),
    ) -> Self {
        if !options.contains(&"--offline") {
            config["model"] = json!({
                "service":"openai", "api":"chat_completions", "id":"fixture-config-model",
                "base_url":base, "api_version":"v1", "max_output_tokens":1024,
                "api_key":"synthetic-provider-key-never-print"
            });
        }
        std::fs::create_dir(root.join("workspace")).unwrap();
        std::fs::write(
            root.join("config.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        let mut process = command(root, base);
        process.args(options);
        configure(&mut process);
        Self::start_process(process).await
    }
    #[cfg(feature = "plugins")]
    async fn start_local(root: &Path) -> Self {
        let workspace = root.join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let mut process = tokio::process::Command::new(env!("CARGO_BIN_EXE_cayw"));
        process
            .arg("serve")
            .arg("--workspace")
            .arg(&workspace)
            .args(["--listen", "127.0.0.1:0", "--offline"])
            .env_clear()
            .env("HOME", root)
            .env("CAYW_HOME", root.join("cayw-home"))
            .env("CAYW_MAIN_SESSION", root.join("main-session"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        Self::start_process_with_token(process, true).await
    }

    async fn start_process(process: tokio::process::Command) -> Self {
        Self::start_process_with_token(process, false).await
    }

    async fn start_process_with_token(
        mut process: tokio::process::Command,
        local_token: bool,
    ) -> Self {
        let mut child = process.spawn().unwrap();
        let ready = tokio::time::timeout(
            WATCHDOG,
            BufReader::new(child.stdout.take().unwrap())
                .lines()
                .next_line(),
        )
        .await
        .expect("server readiness deadline")
        .unwrap();
        let Some(ready) = ready else {
            let output = child.wait_with_output().await.unwrap();
            panic!(
                "server exited before readiness: {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let ready: Value = serde_json::from_str(&ready).unwrap();
        let token = if local_token {
            std::fs::read_to_string(ready["token_file"].as_str().unwrap()).unwrap()
        } else {
            TOKEN.to_owned()
        };
        let client = Client::connect(
            ready["listening"].as_str().unwrap().parse().unwrap(),
            token.trim(),
        )
        .await
        .unwrap();
        Self {
            child,
            client,
            ready,
        }
    }
    async fn session(&self) -> String {
        self.client
            .request("session.create", json!({}))
            .await
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    async fn stop(mut self) {
        self.client.close().await;
        self.child.kill().await.unwrap();
        self.child.wait().await.unwrap();
    }
}
fn command(root: &Path, _base: &str) -> tokio::process::Command {
    command_with_config(root, true)
}
fn command_without_config(root: &Path) -> tokio::process::Command {
    command_with_config(root, false)
}
fn command_with_config(root: &Path, include_config: bool) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_cayw"));
    command
        .args(["serve", "--db"])
        .arg(root.join("session.db"))
        .arg("--workspace")
        .arg(root.join("workspace"))
        .args([
            "--listen",
            "127.0.0.1:0",
            "--token-env",
            "CAYW_CONFIG_TEST_TOKEN",
        ]);
    if include_config {
        command.arg("--config").arg(root.join("config.json"));
    }
    command
        .env_clear()
        .env("CAYW_CONFIG_TEST_TOKEN", TOKEN)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(feature = "pi-compat")]
    if let Some(node) = cayw_pi_compat::PiNpmHelloExtension::resolve_node() {
        command.env("CAYW_PI_NODE", node);
    }
    command
}
async fn read_request(socket: &mut TcpStream) -> Value {
    let mut bytes = Vec::new();
    let end = loop {
        let mut buffer = [0; 4096];
        let read = socket.read(&mut buffer).await.unwrap();
        assert_ne!(read, 0);
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(index) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            break index + 4;
        }
    };
    let headers = std::str::from_utf8(&bytes[..end]).unwrap();
    assert!(headers.starts_with("POST /v1/chat/completions HTTP/1.1"));
    let length: usize = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().unwrap())
        })
        .unwrap();
    while bytes.len() < end + length {
        let mut buffer = [0; 4096];
        let read = socket.read(&mut buffer).await.unwrap();
        assert_ne!(read, 0);
        bytes.extend_from_slice(&buffer[..read]);
    }
    serde_json::from_slice(&bytes[end..end + length]).unwrap()
}
async fn response(socket: &mut TcpStream, delta: Value, reason: &str, reported: bool) {
    let chunk = |delta, reason| {
        json!({"id":"config-response","model":"served-config-model",
        "choices":[{"index":0,"delta":delta,"finish_reason":reason}]})
    };
    let mut body = format!(
        "data: {}\n\ndata: {}\n\n",
        chunk(delta, Value::Null),
        chunk(json!({}), json!(reason)),
    );
    // Successful/denied profile-result consumption uses known synthetic usage.
    // The cancellation case retains its original missing usage and reservation.
    if reported {
        body.push_str(&format!(
            "data: {}\n\n",
            json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":7,"total_tokens":19}})
        ));
    }
    body.push_str("data: [DONE]\n\n");
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
}
async fn provider(reported: bool) -> (String, tokio::task::JoinHandle<Vec<Value>>) {
    provider_with_script(reported, "return cayw.call('test.run',{profile='tree'})").await
}

fn cell_page(request: &Value) -> cayw_cells::CellPage {
    let message = request["messages"]
        .as_array()
        .unwrap()
        .last()
        .expect("the model request ends with the original tool result");
    assert_eq!(message["role"], "tool");
    let pages: Vec<cayw_cells::CellPage> = message["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| serde_json::from_str(part["text"].as_str().unwrap()).unwrap())
        .collect();
    let page = pages.first().expect("execute_code returned a page");
    assert!(pages.iter().all(|other| {
        serde_json::to_value(other).unwrap() == serde_json::to_value(page).unwrap()
    }));
    page.clone()
}

async fn provider_with_script(
    reported: bool,
    script: &str,
) -> (String, tokio::task::JoinHandle<Vec<Value>>) {
    let script = script.to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut requests = vec![];
        let mut previous: Option<cayw_cells::CellPage> = None;
        let mut expected_tool_call = "config-call".to_owned();
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let messages = request["messages"].as_array().unwrap();
            let system_prompt = messages.first().unwrap();
            let last = messages.last().unwrap();
            // Maintenance uses the same endpoint and can arrive between any
            // two foreground requests. Its plain-text reply is not a cell page.
            if system_prompt["role"] == "system"
                && system_prompt["content"].as_str().is_some_and(|text| {
                    text.starts_with("Summarize this completed conversation segment")
                        || text.starts_with("Compress this historical session prefix")
                })
            {
                assert_eq!(last["role"], "user");
                assert!(
                    request.get("tools").is_none(),
                    "maintenance request: {request}"
                );
                response(
                    &mut socket,
                    json!({"content":"Profile fixture context."}),
                    "stop",
                    true,
                )
                .await;
                continue;
            }
            if requests.is_empty() {
                assert_eq!(last["role"], "user", "initial profile request: {request}");
                assert_eq!(last["content"][0]["text"], "run the configured profile");
                requests.push(request);
                response(&mut socket, json!({"tool_calls":[{"index":0,"id":expected_tool_call,"type":"function","function":{"name":"execute_code","arguments":json!({"action":"exec","script":script,"yield_time_ms":30000,"max_output_tokens":32768}).to_string()}}]}), "tool_calls", reported).await;
                continue;
            }
            assert_eq!(
                last["tool_call_id"], expected_tool_call,
                "profile continuation: {request}"
            );
            let page = cell_page(&request);
            if let Some(previous) = &previous {
                assert_eq!(page.cell_id, previous.cell_id);
                assert_eq!(page.cursor, previous.next_cursor);
            }
            let complete = page.status.is_terminal() && !page.vm_alive && !page.has_more;
            requests.push(request);
            if complete {
                response(
                    &mut socket,
                    json!({"content":"The profile result was consumed."}),
                    "stop",
                    reported,
                )
                .await;
                break;
            }
            assert!(
                page.required_budget.is_none(),
                "the fixture output fits its page budget"
            );
            expected_tool_call = format!("config-wait-{}", requests.len());
            response(&mut socket, json!({"tool_calls":[{"index":0,"id":expected_tool_call,"type":"function","function":{"name":"execute_code","arguments":json!({"action":"wait","cell_id":page.cell_id,"cursor":page.next_cursor,"yield_time_ms":30000,"max_output_tokens":32768}).to_string()}}]}), "tool_calls", reported).await;
            previous = Some(page);
        }
        requests
    });
    (base, task)
}
async fn prompt(
    server: &Server,
    id: &str,
) -> tokio::task::JoinHandle<Result<Value, cayw_ipc::ClientError>> {
    let client = Client::connect(
        server.ready["listening"].as_str().unwrap().parse().unwrap(),
        TOKEN,
    )
    .await
    .unwrap();
    let id = id.to_owned();
    tokio::spawn(async move {
        client
            .request(
                "session.prompt",
                json!({"session_id":id,"text":"run the configured profile"}),
            )
            .await
    })
}
async fn pending(server: &Server, id: &str) -> Value {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let view = server
                .client
                .request("session.get", json!({"session_id":id}))
                .await
                .unwrap();
            if let Some(approval) = view["pending_approvals"].as_array().unwrap().first() {
                return approval.clone();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("approval deadline")
}
async fn pid(root: &Path, name: &str) -> u32 {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            if let Ok(text) = std::fs::read_to_string(root.join(name))
                && let Ok(pid) = text.parse()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("process marker deadline")
}
fn same_process_running(original: &ProcessIdentity) -> bool {
    match ProcessIdentity::observe(original.pid) {
        Err(error) if error.raw_os_error() == Some(3) => false,
        Err(error) => panic!("cannot verify original process identity: {error}"),
        Ok(current) => {
            if current.started_seconds != original.started_seconds
                || current.started_microseconds != original.started_microseconds
            {
                return false;
            }
            let state = std::process::Command::new("/bin/ps")
                .args(["-o", "stat=", "-p", &original.pid.to_string()])
                .output()
                .unwrap();
            state.status.success()
                && !String::from_utf8_lossy(&state.stdout)
                    .trim()
                    .starts_with('Z')
        }
    }
}

#[tokio::test]
async fn configured_profile_waits_for_exact_approval_and_runs_through_luau() {
    let root = tempfile::tempdir().unwrap();
    let (base, provider) = provider(true).await;
    let server = Server::start(root.path(), configuration(root.path(), false), &base).await;
    let id = server.session().await;
    let task = prompt(&server, &id).await;
    let approval = pending(&server, &id).await;
    assert_eq!(approval["input"]["capability"], "test.run");
    assert!(!root.path().join("leader.pid").exists());
    assert!(!root.path().join("leaf.pid").exists());
    server
        .client
        .request(
            "approval.decide",
            json!({"session_id":id,"approval_id":approval["id"],"decision":"allow_once"}),
        )
        .await
        .unwrap();
    pid(root.path(), "leader.pid").await;
    pid(root.path(), "leaf.pid").await;
    std::fs::write(root.path().join("release"), "release").unwrap();
    let final_view = tokio::time::timeout(WATCHDOG, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(final_view["state"], "idle");
    assert!(
        final_view["unresolved_capabilities"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let tasks = server
        .client
        .request("session.tasks", json!({"session_id":id}))
        .await
        .unwrap();
    assert_eq!(
        tasks[0]["state"], "completed",
        "task={tasks}; session={final_view}"
    );
    let requests = tokio::time::timeout(WATCHDOG, provider)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "tool")
    );
    let ready = server.ready.to_string();
    for secret in [
        TOKEN,
        "synthetic-provider-key-never-print",
        "must-not-appear-in-startup",
    ] {
        assert!(!ready.contains(secret));
    }
    assert_eq!(server.ready["provider"], "openai");
    assert_eq!(server.ready["model"], "fixture-config-model");
    assert_eq!(server.ready["model_configuration"]["base_url"], base);
    assert_eq!(server.ready["configuration"]["max_total_tokens"], 2048);
    assert_eq!(server.ready["configuration"]["exact_permission_count"], 0);
    server.stop().await;
}

#[tokio::test]
async fn offline_startup_counts_configured_and_demo_permissions_without_connecting() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = Server::start_with_options(
        root.path(),
        configuration(root.path(), true),
        &base,
        &["--offline", "--demo-authorized"],
    )
    .await;
    assert_eq!(server.ready["configuration"]["exact_permission_count"], 3);
    assert!(server.ready["model_configuration"].is_null());
    assert_eq!(server.ready["provider"], "fixture");
    assert!(!root.path().join("leader.pid").exists());
    assert!(!root.path().join("leaf.pid").exists());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    server.stop().await;
}

#[tokio::test]
async fn explicit_headless_paths_never_create_default_user_state() {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let database = root.path().join("session.db");
    let config = root.path().join("config.json");
    let server = Server::start_with_command(
        root.path(),
        json!({}),
        "http://127.0.0.1:9/v1",
        &["--offline"],
        |command| {
            command.env("HOME", home.path());
        },
    )
    .await;
    assert_eq!(server.ready["database"].as_str(), database.to_str());
    assert_eq!(server.ready["config_file"].as_str(), config.to_str());
    assert!(server.ready["token_file"].is_null());
    assert_eq!(server.ready.get("client_file"), Some(&Value::Null));
    assert!(!home.path().join(".cayw").exists());
    let error = server
        .client
        .request("settings.models.list", json!({}))
        .await
        .expect_err("fully explicit serve must not expose local settings");
    assert_eq!(error.code, "settings_unavailable");
    server.stop().await;
    assert!(!home.path().join(".cayw").exists());
}

#[tokio::test]
async fn partial_explicit_paths_use_default_config_and_keep_local_settings() {
    let root = tempfile::tempdir().unwrap();
    let data_home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(data_home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = data_home.path().join("config.json");
    save_config(
        &config,
        None,
        &serde_json::to_vec(&json!({
            "permissions": []
        }))
        .unwrap(),
    )
    .unwrap();
    save_config(
        &data_home.path().join("models.json"),
        None,
        &serde_json::to_vec(&json!({
            "default": "configured",
            "models": {
                "configured": {
                    "service":"openai", "api":"chat_completions", "id":"default-config-model",
                    "base_url":"http://127.0.0.1:9/v1", "api_version":"v1",
                    "max_output_tokens":1024, "api_key":"synthetic-provider-key-never-print"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::create_dir(root.path().join("workspace")).unwrap();
    let mut process = command_without_config(root.path());
    process.env("CAYW_HOME", data_home.path());
    let server = Server::start_process(process).await;
    assert_eq!(server.ready["config_file"].as_str(), config.to_str());
    assert_eq!(server.ready["model"], "default-config-model");
    assert_eq!(server.ready["model_configured"], true);
    assert!(server.ready["token_file"].is_null());
    assert_eq!(server.ready.get("client_file"), Some(&Value::Null));
    let settings = server
        .client
        .request("settings.models.list", json!({}))
        .await
        .expect("partial explicit serve must keep local settings");
    assert_eq!(settings["health"]["model"], "default-config-model");
    assert!(data_home.path().join("workspaces").is_dir());
    server.stop().await;
}

#[tokio::test]
async fn conf_with_explicit_file_never_requires_or_creates_local_state() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("configured.json");
    let output = run_conf(root.path(), &config).await;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["configured"], true);
    assert_eq!(report["model_configured"], true);
    assert_eq!(report["config_file"].as_str(), config.to_str());
    assert!(report["activation"].is_null());
    let saved: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    assert_eq!(saved["model"]["id"], "fixture-model");
    assert!(saved["model"].get("api_key").is_none());
    assert_eq!(
        std::fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!root.path().join(".cayw").exists());
    assert!(!root.path().join("workspaces").exists());
}

async fn run_conf(workspace: &Path, config: &Path) -> std::process::Output {
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_cayw"))
        .args(["conf", "--workspace"])
        .arg(workspace)
        .arg("--config")
        .arg(config)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    if let Some(mut input) = child.stdin.take() {
        let _ = input.write_all(b"1\n\n\nfixture-model\n\n\n\n\n\n").await;
    }
    tokio::time::timeout(WATCHDOG, child.wait_with_output())
        .await
        .expect("conf deadline")
        .unwrap()
}

#[tokio::test]
async fn conf_tightens_an_existing_explicit_config_before_saving() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("configured.json");
    std::fs::write(
        &config,
        serde_json::to_vec(&json!({"permissions":[]})).unwrap(),
    )
    .unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o644)).unwrap();

    let output = run_conf(root.path(), &config).await;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["configured"], true);
    let saved: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    assert_eq!(saved["model"]["id"], "fixture-model");
    assert_eq!(
        std::fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[tokio::test]
async fn conf_rejects_a_symlinked_explicit_config_without_touching_its_target() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("target.json");
    let original = serde_json::to_vec(&json!({"permissions":[]})).unwrap();
    std::fs::write(&target, &original).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = root.path().join("link.json");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let output = run_conf(root.path(), &link).await;
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("symlink"), "{error}");
    assert_eq!(std::fs::read(&target).unwrap(), original);
    assert_eq!(
        std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[tokio::test]
async fn installed_runtime_loads_request_policy_without_grant_or_model_dispatch() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let mut input = configuration(root.path(), false);
    input["requests"] = json!({
        "permission_policy_id":"configured-project-test",
        "operations":[{"id":"project-test","capability":"test.run",
            "arguments":{"profile":"tree"},"permission_binding":"configured-tree"}],
        "limits":{"repeated_valid_threshold":3}
    });
    let server = Server::start_with_options(root.path(), input, &base, &["--offline"]).await;
    let operations = server
        .client
        .request("request.operations", json!({}))
        .await
        .unwrap();
    assert_eq!(operations[0]["arguments"], json!({"profile":"tree"}));
    let definitions = server
        .client
        .request("capabilities.list", json!({}))
        .await
        .unwrap();
    let definitions = definitions.as_array().unwrap();
    assert!(
        definitions
            .iter()
            .any(|item| item["name"] == "capability.request")
    );
    assert!(
        definitions
            .iter()
            .all(|item| !item["name"].as_str().unwrap().starts_with("request."))
    );
    assert_eq!(server.ready["configuration"]["exact_permission_count"], 0);
    let session = server.session().await;
    let tasks = server
        .client
        .request("session.tasks", json!({"session_id":session}))
        .await
        .unwrap();
    assert!(tasks.as_array().unwrap().is_empty());
    assert!(!root.path().join("leader.pid").exists());
    assert!(!root.path().join("leaf.pid").exists());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    server.stop().await;
}

#[tokio::test]
async fn denying_a_configured_profile_never_starts_a_process() {
    let root = tempfile::tempdir().unwrap();
    let (base, provider) = provider(true).await;
    let server = Server::start(root.path(), configuration(root.path(), false), &base).await;
    let id = server.session().await;
    let task = prompt(&server, &id).await;
    let approval = pending(&server, &id).await;
    server
        .client
        .request(
            "approval.decide",
            json!({"session_id":id,"approval_id":approval["id"],"decision":"deny"}),
        )
        .await
        .unwrap();
    let view = tokio::time::timeout(WATCHDOG, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(view["state"], "idle", "session={view}");
    let tasks = server
        .client
        .request("session.tasks", json!({"session_id":id}))
        .await
        .unwrap();
    assert_eq!(
        tasks[0]["state"], "completed",
        "task={tasks}; session={view}"
    );
    assert!(!root.path().join("leader.pid").exists());
    assert!(!root.path().join("leaf.pid").exists());
    let requests = tokio::time::timeout(WATCHDOG, provider)
        .await
        .unwrap()
        .unwrap();
    assert!(
        requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "tool" && message.to_string().contains("permission"))
    );
    server.stop().await;
}

#[tokio::test]
async fn cancellation_drains_the_configured_original_processes_before_task_terminal() {
    let root = tempfile::tempdir().unwrap();
    let (base, provider) = provider(false).await;
    let server = Server::start(root.path(), configuration(root.path(), true), &base).await;
    let id = server.session().await;
    let task = prompt(&server, &id).await;
    let leader = ProcessIdentity::observe(pid(root.path(), "leader.pid").await).unwrap();
    let leaf = ProcessIdentity::observe(pid(root.path(), "leaf.pid").await).unwrap();
    let original_tasks = server
        .client
        .request("session.tasks", json!({"session_id":id}))
        .await
        .unwrap();
    let original_task: cayw_runtime::TaskRecord =
        serde_json::from_value(original_tasks[0].clone()).unwrap();
    let cancelled = server
        .client
        .request(
            "session.cancel",
            serde_json::to_value(original_task.cancel_target()).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cancelled["cancelled"], true);
    let _ = tokio::time::timeout(WATCHDOG, task).await.unwrap().unwrap();
    let tasks = server
        .client
        .request("session.tasks", json!({"session_id":id}))
        .await
        .unwrap();
    assert_eq!(tasks[0]["state"], "outcome_unknown");
    assert!(!same_process_running(&leader));
    assert!(!same_process_running(&leaf));
    let audit = server
        .client
        .request(
            "session.audit",
            json!({"session_id":id,"after":0,"limit":1000}),
        )
        .await
        .unwrap();
    assert!(audit.as_array().unwrap().iter().any(
        |record| record["kind"] == "processes_stopped" && record["data"]["state"] == "drained"
    ));
    provider.abort();
    server.stop().await;
}

#[tokio::test]
async fn sigterm_stops_serve_cleanly_instead_of_leaving_the_process_running() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start_with_options(
        root.path(),
        json!({}),
        "http://127.0.0.1:9/v1",
        &["--offline"],
    )
    .await;
    let pid = server.child.id().expect("serve process id");
    let status = std::process::Command::new("/bin/kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let output = tokio::time::timeout(WATCHDOG, server.child.wait_with_output())
        .await
        .expect("serve must exit after SIGTERM")
        .unwrap();
    assert!(
        output.status.success(),
        "serve must run cleanup and exit cleanly: {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(feature = "plugins")]
#[cfg(feature = "plugins")]
#[tokio::test]
async fn sigterm_waits_for_external_plugin_process_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("external-plugin.sh");
    let marker = root.path().join("plugin.pid");
    std::fs::write(
        &script,
        r#"#!/bin/sh
set -eu
IFS= read -r _handshake
printf '%s\n' "$$" > "$1"
printf '%s\n' '{"type":"handshake","manifest":{"name":"sigterm-fixture","version":"1.0.0","protocol_version":1,"role":"workspace_architecture","kind":"external","capabilities":[],"permissions":{}}}'
while IFS= read -r _message; do
    :
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();

    let server = Server::start_local(root.path()).await;
    let manifest = json!({
        "name":"sigterm-fixture",
        "version":"1.0.0",
        "protocol_version":1,
        "role":"workspace_architecture",
        "kind":"external",
        "capabilities":[],
        "permissions":{}
    });
    server
        .client
        .request(
            "settings.plugins.install",
            json!({"descriptor":{"executable":script,"argv":[marker],"manifest":manifest}}),
        )
        .await
        .unwrap();
    server
        .client
        .request(
            "settings.plugins.enable",
            json!({"name":"sigterm-fixture","approve_process":true}),
        )
        .await
        .unwrap();
    let plugin_pid: libc::pid_t = std::fs::read_to_string(&marker)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal 0 only checks whether the fixture process exists.
    assert_eq!(unsafe { libc::kill(plugin_pid, 0) }, 0);

    server.client.close().await;
    let serve_pid = server.child.id().expect("serve process id");
    assert!(
        std::process::Command::new("/bin/kill")
            .args(["-TERM", &serve_pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
    let output = tokio::time::timeout(WATCHDOG, server.child.wait_with_output())
        .await
        .expect("serve must finish plugin cleanup after SIGTERM")
        .unwrap();
    assert!(
        output.status.success(),
        "serve must confirm plugin cleanup before exiting: {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    // SAFETY: signal 0 only checks whether the exact just-observed PID remains.
    assert_eq!(unsafe { libc::kill(plugin_pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH),
        "External plugin process remained after clean serve shutdown"
    );
    assert!(
        !root
            .path()
            .join("cayw-home/workspace-plugin-cleanup.json")
            .exists()
    );
}

#[test]
fn configuration_above_one_mib_and_host_wait_over_one_hour_are_accepted() {
    let root = tempfile::tempdir().unwrap();
    let large_content = "a".repeat(1024 * 1024 + 1024);
    let input = json!({
        "budgets": {"host_wait_ms": 3_600_001},
        "permissions": [{"capability":"fs.write","arguments":{"path":"large.txt","content": large_content}}]
    });
    let path = root.path().join("config.json");
    std::fs::write(&path, serde_json::to_vec(&input).unwrap()).unwrap();
    let config = HeadlessConfig::load(path)
        .unwrap()
        .into_runtime_config()
        .unwrap();
    assert_eq!(
        config.codemode.host_wait,
        Some(Duration::from_millis(3_600_001))
    );
    assert_eq!(config.permissions.len(), 1);
}

#[tokio::test]
async fn bad_configuration_is_rejected_before_database_or_network() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let cases = [
        json!({"unknown":"private-unknown-value"}).to_string(),
        json!({"profiles":{"bad":{"kind":"private-unknown-value","program":"/usr/bin/true"}}}).to_string(),
        json!({"profiles":{"bad":{"kind":"test","program":"relative"}}}).to_string(),
        json!({"profiles":{"bad":{"kind":"test","program":"/usr/bin/true","env":{"SENSITIVE":"private-unknown-value\0"}}}}).to_string(),
        json!({"budgets":{"max_total_tokens":0}}).to_string(),
        json!({"budgets":{"host_wait_ms":0}}).to_string(),
        json!({"budgets":{"host_call_timeout_ms":0}}).to_string(),
        json!({"profiles":{"bad":{"kind":"test","program":"/private/missing-config-profile"}}}).to_string(),
        json!({"profiles":{"bad":{"kind":"test","program":"/usr/bin/true","timeout_ms":0}}}).to_string(),
        json!({"profiles":{"bad":{"kind":"test","program":"/usr/bin/true","max_output_bytes":0}}}).to_string(),
        json!({"profiles":{"bad":{"kind":"build","program":"/usr/bin/true","allow_filter":true}}}).to_string(),
        json!({"profiles":{"bad":{"kind":"test","program":"/usr/bin/true","io":{"kind":"pty"}}}}).to_string(),
        json!({"permissions":[{"capability":"test.run","arguments":{"profile":"missing"}}]}).to_string(),
        json!({"permissions":[{"capability":"fs.read","arguments":{"path":"ok","program":"private-unknown-value"}}]}).to_string(),
        json!({"permissions":[{"capability":"test.run","arguments":"private-unknown-value"}]}).to_string(),
        // Non-JSON input is still rejected; the former fixed 1 MiB byte
        // ceiling no longer applies to well-formed configuration.
        " ".repeat(1024 * 1024 + 1),
    ];
    for config in cases {
        // Reach the invalid Host field instead of failing early on the new
        // mandatory model selection. Preserve the oversized non-JSON case.
        let config = match serde_json::from_str::<Value>(&config) {
            Ok(mut value) => {
                value["model"] = json!({
                    "service":"openai", "api":"chat_completions", "id":"fixture-config-model",
                    "base_url":base, "api_version":"v1", "max_output_tokens":1024,
                    "api_key":"synthetic-provider-key-never-print"
                });
                serde_json::to_string(&value).unwrap()
            }
            Err(_) => config,
        };
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("workspace")).unwrap();
        std::fs::write(root.path().join("config.json"), config).unwrap();
        let output = tokio::time::timeout(WATCHDOG, command(root.path(), &base).output())
            .await
            .unwrap()
            .unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("configuration"), "{error}");
        assert!(
            !error.contains("private-unknown-value"),
            "configuration leaked a value: {error}"
        );
        assert!(!root.path().join("session.db").exists());
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}
