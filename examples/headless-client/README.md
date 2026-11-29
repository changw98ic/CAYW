# Headless Rust client

`cayw-client` is an independent Cargo workspace and an installable consumer of the public Runtime SDK and authenticated local IPC. It has no UI, plugin, remote Server or VerifyTool dependency. Use Rust 1.95+ on macOS. Keep the nested `Cargo.lock`; its registry package identities match the root lock.

A released macOS arm64 package is installed by running `sh install.sh` in the extracted directory. It places `cayw`, `cayw-client`, `cayw-tui` and `cayw-webui` in `$HOME/.local/bin`, or `DIR/bin` with `--prefix DIR`, verifies `SHA256SUMS`, and refuses non-arm64 Darwin hosts. Gracefully stop all CAYW processes before installing; `--force` permits different files, but never bypasses the running-process check. Interrupted replacement attempts a complete rollback; uncatchable termination can leave a mixed install and a retained backup directory requiring manual recovery. See the installation guide below before retrying. It does not use the network or sudo, change shell profiles, or read `~/.cayw`. The source entry is `scripts/install-cli.sh`; release packaging places it at the package root as `install.sh`. Building from source with the Cargo commands below still applies.

The [headless Chat guide](../../docs/headless-chat.md) includes isolated installation paths, a complete [host configuration](host.example.json), two user turns, approvals, cancellation and the installed offline regression command. The [Issue #6 validation record](../../docs/validation/issue-6-headless-chat-macos.md) separates local fixture results, authorized real-model results and their verified limits.

From the repository root:

```sh
cargo +1.95.0 install --path crates/cayw-runtime --bin cayw --no-default-features --locked
cargo +1.95.0 install --path examples/headless-client --locked
```

CAYW keeps its local runtime state under one data root. On macOS the default is `~/.cayw`; set `CAYW_HOME` to use a dedicated root instead. The workspace defaults to the current directory. Each workspace gets its own database directory, keyed by the hash of its canonical path.

`cayw init` is optional. When files are missing, `cayw serve` creates the same default state automatically: a root `config.json` containing `{"permissions":[]}`, a generated `ipc.token`, and the SQLite database for the current workspace. Existing private files are not replaced.

Without a configured model, the Client still starts and reports `model_configured=false`. TUI and WebUI can connect, and Session creation and queries work. `prompt`, `enqueue` and `resume` return `model_not_configured` before admission and send no model request. Startup never opens a model wizard. For the local product, run `cayw conf`; it stores the current workspace's selected profile in `models.json`. The optional `api_key` is plain text in that private ordinary file. Omitting it selects a service that needs no authentication. `cayw configure` does not exist.

A fully explicit Headless server and the SDK client use the same `HeadlessConfig` JSON. Model execution requires its `model` object. Copy [host.example.json](host.example.json), set the authorized service, API, exact model ID, base URL, API version and optional plain-text `api_key`. Set a positive `max_output_tokens` when using the Messages API. For the other APIs, omit it to use the model service's output limit. The default context window is 256,000 tokens. The example selects Magpie's `group/auto-deepseek-v4-1-flash` route. OpenAI, Anthropic and both Gemini modes use the same configuration entry; the [guide](../../docs/headless-chat.md#连接模型服务和本机-ipc) lists the supported combinations. The host may select any valid HTTP(S) deployment hostname, port and path prefix, including `localhost`. Default adapters honor environment proxy settings and `NO_PROXY`, disable automatic redirects and retries, and retain TLS certificate verification. SDK query and control commands do not construct the model adapter. IPC clients read only their IPC token; the server owns model settings. Old environment-variable model selection and `api_key_env` no longer select or override a model. Starting the host or creating a Session does not send a model request. A `prompt` does. Real model requests need the user's authorization and budget.

`cayw-client create` needs no `--mode`, `--address` or `--token-env`. Run it in the selected workspace directory; it reads the data root's Client-level `client.json` and the unique Client routes the request to that workspace. `get`, `prompt` and the other session commands still take `--session`. Output is one JSON object per line; the client has no interactive chat mode.

To control the host connection explicitly, start the host with explicit paths. `--db`, `--workspace`, `--listen`, `--token-env` and `--config` are host options. For the client, `--address` and `--token-env` must be supplied together; giving only one is an error. Omitting both under `--mode ipc` uses discovery. `--mode sdk` still requires `--db` and `--workspace`.

```sh
cayw serve --db /absolute/state/session.sqlite --workspace /absolute/workspace --listen 127.0.0.1:4000 --token-env CAYW_IPC_TOKEN --config /absolute/state/host.json
cayw-client --mode ipc --address 127.0.0.1:4000 --token-env CAYW_IPC_TOKEN create --label "Local work"
cayw-client --mode ipc --address 127.0.0.1:4000 --token-env CAYW_IPC_TOKEN prompt --session SESSION_ID --text "Carry out the authorized task" --cursor-file /absolute/state/events.cursor.json
```

For an offline demonstration without model configuration, start the host from a directory and use the client from the same directory:

```sh
CAYW_HOME="$HOME/cayw-demo" cayw serve --offline --demo-authorized
cayw-client create
cayw-client prompt --session SESSION_ID --text "Run the offline demo"
```

`--offline` uses a synthetic fixed response and no network. `--demo-authorized` pre-authorizes exactly two file calls: writing `cayw-demo.txt` with content `headless runtime demo`, and reading that same file. Every other capability still needs approval and is denied without it. The fixed response only demonstrates the execution path; it does not prove what a real model would do. Without `--offline --demo-authorized`, the default model-less host returns `model_not_configured` and does not impersonate the fixture.

The CLI host derives its IPC request timeout only when a task execution limit is configured: the limit plus 60 seconds. For example, `budgets.max_run_time_ms: 900000` gives 960 seconds. Without a configured task limit there is no derived request timeout; the host reports `runtime.health.request_timeout_ms` as `null` and waits until the task completes or the connection closes. Before executing a command, the IPC client reads this value over a short-lived authenticated connection, closes that connection, and applies the value (or waits without a client deadline when it is null) to its execution and observation connections. A missing or null value leaves the execution connection without a client deadline. Invalid values fail before task admission. There is no separate timeout CLI option. Task limits, Host call limits, cancellation and disconnect cleanup still apply. A custom IPC host must report its own actual timeout; the general Runtime SDK health value does not infer transport settings.

A prompt reports each pending approval as an event and waits. Use another client invocation to make an explicit trusted decision:

```sh
cayw-client --mode ipc --address 127.0.0.1:4000 --token-env CAYW_IPC_TOKEN approve --session SESSION_ID --approval APPROVAL_ID --decision allow_once
```

Other decisions are `allow_task` and `deny`. `allow_task` applies only to the original exact capability and argument scope during its original task. Model text cannot approve an operation. To send a second user turn, invoke `prompt` again with the same Session ID and the saved cursor file. The Runtime retains the original conversation and tool results.

SDK mode runs the same Runtime in the client process. Give the same database, workspace and any configured host policy to each invocation. Only `prompt` requires model configuration; its optional plain-text key comes from that explicit configuration:

```sh
cayw-client --mode sdk --db /absolute/state/session.sqlite --workspace /absolute/workspace --config /absolute/state/host.json create
cayw-client --mode sdk --db /absolute/state/session.sqlite --workspace /absolute/workspace --config /absolute/state/host.json prompt --session SESSION_ID --text "Carry out the authorized task" --cursor-file /absolute/state/events.cursor.json
```

`--config` loads the public `HeadlessConfig`. SDK `create`, queries, approval, cancellation and recovery do not require a `model` object and do not construct its adapter. They open the persisted Runtime with a provider that fails explicitly if model execution is unexpectedly attempted. Without `--config`, host settings use Runtime defaults; supply the existing host policy when opening a database that uses other settings. SDK `prompt` requires the configured model before task admission. Host settings omitted from the file retain their Runtime defaults. Unknown or contradictory model settings fail before a database is created. Permission and process profiles belong to this trusted host configuration. They cannot be supplied in model tool arguments. The client does not read Runtime SQL tables or inspect a private Core database.

All commands are shown by `--help`. `get`, `tasks`, `audit`, `events`, `cancel` and `recover` require `--session`. `cancel` also requires `--task TASK_ID`, captured from the original prompt's `task` record. It reads that exact task, checks its Session, and sends its complete cancellation identity. A delayed cancellation never selects a newer task in the same Session. `events` accepts `--after`, `--limit` (1–1000), `--wait-ms` (0–30000) and `--cursor-file`. It reads one bounded page. Call it until the page is empty to read the current suffix. IPC v2 allows up to 64 MiB per frame by default. The server splits larger responses into ordered frames, and the client assembles them before processing the response. Core still limits the size of an event page. When a page is too large, the client halves its requested item count at the same cursor. This applies to `events` and prompt event reads. If a single event cannot fit, the read fails before advancing its cursor. Resume a read at its saved cursor. `audit` accepts `--after` and `--limit`; continue from the last audit cursor to inspect original process and cleanup records. Audit cursors can have gaps within one Session; event cursors are contiguous. Recovery is explicit and does not replay prompts or clear unknown effects.

Machine output is one JSON object per line:

- `runtime`: nonsecret connection/model metadata.
- `result`: `{command, session_id, result}` with the original public API result.
- `event`: `{session_id, cursor, event}` where `event` is the complete `EventRecord`.
- `task`: the original queued task and its later state.
- `prompt_finished`: `{session_id, session, task, after}` after reading the final event suffix.
- `cancel_requested` and `cancel_ack`: separate observations of cancellation intent and its acknowledgment.

Errors go to stderr as `{type:"error", command, session_id, code, message, outcome_unknown}` and exit nonzero. Both SDK and IPC modes preserve the Runtime error code and unknown state, including nested recovery causes and cleanup failures. A session whose original execution still needs reconciliation can return `needs_reconciliation_outcome_unknown` in either mode. Once cleanup is confirmed, a normal session can accept a new task while retaining the original unknown result. A successful SDK/RPC return alone does not mean a task completed: `prompt` checks its original task and exits nonzero for failed, cancelled, draining or unknown tasks. Usage comes from the original model messages; missing usage is unknown, and a zero numeric field does not prove zero cost.

`prompt` first validates and reads the saved event suffix. It then admits one task and executes it once. It watches events through a separately opened Runtime or authenticated IPC connection. It validates the complete page for contiguous cursors before emitting it. After the page has been written and stdout flushed, it atomically replaces and syncs the cursor file. A failed output or cursor write can replay an already printed page after an explicit restart; the saved cursor never silently advances past an incomplete page. The caller must consume stdout successfully before treating the page as processed. A cursor belonging to another Session is rejected before task admission.

Ctrl+C retains the original Task ID, waits to observe that task's claimed Worker/Attempt and queue fence, sends the complete `CancelTarget`, keeps the original execution future alive, then reads the original task and final event suffix. It never sends the initial unclaimed fence 0 while `resume` may claim the task. The acknowledgment includes the exact target. Identity changes return `stale_cancellation`; the client does not retarget or replay. A cancellation acknowledgment is not process cleanup completion. Failed cleanup remains visible as draining or unknown and is not reported as successful. An IPC execution connection failure is returned without opening a replacement or resending the task. A new explicit client invocation can inspect its Session, tasks, audit and events.

The package tests use a local HTTP server with fixed OpenAI-compatible streaming responses. Those responses exercise the real HTTP adapter, Runtime, Luau, Host file operations and authenticated IPC. They are offline fixtures, not real Magpie evidence:

```sh
cargo +1.95.0 test --manifest-path examples/headless-client/Cargo.toml --all-targets --locked --offline
cargo +1.95.0 clippy --manifest-path examples/headless-client/Cargo.toml --all-targets --locked --offline -- -D warnings
cargo +1.95.0 fmt --manifest-path examples/headless-client/Cargo.toml -- --check
```
