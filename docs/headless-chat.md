# macOS 无界面对话

CAYW 可以安装为独立的 `cayw` Runtime 和 `cayw-client` Rust 客户端。默认本地模式下，`cayw serve` 运行设备上唯一的 Client；所有工作区共享它的连接、重连和进程监管，客户端通过认证本机 IPC 选择工作区。完全显式 Headless 仍可通过公开 Rust SDK 或独立 IPC 管理单个持久会话库。模型通过 Luau 调用实际 Rust 能力；宿主逐次检查权限、预算、取消和结果。默认不需要手动指定数据库，Client 使用默认数据根并自动初始化。

本地产品通过设备模型列表 `<CAYW_HOME>/models.json` 和各工作区的选用选择模型服务与 API；完全显式 Headless 通过 `--config` 的 `model` 对象选择。Magpie 的四种格式已分别在 macOS ARM64 完成两个真实用户回合：Chat Completions / `opencode-go/deepseek-v4.1-flash`、Responses / `codex/gpt-6-luna`、Messages / `factory/claude-haiku-5-5`、Gemini 流式 / `antigravity/gemini-3.8-flash`。Chat、Responses 和 Gemini 的成功记录来自 r02，Haiku 来自修复后的独立 r03 重试；每行只证明自己的源码、配置与实际传输，见[四格式矩阵及证据](validation/issue-10-provider-protocols-macos.md)。官方服务直连和旧 group 路由未纳入本次验收。此前 #6 的[首个真实闭环记录](validation/issue-6-headless-chat-macos.md)仍只证明当时的源码和场景。

## 安装

CI 产物的外层 ZIP 中包含 `cayw-macos-arm64.tar.gz` 和对应 SHA256 文件。先解开 ZIP，再校验并解开 tar.gz；执行权限保存在 tar 包内。

macOS Apple Silicon 发行包以 `install.sh` 作为安装入口，旁边是 `bin/cayw`、`bin/cayw-tui`、`bin/cayw-webui`、`bin/cayw-client` 和 `SHA256SUMS`。解压后在该目录运行：

```sh
sh install.sh                 # 默认安装到 $HOME/.local/bin
sh install.sh --prefix DIR    # 安装到 DIR/bin
sh install.sh --force         # 正常退出全部 CAYW 后，替换已有的不同程序
```

脚本可以从任意目录运行，并按自身位置定位发行文件；包目录可以包含空格。它只接受 Darwin arm64，其他系统和架构会明确拒绝。安装前检查四个程序可执行，并按 `SHA256SUMS` 核对摘要，再暂存并逐个运行 `--help`；这些预检查失败时不改动已有程序。脚本不联网、不使用 sudo、不修改 shell 配置，也不读写 `~/.cayw` 或模型凭据。目标目录不在 `PATH` 时，脚本会打印 `export PATH=...` 提示。源码中的脚本位于 `scripts/install-cli.sh`，发布时放在包根目录并命名为 `install.sh`。

升级前，先正常退出当前用户的全部 CAYW Client、启动器和界面，等待任务及进程清理完成；安装期间不要重新启动。安装脚本通过当前用户的进程可执行名检查 `cayw`、`cayw-client`、`cayw-tui` 和 `cayw-webui`，包括其他安装目录中的进程。发现运行中进程时即使有 `--force` 也拒绝，避免把新界面连接到尚未退出的旧 Client。脚本不会自动终止任务，也不会读取 PID 状态文件或密钥。这个检查不能阻止另一个终端在检查之后同时启动程序。

安装期间，`PREFIX/bin/.cayw-install.lock` 保存原程序并阻止另一次安装。四个程序仍然逐个替换，不是多文件原子提交。替换失败、安装后 `--help` 失败，或收到可捕获的 HUP/INT/TERM 时，会尝试恢复完整旧文件集合；原来没有的程序会移除。若恢复失败，备份和锁目录保留，下一次安装拒绝覆盖。

**SIGKILL、断电或文件系统故障不受 shell trap 保护，磁盘可能留下新旧混合的程序。** 应用启动器目前不检查安装锁，因此锁只阻止后续安装，不能阻止启动混合程序。遇到遗留目录时先停止使用 CAYW，并确认没有安装或 CAYW 进程仍在运行：

- 若存在 `.cayw-install.lock/replacing`，该目录保存了完整替换前快照。对四个程序逐一核对：存在 `old.程序名` 时将它复制回同目录临时文件再重命名到 `PREFIX/bin/程序名`；不存在对应备份表示原来没有该程序，应移除该次安装的目标。保留备份，直到四项都恢复并核对成功后才移除锁目录。
- 若没有 `replacing`，在正常文件系统写入条件下替换尚未开始，`old.*` 可能只有部分备份，不要按不完整快照恢复。脚本不提供断电持久性保证；断电或文件系统故障后不能只凭标记存在或缺失判断快照完整，应对照保留的发行包核对。确认安装进程已退出、目标程序仍完整后，再移除这个暂存目录。
- 不确定、缺少应有备份或恢复报错时，不要删除目录后盲目 `--force`。先核对原安装来源并恢复完整的一套程序。安装器不提供数据库降级或跨版本迁移承诺。

发行包内 `BUILD.json` 记录源码提交和构建 feature，`SHA256SUMS` 记录包文件摘要。安装器只复制四个程序，尚不在安装目录保存版本注册表；请保留发行包和清单以便追溯。

需要从源码安装无界面入口时，准备 macOS、Rust 1.95+ 和仓库源码。以下命令在仓库根目录执行，把两个程序装入同一指定目录：

```sh
export CAYW_INSTALL_ROOT="$HOME/.local/cayw-headless"
cargo +1.95.0 install --path crates/cayw-runtime --root "$CAYW_INSTALL_ROOT" --bin cayw --no-default-features --locked
cargo +1.95.0 install --path examples/headless-client --root "$CAYW_INSTALL_ROOT" --bin cayw-client --locked
"$CAYW_INSTALL_ROOT/bin/cayw" --help
"$CAYW_INSTALL_ROOT/bin/cayw-client" --help
```

如需终端交互界面，再执行 `cargo +1.95.0 install --path crates/cayw-tui --root "$CAYW_INSTALL_ROOT" --bin cayw-tui --locked`，随后使用同目录的 `cayw tui`。

Runtime 默认 feature 为空。它独立于 UI、plugin 和 remote，也不需要 VerifyTool 服务。客户端是独立 Cargo workspace，单独保留锁文件。`--root` 指定安装目录，程序位于它的 `bin/` 下。验证记录使用仓外独立安装目录和 `--debug --offline`；上面的日常安装采用 Cargo 默认的 release 构建。

统一启动、具名模型方案和本地插件管理见[本地工作流](local-workflows.md)。无界面入口保持独立；完整发行包额外包含可选的 TUI 与 WebUI。

本地 Client 的工作区与数据根（默认 `~/.cayw`，或显式 `CAYW_HOME`）必须互不包含。因此不能直接把包含 `~/.cayw` 的 HOME 目录作为工作区；需要时把 `CAYW_HOME` 放到项目目录之外且不包含项目的位置。该限制针对本地 Client，不改变完全显式 Headless 的配置路径合同。

## 终端交互界面

发行包也包含现有的 `cayw-tui`。在项目目录启动 `cayw serve` 后，在另一终端进入同一目录运行：

```sh
cayw tui
```

界面自动发现设备上的唯一 Client，并由 Client 路由当前工作区；工作区不保存自己的服务地址或访问码。`cayw tui --workspace DIR` 可以选择其他工作区。`Ctrl+N` 新建会话，输入框中 `Enter` 发送，`Ctrl+X` 取消运行，`Ctrl+Q` 退出界面。退出界面后，独立启动的 Client 继续运行。完整快捷键见 [TUI 说明](../crates/cayw-tui/README.md)。`cayw-client` 保留逐行 JSON 输出，供脚本和自动化使用。

## 默认位置、初始化与可信配置

在 macOS 上，CAYW 默认把运行数据放在 `~/.cayw`。设置 `CAYW_HOME` 可以改用另一个专用根。工作区默认是当前目录；数据库按工作区的规范路径哈希，放在该根下各自的分目录中。不同工作区互不覆盖。

`cayw init` 可以提前初始化，但不是启动前提。使用默认位置且缺少文件时，`cayw serve` 会自动完成同样的初始化：在根目录创建 `config.json`（内容为 `{"permissions":[]}`）和 `ipc.token`，并初始化当前工作区的 SQLite 数据库。已有的私有文件不会被替换。根目录的 `init.lock` 串行处理首次配置和访问码创建；完整文件写入后才发布到正式路径。

没有配置模型时，Client 照常启动并报告 `model_configured=false`。TUI 和 WebUI 也可以打开。创建和查询会话可用；`prompt`、`enqueue` 和 `resume` 在入队前返回 `model_not_configured`，不发送模型请求。启动不会弹出配置向导。要使用真实模型，运行 `cayw conf`。它把方案写入设备上的私有 `models.json`，并把该方案设为当前工作区的选用。可选 `api_key` 直接以明文保存在这个普通本地文件中；留空表示服务不需要认证。`cayw conf` 的默认上下文窗口为 256,000 token。手写配置省略 `context_window` 时，CAYW 按同样的值估算。CAYW 不使用 Keychain、加密或 OAuth，也不会在启动输出、doctor 或 Settings RPC 中回显密钥。可发现的 Client 还会打开主 session 工作区，默认是 `$HOME/CodeAsYouWish`；绝对路径 `CAYW_MAIN_SESSION` 优先。`cayw init` 和 `cayw conf` 不创建这个目录。

`--db`、`--workspace`、`--listen`、`--token-env` 和 `--config` 仍可显式提供，用于精确控制宿主；显式路径不会被默认根替换。省略这些选项时使用默认位置。默认模式发布一份 Client 级 `client.json`，不是每工作区一份连接记录。完整显式提供 `--db`、`--token-env` 和 `--config` 时，服务不读取或创建 `HOME`/`CAYW_HOME` 下的状态，`--config` 是模型配置的唯一来源；本地模型、plugin 和工作区设置不可用，`settings.*` 请求返回 `settings_unavailable`。显式令牌模式不发布自动发现连接，启动信息中的 `token_file` 为 `null`；客户端应显式提供地址和 IPC 令牌环境变量。

下面的详细示例使用一个独立的显式目录，方便重复运行：

```sh
export CAYW_CHAT_ROOT="$HOME/cayw-headless-example"
mkdir -p "$CAYW_CHAT_ROOT/workspace" "$CAYW_CHAT_ROOT/state"
cp examples/headless-client/host.example.json "$CAYW_CHAT_ROOT/host.json"
```

[完整配置示例](../examples/headless-client/host.example.json)设定每个任务最多 8 次模型循环、45 秒总时间、16 次能力调用，以及 256 KiB 能力参数和结果封装的累计 JSON 字节额度。8192 token 是持久会话预算树的额度；新任务、子会话和 Fork 共用这笔额度。Runtime 在模型请求开始前按实际输入字节上界加输出上限预留，并以剩余额度封顶；只有完整成功且用量有效时才按实际报告结算。宿主等待及单次 Host 调用各为 40 秒。示例中的 `hold` 是固定的 `/bin/sleep 30` 测试程序，用于在执行期间取消。注册这个程序不会启动它，也不会授予执行权限。

配置的顶层字段如下。宿主字段省略时采用 Runtime 默认值；真实模型启动必须提供完整 `model` 对象。未知字段、错误类型、零预算、无效程序或无效权限会被拒绝。

| 字段 | 含义 |
| --- | --- |
| `model` | 完全显式 Headless 的单一模型服务配置。包含服务、API、模型、端点、版本，以及可选的上下文窗口、tokenizer 和明文 `api_key`。Messages 接口要求填写单次输出上限，其他接口可省略 |
| `scheduler` | 本机执行名额、全部活动任务容量、优先级提升窗口和首次排队期限；省略时使用下文默认值 |
| `resources` | 同一数据库全部任务的内存声明总额；用于软件准入，不测量或强制限制实际内存 |
| `content` | 可选的权威内容目录、Device 标识和存放限额；必须与模型工作区分离 |
| `budgets.max_turns` | 可选：一个任务内的模型循环次数；不等于用户回合数。省略时不限制 |
| `budgets.max_total_tokens` | 可选：持久会话预算树的 token 上限；准入要求已用量小于上限，每次请求按实际输入字节上界加输出上限预留。省略时不预留、不阻塞，也不改写请求的输出上限。用量未知时按有界预留扣记一次并立即释放占用 |
| `budgets.max_run_time_ms` | 可选：一个任务的总执行时间。省略时不限制 |
| `budgets.max_capability_calls` | 可选：能力调用次数上限。省略时不限制 |
| `budgets.max_capability_bytes` | 可选：能力参数和结果封装的累计 JSON 字节额度。省略时不限制 |
| `budgets.host_wait_ms` | 可选：一次宿主等待上限，包括审批；配置时必须为正且不超过一小时。省略时等到取消、断连或任务期限 |
| `budgets.host_call_timeout_ms` | 可选：一次 Host 调用上限。省略时等到取消、断连或任务期限 |
| `profiles` | 宿主固定的程序、参数、环境、时间和输出限制；当前 JSON 入口只支持 `pipes` |
| `permissions` | 宿主预先允许的精确能力名和完整 JSON 参数；空数组表示调用需要审批 |
| `requests` | 可选的任务能力申请策略和限额；列出精确可申请操作，不直接批准申请 |

`profiles` 的 `kind` 为 `build`、`test`、`check`、`lint` 或 `format`。程序、参数和环境由宿主提供，模型不能用工具参数替换。加载配置不发模型请求，不启动程序；启动 Runtime 时会按同一配置检查实际工作区。

例如，预先允许一次精确范围的读取可以写成：

```json
{"capability":"fs.read","arguments":{"path":"source.txt"}}
```

把它放进 `permissions` 即由可信宿主授予该精确范围的长期配置权限。需要逐次确认时保持 `permissions: []`。每次 `cayw.call` 仍独立经过实际 Host 路径。脚本或模型文字不能替代宿主授权。

需要模型先申请，再由可信宿主确认的项目测试，可在同一配置增加以下内容。`project-test` 必须已经是 `profiles` 中的固定测试程序：

```json
{
  "requests": {
    "permission_policy_id": "local-project-tests-v1",
    "operations": [{
      "id": "project-test",
      "capability": "test.run",
      "arguments": {"profile": "project-test"},
      "permission_binding": "fixed-project-test"
    }],
    "limits": {
      "repeated_valid_threshold": 3,
      "request_lifetime_ms": 90000,
      "evaluation_timeout_ms": 15000,
      "max_grant_lifetime_ms": 45000
    }
  }
}
```

`requests` 是额外的任务授权检查。普通 `permissions` 或逐次审批仍需通过。`operations` 中的参数必须完整匹配；改变 profile 或增加参数不会退回普通权限路径。`limits` 省略字段采用同一个 `RequestConfig` 默认值。首次有效申请即可由可信宿主评估，重复次数只提供提示，不能自动批准。普通零申请任务不消耗终身申请额度；已知结束的申请任务释放活动准入额度，同时保留原记录和授权失效事实。限额可以由可信宿主调整，已有申请继续核对原策略、范围和期限。

宿主通过 SDK 的 `enqueue_with_intent` 或认证 IPC 的 `task.enqueue_with_intent` 记录用户明确的项目测试需求。模型只提交用途、能力缺口、操作编号和参数。可信控制端读取申请后，通过 SDK 的评估票据作决定，或调用 IPC 的 `request.decide`。批准、拒绝、评估不可用、到期、撤销和任务结束各有可查询的状态与原因。IPC 的参数和错误码见 [SDK / IPC 契约](issue1-sdk-ipc-contract.md)。当前 `cayw-client` CLI 没有这些申请控制命令；Rust 宿主或 `cayw_ipc::Client` 直接使用公开接口。

仓内 `task_project_test` 示例演示固定本地 Provider 如何申请运行现有项目测试。它接受项目根目录、绑定 Cargo 编译记录的程序收据，以及全新结果目录。它分别运行 SDK 和认证 IPC，保存配置、原申请、批准记录、Core/Host 事件、实际程序输出和重开结果。编译收据必须绑定实际测试程序的摘要；固定输出本身不能证明测试程序来自当前源码。该示例使用合成模型回复与宿主裁决，实际运行 Host/Device，不属于真实模型证据。完整复跑命令随 #8 验证记录交付。

`max_total_tokens` 由持久模型请求账本执行。每次请求先写入原会话、任务、Attempt 和模型身份。配置上限时，准入要求已用量小于上限；已用量由已结算用量、未知用量扣记和未终结预留组成。每次请求按本次实际发送输入的 UTF-8 字节上界加输出上限预留；输出上限取请求/模型上限与剩余额度的较小值，至少为 1，并写入该次请求的 `max_tokens`。可信宿主明确提高额度后，原会话树可以使用增加的余额；创建新任务、子会话、Fork 或重开数据库不会自行增加额度。未配置上限时不预留、不阻塞，也不改写请求的输出上限。服务报告的实际用量可以高于预留并照实结算。这个设置不构成模型服务端的硬费用上限。

缺失用量记为 `unknown`，部分字段记为 `partial`，输入和输出都明确报告才记为 `reported`。明确的零与缺失不同。错类型、累计下降、计数矛盾或溢出记为 `invalid`；无效用量不会作为结算值，也不会中止响应。成功的 `Done`、合法结束原因、未取消、完整且有效的报告，并且终态成功写入后，按报告结算并释放余量。确定尚未派发的取消，可在持久记录确认后释放该请求未使用的预留。派发可能已经发生、失败、流被丢弃、缺终态、用量缺失/无效/部分或记账失败时，按该请求的有界预留只扣记一次并立即释放占用；记录保留用量未知标志和扣记额度，不把未知写成零。新任务、子会话、Fork、重开数据库或提高配置额度都不能清除这段历史用量，但扣记不会永久阻塞后续请求。可信宿主核对后可用已知零或实际报告替换扣记。

`Runtime::model_requests` 可读取请求身份、预留、每次用量观察和终态。金额没有可信价格来源，保持 `Unknown`，金额和币种均为空；`reported` 不代表账单已结清。模型费用未知与工具的 `outcome_unknown` 分别记录，模型结算不能清除工具未知。真实验收仍需当次授权、单独限定请求数并核对服务账单。

## 连接模型服务和本机 IPC

本地 Client 根据当前工作区的 `model-selection.json` 从设备的 `<CAYW_HOME>/models.json` 选择方案。用 `cayw conf` 生成或替换 `configured` 方案。完全显式 Headless 使用 `--config` 的 `model` 对象。

```json
{
  "model": {
    "service": "magpie",
    "api": "chat_completions",
    "id": "opencode-go/deepseek-v4.1-flash",
    "base_url": "http://127.0.0.1:3425/v1",
    "api_version": "v1"
  }
}
```

以上示例使用免密服务。服务需要认证时，添加 `api_key`。密钥以明文保存在私有普通文件中。`max_output_tokens` 设为正整数时会限制单次模型输出。Messages 接口必填，其他接口可省略。`context_window` 可以设为 1 到 1,500,000 token，省略时按 256,000 token 估算。下表列出服务和 API 的配置组合。实测结果见[四格式矩阵](validation/issue-10-provider-protocols-macos.md)。

| `service` | `api` | `api_version` | `base_url` 示例 |
| --- | --- | --- | --- |
| `openai` | `chat_completions` | `v1` | `https://api.openai.com/v1` |
| `openai` | `responses` | `v1` | `https://api.openai.com/v1` |
| `anthropic` | `messages` | `2023-06-01` | `https://api.anthropic.com/v1` |
| `gemini` | `stream_generate_content` | `v1beta` | `https://generativelanguage.googleapis.com/v1beta` |
| `gemini` | `generate_content` | `v1beta` | `https://generativelanguage.googleapis.com/v1beta` |
| `magpie` | `chat_completions` | `v1` | `http://127.0.0.1:3425/v1` |
| `magpie` | `responses` | `v1` | `http://127.0.0.1:3425/v1` |
| `magpie` | `messages` | `2023-06-01` | `http://127.0.0.1:3425/v1` |
| `magpie` | `stream_generate_content` | `v1beta` | `http://127.0.0.1:3425/v1beta` |
| `magpie` | `generate_content` | `v1beta` | `http://127.0.0.1:3425/v1beta`；仅有本地固定数据覆盖 |

Anthropic 的版本通过 `anthropic-version` 请求头发送，其余版本由所选 API 声明。当前入口只接受表中版本；其他版本不会被静默替换。模型名称必须明确；Gemini 接受模型名称或 `models/名称`。可信宿主可以指定合法 HTTP 或 HTTPS 地址、主机、端口和部署前缀，包括 `localhost`。适配器在该前缀后追加 `chat/completions`、`responses`、`messages` 或 Gemini 的 `models/…:方法` 路径；表中地址只是示例。URL 禁止携带用户名、密码、查询参数或片段。未知字段、矛盾组合和无效输出限制会在读取模型凭据及联网前失败。选定服务/API 不证明任意网关已经兼容；本机固定响应也不能当作官方服务证据。HTTP 客户端读取 `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY` 及其小写形式，并遵循 `NO_PROXY` 绕过名单。HTTP 适配器保留 TLS 证书验证，关闭自动重试和跳转。CAYW 收到 Magpie 的临时限流后，同一模型路由的请求会等到名额恢复。前台模型轮次最多补发一次。

加载模型方案时会校验可选 `api_key` 是否能作为 HTTP 请求头值使用，但不会发送请求。构造适配器时直接使用该字段；省略时不发送模型认证头。宿主仍单独读取 `--token-env` 指定的 IPC 令牌。`--offline` 要求没有选中的真实模型，同时提供两者会被拒绝。`--offline` 使用本机固定响应，不联网；加入 `--demo-authorized` 后才预先授权演示任务的两个精确文件调用。

旧的 `CAYW_PROVIDER_BASE_URL`、`CAYW_PROVIDER_API_KEY`、`CAYW_MODEL` 和 `api_key_env` 都不能选择或覆盖模型。用设备模型列表或显式 Headless 配置指定端点、模型和可选密钥。Rust 宿主可调用 `HeadlessConfig::model()` 和 `ProviderConfig::build()`，将得到的适配器和模型传给原有 `Runtime::open`。没有 `build_with_environment` 兼容入口。通用 `Runtime::open` 的 Provider 注入接口保持不变。

真实模型请求需要本任务的明确授权与预算。以下命令只展示已授权后使用的完全显式 Headless 入口。模型密钥来自私有 `host.json` 的可选 `api_key`；不要把该文件内容、命令输出或访问码复制进验收记录：

```sh
: "${CAYW_IPC_TOKEN:?请先在当前环境提供至少16字节的IPC令牌}"
"$CAYW_INSTALL_ROOT/bin/cayw" serve \
  --db "$CAYW_CHAT_ROOT/state/ipc.sqlite" \
  --workspace "$CAYW_CHAT_ROOT/workspace" \
  --listen 127.0.0.1:4000 --token-env CAYW_IPC_TOKEN \
  --config "$CAYW_CHAT_ROOT/host.json"
```

服务只监听本机回环地址。连接仍需 `hello` 认证。启动输出的 `model_configuration` 包含选中的服务、API、模型、端点、版本、输出限制和 `authentication` 状态，不包含 `api_key`。预算摘要和进程配置名称仍单独输出。`--listen 127.0.0.1:0` 可由系统分配端口，再使用启动输出的实际地址。

启动宿主、创建或读取会话不发模型请求。`prompt` 才启动任务。默认的 `cayw-client` 从数据根的 Client 级 `client.json` 自动发现唯一 Client，再由 Client 路由当前工作区；只有显式 Headless 连接时才需要地址和 IPC 令牌。模型配置和密钥由对应工作区 Runtime 持有。独立 `examples/headless-client` 的 SDK 模式仍要显式提供 `--db` 和 `--workspace`，并允许省略 `model` 对象。创建、查询、审批、取消和恢复命令都不会构造模型适配器。若原数据库使用默认以外的宿主策略，控制命令仍须传入对应的可信配置。SDK `prompt` 在任务入队前检查模型对象。

`cayw serve` 的 IPC 请求等待上限只在配置了任务执行期限时派生，取该期限加 60 秒。配置 `budgets.max_run_time_ms: 900000` 时，派生值为 960 秒。没有配置任务执行期限时，服务不派生请求等待上限，`runtime.health.request_timeout_ms` 返回 `null`，客户端等到任务完成或连接断开。客户端先用一个短连接读取并关闭，再把该值用于执行和观察连接。字段缺失或值为 `null` 时，客户端一直等待。类型错误、零值或不可表示的期限会在任务入队前报错。任务执行期限、Host 调用期限、取消和断连清理继续独立生效。自行编写 IPC 宿主时，宿主应报告自己的实际等待上限；通用 Runtime SDK 的健康信息不推测传输设置。

在默认根和当前工作区下，`cayw-client create` 不需要 `--mode`、`--address` 或 `--token-env`；它读取 Client 级 `client.json`，并使用当前工作区路由。`get`、`prompt` 等命令仍显式传 `--session`。客户端输出逐行 JSON，不提供交互式聊天界面。

需要精确控制连接时，可以继续使用显式地址和令牌。`--address` 和 `--token-env` 必须同时提供；只给其中一个会报错。`--mode ipc` 下省略两者时，客户端自动发现服务；`--mode sdk` 仍要 `--db` 和 `--workspace`。

```sh
cayw_chat() {
  "$CAYW_INSTALL_ROOT/bin/cayw-client" --mode ipc \
    --address 127.0.0.1:4000 --token-env CAYW_IPC_TOKEN "$@"
}
cayw_chat create --label 'Two user turns'
```

从 `result` 行取得实际会话 `id`，设置 `CAYW_SESSION_ID`。客户端输出为逐行 JSON；每行的 `type` 区分事件、任务、结果和错误。完整字段见[客户端说明](../examples/headless-client/README.md)。

## 默认离线演示

没有模型配置时，可以先用固定响应跑通管理服务和客户端。在一个目录启动：

```sh
export CAYW_HOME="$HOME/cayw-demo"
"$CAYW_INSTALL_ROOT/bin/cayw" serve --offline --demo-authorized
```

服务自动初始化根目录、`config.json`、`ipc.token` 和当前工作区的数据库。`--offline` 使用本机固定响应，不联网。`--demo-authorized` 只预先授权演示任务需要的两个精确文件调用：写入 `cayw-demo.txt`（内容为 `headless runtime demo`）和读取同一个文件。其他能力调用仍需审批或被拒绝。

在另一个终端的同一目录创建会话并执行演示任务：

```sh
export CAYW_HOME="$HOME/cayw-demo"  # 与服务终端使用同一个数据根
"$CAYW_INSTALL_ROOT/bin/cayw-client" create
"$CAYW_INSTALL_ROOT/bin/cayw-client" prompt --session "$CAYW_SESSION_ID" --text 'Run the offline demo'
```

`create` 从数据根的 Client 级 `client.json` 自动发现服务，再路由到当前工作区。固定响应模拟模型写出 Luau 脚本，实际文件和权限仍由 Host 执行和检查。它只用于离线演示，不代表真实模型的回答或能力。没有 `--offline --demo-authorized` 时，默认无配置模型返回 `model_not_configured`，不会用固定响应冒充模型回复。

## 两个用户回合与审批

先在工作区准备 `source.txt`，内容包含本次随机产生的标记。该标记不提前放进用户提示。第一回合示例：

```sh
cayw_chat prompt --session "$CAYW_SESSION_ID" \
  --text '通过 Luau 读取 source.txt，将完整内容写入 round1.txt，再根据工具结果报告其中的标记。' \
  --cursor-file "$CAYW_CHAT_ROOT/state/ipc-events.cursor.json"
```

客户端会输出原任务和事件。出现 `approval_requested` 后，核对其能力、完整参数和原任务。用另一终端的同一函数读取并决定：

```sh
cayw_chat get --session "$CAYW_SESSION_ID"
cayw_chat approve --session "$CAYW_SESSION_ID" \
  --approval "$CAYW_APPROVAL_ID" --decision allow_once
```

`CAYW_APPROVAL_ID` 必须来自实际待审批记录。`allow_once` 只允许该次精确操作。`allow_task` 在原任务内复用相同精确范围；不会授权其他参数或下一任务。`deny` 拒绝调用。模型说“已批准”不会产生授权。

第一回合结束后核对 `round1.txt` 的实际字节和模型回答。第二回合继续使用相同会话与游标文件：

```sh
cayw_chat prompt --session "$CAYW_SESSION_ID" \
  --text '继续上一回合：读取 round1.txt，把 continued: 与原文件完整字节直接拼接后写入 round2.txt。冒号后不加空格、换行或其他字节。报告上一回合观察到的同一标记。' \
  --cursor-file "$CAYW_CHAT_ROOT/state/ipc-events.cursor.json"
```

同样逐次核对审批。最后检查两个原任务均完成、两个实际文件和第二回合回答。两个用户回合可能产生多次模型请求。应分别统计，不能把请求数当回合数。

独立 `cayw-client --mode sdk` 的执行者在客户端进程中。另建 SDK 数据库与游标文件，每次调用提供相应宿主配置。执行模型任务时，模型和可选明文密钥来自显式配置；查询和控制命令不会构造模型适配器：

```sh
cayw_chat_sdk() {
  "$CAYW_INSTALL_ROOT/bin/cayw-client" --mode sdk \
    --db "$CAYW_CHAT_ROOT/state/sdk.sqlite" \
    --workspace "$CAYW_CHAT_ROOT/workspace" \
    --config "$CAYW_CHAT_ROOT/host.json" "$@"
}
cayw_chat_sdk create --label 'SDK two user turns'
```

随后用 `cayw_chat_sdk` 执行上述 `prompt`、`get`、`approve` 和检查命令。SDK 的每次调用使用原数据库、工作区和一致的宿主策略；可信配置调整遵守下文的停止与核对条件。独立客户端只使用公开接口，不用 SQL 表控制 Core。

## 取消、事件续读与重开

执行中的 `prompt` 收到 Ctrl+C 后保留原 Task ID。客户端读取该 Task，等到认领后的 Worker、Attempt 和队列围栏可用，再发送完整取消目标。客户端继续等待原任务并读取末尾事件。从另一进程取消时，必须把原 `task` 输出中的 ID 设为 `CAYW_TASK_ID`：

```sh
cayw_chat cancel --session "$CAYW_SESSION_ID" --task "$CAYW_TASK_ID"
cayw_chat tasks --session "$CAYW_SESSION_ID"
cayw_chat audit --session "$CAYW_SESSION_ID" --after 0 --limit 25
```

取消请求、取消确认和 Device 清理各有记录。`cancelled: true` 表示取消已确认。用原任务、原 Worker 和 `processes_stopped` 的 `drained` 记录核对进程清理。工具执行期间取消可能留下 `outcome_unknown`，表示原操作的效果仍待核对。清理确认后，普通会话可以接收新任务，同时保留原任务和未知能力记录。若清理仍待核对，会话会拒绝新任务。每次执行都需要显式提交。

事件通过有界页面读取。只重接观察时，不再次提交 `prompt`：

```sh
cayw_chat events --session "$CAYW_SESSION_ID" --limit 25 \
  --cursor-file "$CAYW_CHAT_ROOT/state/ipc-events.cursor.json"
```

客户端先核对整页游标连续，写出并刷新 stdout 后，再原子保存 `{session_id, after}`。每次 `events` 只读一页；重复调用直到页面为空，才能确认已取完当前后缀。不同会话的游标文件在新任务入队前被拒绝。输出或游标保存失败后，显式重开可能重复显示已经打印的一页，但不会静默跳过未完整处理的一页。

IPC v2 默认每帧最多 64 MiB。服务端将较大的响应按顺序分帧，客户端还原完整响应后再处理。事件页还受 Core 的条数和字节限制。客户端收到事件页过大的明确响应后，会在同一游标将请求条数减半。`events` 命令和 `prompt` 的事件读取共用这一处理。单条事件仍超限时返回错误，游标停在该页之前。分页重读只涉及事件。`audit` 应按最后一条审计游标手动分页。审计游标可以有间隔，事件游标必须连续。

IPC 的执行连接丢失会取消它承载的原执行。客户端报告错误，不自动重连或重发。另起客户端读取原会话、任务与事件。只读事件连接的关闭不会替另一个连接重发任务。

Runtime 进程退出后，用原数据库、工作区和配置重开。`get` 不接管旧执行者。需要恢复时显式调用：

```sh
cayw_chat recover --session "$CAYW_SESSION_ID"
```

恢复先核对原执行者和清理记录。审批前退出可把原任务记为 `interrupted`；可能已执行的操作仍保留未知。`recover` 不清除业务未知，也不重放 prompt。需要核对的会话应由可信宿主通过公开核对接口补充实际证据；此示例 CLI 没有提供通用的核对命令。

## 多会话排队与审批等待

同一数据库上的 Runtime 连接共用持久队列。启动配置可明确设置：

```json
{
  "scheduler": {
    "max_concurrent_runs": 4,
    "max_accepted_tasks": 64,
    "fairness_after_dispatches": 8,
    "max_queue_time_ms": 60000
  }
}
```

上面的 4 个执行名额、64 个活动任务和 60 秒排队期限是显式设置的示例。省略时默认不限制这三项。只设置 `max_accepted_tasks` 时，执行名额与活动任务容量取相同值。`fairness_after_dispatches` 默认为 8。`max_concurrent_runs` 是执行名额 K，`max_accepted_tasks` 是全部活动任务容量 C，C 必须不小于 K。活动任务包含排队、执行、审批等待和清理待核对的任务。同一 Session 只接受一个活动任务。超出已配置的 C 返回 `queue_full`，同一 Session 重复入队返回 `busy`。

`fairness_after_dispatches` 是提升窗口 A，允许 1..100000。可信宿主可通过 Rust `enqueue_scheduled` 或 IPC `task.enqueue_scheduled` 固定 `low`、`normal`、`high` 优先级。普通入队采用 `normal`。模型文字和工具参数不能设置优先级。

`enqueue` 只保存任务。调用 `resume` 后才进入可执行队列；重开数据库不自动执行。显式 `recover` 确认原执行者已停止后，会解除尚未开始 Attempt 的旧认领并递增围栏，同时保留原任务、输入、优先级和公平位置。该任务再次显式 `resume` 前不参与派发，但继续占用 C。已取消的旧认领在恢复时只记录一次取消终态。未提升的就绪任务按优先级从高到低、相同优先级按就绪顺序派发。一个就绪任务等待了 A 次其他派发后会提升；已提升任务按原就绪顺序派发，后来任务不能排到它们前面。在任务持续可执行、执行名额持续释放的条件下，其他派发越过次数至多为 A + C - 1。并发新提交不会增加这个上界。这里按派发次数判断，不承诺固定等待毫秒数。

`max_queue_time_ms` 限制首次准入的排队时间。审批后恢复、模型后续轮次和新的能力调用共用原任务的总时间、调用和输出预算，不重新获得预算。

可信宿主可在停止同一数据库上的其他 Runtime 后，调整调度和资源配置。如果只移除执行数、活动任务数或内存声明限额，原任务可以继续保留在队列中。其他变更须等活动任务结束并完成清理。重开本身不接管旧执行，不清除未知效果或清理占用。

审批等待时，只有没有活动模型请求、全部代码单元都停在执行前的审批边界，且该任务没有活动进程、未结束的终端或需要核对的进程/终端记录，任务才会归还执行名额。`exec_command` 已返回不表示后台进程已停止；后台进程仍运行或终端输出尚未读完时，任务继续占用原名额。安全归还名额后 Task 状态为 `waiting_approval`，`holds_slot=false`。Task、Attempt、Worker、围栏和独占执行归属保留。允许或拒绝后，原任务进入新的就绪轮次，重新取得名额后才把结果交回代码单元；取消直接进入停止和清理路径。其他代码单元仍执行时，审批等待不会提前归还该任务的名额。

Rust `scheduler_page(after, limit)` 和认证 IPC `runtime.scheduler` 返回相同的查询结果。`limit` 为 1..1000；Rust 调用显式传入该值，IPC 省略时采用 100。`after` 使用上一页的 `next_after`。页面按任务受理顺序列出全部活动状态，不是下次派发顺序。页末任务结束后，它的 ID 仍可作游标；读到 `next_after=null` 才表示该次遍历已到末尾。任务在遍历期间可以继续变化，页面不冻结整个队列。

每条任务包含 `state`、`holds_slot`、原执行身份、`priority`、`ready_order`、`ready_since_dispatch`、`dispatches` 和错误原因。`dispatch_count` 是持久派发总数。`draining` 表示停止新执行，但清理或记录仍需显式恢复；`holds_slot` 明确它是否保留原执行名额。已经安全归还名额的审批任务，后续记录失败仍占 C，但不会凭空占用另一个任务的名额。`outcome_unknown` 是终态历史，保留原操作和未知结果供核对。原执行确认清理后，普通会话可以接收新任务。清理仍待核对时，原执行继续占用它持有的名额。

当前 `cayw-client` CLI 没有调度控制命令；可信 Rust 宿主或 `cayw_ipc::Client` 使用上述公开接口。审批、取消和结果继续核对原 Task/Attempt，不按 Session 名称替换执行身份。

## 本机资源与权威内容

可信宿主可以在同一启动配置中设置资源总额，并启用独立的内容目录：

```json
{
  "resources": {"max_declared_memory_bytes": 1073741824},
  "content": {
    "directory": "/absolute/private/cayw-content",
    "device_id": "local-device"
  }
}
```

上面的 1 GiB 是显式配置的示例。省略 `resources` 时，所有任务的内存声明总额只受持久计数器的存储范围约束。设置总额后，同一数据库的所有 Runtime 连接按同一数值核对内存声明。这个数值只用于准入。实际内存分配由操作系统管理。Rust `enqueue_with_resources` 和认证 IPC `task.enqueue_with_resources` 同时记录输入、意图、优先级和 `TaskResources`。其中 `declared_memory_bytes` 省略时为 0，表示没有预留声明。超过总额的申请在创建任务前拒绝；余额不足的就绪任务等待，并保持原队首规则。审批安全等待归还执行名额时同时归还声明，再次准入时重新核对。清理或持久记录未确认时保留原名额和声明。

`runtime.resources` 与 Rust `resources()` 查询配置、当前声明及能力矩阵。CPU 配额、实际内存硬上限、GPU 分配或隔离、I/O 带宽限制均不支持。明确设置 `hard_memory_limit_bytes`、`cpu_quota_percent`、`io_bandwidth_bytes_per_sec`（即使为 0），或非零 `gpu_units`，会在入队前拒绝。进程输出字节和运行时间使用原 Host/Device 的软件预算；耗尽后取消原执行并等待清理。它们不代表 CPU 时间或磁盘带宽限制。查询不输出无法测量的零值。

`content` 省略时不公布内容工具。启用后，模型通过同一 Luau/Host 路径调用 `content.read` 和 `content.put`。两者只接受逻辑名称和 `scope`，归属固定为当前 Session 或当前 Task。`scope` 默认 `session`，也可为 `task`。名称使用 1–64 个 ASCII 字母、数字、`_`、`-`，不能传目录、路径或其他会话身份。读取不存在记录返回 `null`；损坏或缺失对象返回错误。

新建参数示例为 `{"name":"note","text":"local text","expected_version":0}`。更新前先读取，再同时传回原 `record.version` 和 `revision_hex`，字段名分别为 `expected_version`、`expected_revision`。新建不能带 revision，更新必须带完整的小写十六进制 revision。发生冲突时返回实际 revision，不覆盖新版本。单次模型写入最多 64 KiB UTF-8 字节，并继续受总能力字节预算和内容配额限制。每次读取和写入都需要精确授权或可信审批；配置目录不自动授予模型权限。

内容目录必须使用绝对路径，不含符号链接，并与工作区互不包含。新目录按私有权限创建；已有目录可被组或其他用户写入时明确拒绝，不自动修改权限。可信宿主可在安全停止后，为此前未启用内容的数据库启用内容，也可为同一原目录和 Device 提高配额。调整需与并存实例协调，旧句柄不能继续按不同限额运行。已经绑定的目录身份和 Device 继续核对；替换目录、删除原目录或换 Device 不会创建替代内容库。绑定可能早于整个 Runtime 打开成功，后续初始化失败不撤销已提交的事实。

可信 SDK `content_inspect(session, task?, name)` 和认证 IPC `content.inspect` 可在恢复时只读检查实际内容。`task_id` 若提供，必须属于该 Session。检查不授予模型跨会话读取权限，也不结清未知操作。SDK 使用非阻塞锁；锁忙返回 `Busy`。模型调用等待同一锁时可取消；获得锁后的有界同步磁盘提交会运行到已知结果，没有脱离任务的后台写入。

权威记录保存在本机内容目录的 `state.json`，正文保存在 `objects/<sha256>`。目录句柄在打开后保持固定。临时文件不作为权威，完整版本及摘要用于冲突和完整性检查。宿主在提交窗口退出后，必须先核对原身份及实际状态；已提交内容不再写一次，效果未知继续阻止新任务，直到可信核对完成。进程强杀验证不等于断电安全，也不提供多文件同时可见的事务。

默认 IPC 单帧为 8 MiB。通过库直接写入的较大正文可能由 SDK 完整读出，而 `content.inspect` 的完整响应超过 IPC 帧限额。此时返回 `response_too_large`；这是已知的传输失败，不代表内容丢失或写入结果未知，连接可继续查询，也不能据此再次执行写入。当前接口没有内容分块读取。`cayw-client` CLI 没有新增资源或内容控制命令，可信 Rust 宿主及 `cayw_ipc::Client` 使用公开接口。

## 固定响应回归

从仓库根目录运行。两个路径必须指向实际安装的程序，`--out` 必须是全新目录：

```sh
python3 -I scripts/validate-headless-chat.py \
  --runtime "$CAYW_INSTALL_ROOT/bin/cayw" \
  --client "$CAYW_INSTALL_ROOT/bin/cayw-client" \
  --out "$CAYW_CHAT_ROOT/offline-run-001"
```

脚本通过同一 `model` 对象为 SDK 和 IPC 配置本机 HTTP 固定响应服务，覆盖两个用户回合、实际文件、逐次审批和拒绝、流式取消、执行中的固定程序取消、连续游标、进程重开，以及 IPC 的认证、版本、参数、执行断连和审批前退出恢复。它只在隔离的显式配置中写入专用假密钥，并向子进程提供测试 IPC 令牌；它不继承本机模型环境，也不调用 Magpie。预期为 18 次合成模型请求，真实请求为 0。服务/API 选择的本地回归还见 `crates/cayw-runtime/tests/provider_config.rs` 和 `provider_cli.rs`。`provider_transport.rs` 使用隔离子进程，检查实际部署前缀、环境代理、`NO_PROXY`、禁止重试和禁止跳转。独立客户端的 `tests/provider_config.rs` 检查无认证模型与查询、审批、取消路径。固定数据、回环 HTTP 与真实服务验收分别记录。

每次结果保存 HTTP 请求与固定响应、实际配置、客户端命令、逐行事件、原任务、文件摘要、取消时间及 Device 清理记录。固定模型响应验证产品执行链；它不能证明真实模型会正确规划任务。真实验收还须绑定实际网关版本、授权和请求预算、完整输入、响应模型、消息与工具配对、外部结果、用量及失败成本。

首个协议的入口参考：[Magpie 集成说明](https://github.com/yetone/magpie/blob/main/docs/integrating.md)、[Cargo 安装命令](https://doc.rust-lang.org/cargo/commands/cargo-install.html)。这些文档不能替代本次实际网关版本和真实运行记录。
