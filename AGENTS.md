# AGENTS.md

本文件为在本仓库工作的 AI 编程助手提供指引。

## 仓库概况

CAYW（Code As You Wish）是正在开发的开源、Rust 原生、模块化 Agent 运行时。项目愿景是让模型通过代码组织工具，在用户明确的权限和预算内完成任务，让用户始终掌控执行过程。核心可独立运行，模型、工具、设备、界面与插件按需组合；建设目标是让任务执行可追溯、可取消，并在中断后核对记录再恢复。workspace 成员和 feature 以 Cargo 清单为准。

**首发只面向 macOS。** 不为 Windows、Linux 做适配、探针、环境排查或测试，也不以其缺口阻塞首发；后续支持由 [Issue #19](https://github.com/changw98ic/CAYW/issues/19) 跟踪。例外：CI 另有 Ubuntu Linux 任务，只验证 Rust 工作区在 Linux 上的 fmt、`check --all-targets`、`clippy -D warnings` 与 `test`；进程身份（`/proc/<pid>/stat` 的 PID + 启动时钟滴答 + 进程组）及其清理/恢复测试在 Linux 实际运行。这不等于 Linux 桌面产品支持：PTY、Git 读能力及其余标为 macOS 的测试仍只在 macOS 验收。macOS 内未实际执行的架构或场景标为“未验证”，不外推。

- **进度不写在本文件。** 各 Issue 的状态见 `docs/development-map.md`，以 GitHub Issue 为准；各次验收记录在 `docs/validation/`，每份只证明自己记录的源码、平台和场景，判断最新代码须重新运行命令并核对原始日志。
- **已有实现不等于 Issue 验收。** 不要把局部测试写成整个功能或所有 macOS 架构通过，也不要把已有实现写成“尚未实现”。
- 不要为了“占位”创建空 crate、空目录或空的架构骨架；只在交付真实可运行能力时加代码。
- 不复制 WinWinCode / CodePatchBay 的旧代码；可借鉴分析过的设计，但代码和许可证不自动继承。
- 最终运行和依赖中不得包含 Codex；普通开源依赖可以使用。

## 代码地图

一行一个 crate，写的是职责，依赖方向以 `docs/architecture.md` 为准，接口细节看各自 `crates/*/README.md`。

- 模型与 Agent：`cayw-ai`（消息、流式 Provider 接口、OpenAI Chat 适配）· `cayw-providers`（OpenAI Responses、Anthropic、Gemini 适配）· `cayw-agent-types`（`AgentEvent`/`ToolResult` 共享合同）· `cayw-agent`（内存态 Agent 循环、工具、队列、事件订阅）。
- 持久内核：`cayw-core`（SQLite Session、事件游标、执行租约、v4 协议）· `cayw-queue`（Task 身份、优先级/公平准入、资源预留、取消）· `cayw-requests`（Task 级能力申请与宿主评估）· `cayw-cells`（持久 Luau cell，唯一 `execute_code` 入口）。
- 执行与宿主：`cayw-codemode`（Luau 沙盒编排宿主能力）· `cayw-host`（权限闸门、审计、命名进程 profile、外部能力；`test.run`/`check.run` 在这里）· `cayw-workspace`（有界文件树、多文件变更日志、只读归档；不是权限边界）· `cayw-device`（本机进程与资源准入）· `cayw-data`（纯数据能力）。
- 宿主接入：`cayw-bridge`（MCP/Skill 来源注册表）· `cayw-sources`（本地 MCP stdio 与 Markdown Skill 来源）· `cayw-plugins`（Native/External plugin、工作流决策与观察）· `cayw-pi-compat`（可选 Pi→CAYW 兼容映射）。
- 运行时与通信：`cayw-runtime`（集成以上组件的无头 Runtime 与本机 IPC 服务）· `cayw-ipc`（认证 loopback RPC，v2 帧）· `cayw-remote`（可选 Device 出站中继）· `cayw-content`（Device 本地内容库与加密备份）。
- 界面（Client plugin）：`cayw-tui`（终端界面）· `cayw-webui`（浏览器界面）· `cayw-visual-editor`（可选可视化源码编辑器）· `cayw-panel`（侧栏/底部面板与文件查看器注册）。
- 观测与反馈：`cayw-trace-debug`（Trace 图与节点重放调试插件）· `cayw-run-inspector`（重试/恢复路径、耗时、会话比较）· `cayw-context`（上下文/token/费用视图）· `cayw-plannotator`（批注反馈绑定 Session 与文件版本）· `cayw-artifacts`（HTML 产物与宿主动作协议）· `cayw-codeintel`（文件/符号版本桥）· `cayw-output-filter`（命令输出过滤与原文双入口）。
- 外部信息：`cayw-web-access`（`web.search`/`web.fetch`/`web.extract`）· `cayw-vision`（本地像素工具、OCR/视觉问答路由与缓存）。
- 测试工具：`cayw-verify-tool`（离线 SDK/IPC 故障验证，不是运行依赖）。
- 仓库脚本：`scripts/validate-*.{py,mjs}` 是验收脚本；`scripts/trace_check.py` 离线检查事件记录（收工前是否跑过测试、未核对的 `outcome_unknown`、连续重复失败）；`scripts/swebench_regress.py` 是固定五题回归集（默认 dry-run）。

## 工作规矩

- 发现 flake 就当 bug 修：复现、找根因、修代码或测试本身，不靠重跑碰运气。
- 不许删除测试、`#[ignore]` 测试或放宽断言来让 CI 变绿；确需改断言时说明原断言为何错误。
- Magpie 只用于端到端（E2E）验证，不拿来替代单元或集成测试。
- 真实模型调用每次都要单独授权；CI 和普通 `cargo test` 不调用模型。
- 同一处连续失败三次就停下来，整理现象和已尝试的做法交给人，不继续盲试。
- 已知坑和经验见 `docs/lessons.md`；新坑修完后补一条。

## 开发命令与内核边界

需要 Rust 1.95+。在仓库根目录执行：

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run -p cayw-agent --example offline --locked
```

单个测试可用：

```sh
cargo test -p cayw-agent --test agent model_tool_model_loop_preserves_events_and_history
cargo test -p cayw-agent --test http_loop actual_http_adapter_and_agent_complete_tool_round_trip
cargo test -p cayw-ai --test contracts validation_is_strict_and_local_only
```

`cargo fmt` 需要 rustfmt，`cargo clippy` 需要 Clippy。当前开发机默认 stable 没有 Clippy，但已安装的 `1.95.0` 工具链有，可执行 `cargo +1.95.0 clippy ...`。如 PATH 没有 Cargo，可在命令环境中加入 `$HOME/.cargo/bin`；不要误判为 Rust 未安装。

真实模型检查是独立示例：`cargo run -p cayw-agent --example magpie --locked`。需先获当次真实调用授权。免密本机服务无需设置 `MAGPIE_API_KEY`；需要认证的服务通过该环境变量传入密钥。可选 `MAGPIE_BASE_URL`（默认 `http://127.0.0.1:3425/v1`）和 `MAGPIE_MODEL`（默认 `opencode-go/deepseek-v4.1-flash`）。普通 `cargo test` 不会运行它。配置和已验证范围见 `docs/validation/rust-pi-core-magpie.md`；不打印凭据，不将中途取消的用量零值当作零费用。

- `cayw-ai::Provider` 接收请求和取消令牌，返回可消费的事件流；错误必须有终态。HTTP 适配不读取本机模型凭据，默认不重试或跟随跳转。
- `cayw-agent::Agent` 维护内存中的历史；`AgentControl` 可在运行中读取快照、插入消息和取消。事件订阅按注册顺序等待；回调不要等待同一次运行的 `wait_for_idle()`，以免等待自身。
- 工具全部由宿主显式注册。参数严格校验，不隐式转换；有转换需要时实现工具自己的 `prepare_arguments`。工具可以进度更新，整批结果按调用原顺序入历史。
- `outcome_unknown` 只表示副作用结果不明，不能被改写成取消、失败或成功。保留原始记录和工具调用配对；中断后等待实际执行清理完成，再允许后续任务，不把不明结果变成永久 Session 冻结。
- `cayw-agent` 的运行 Future 被 Drop 时会取消令牌并释放其内存运行状态；这不证明外部副作用已撤销。持久化 Runtime 必须另外核对 Core/Cells/Requests 记录和原执行者身份，等待 Device 清理确认后才能释放执行名额；清理或持久化失败时保留未知状态，不自动重放。
- Core 协议/存储当前为 v4（流式增量事件与完整检查点分离，旧库事务迁移并保留原始证据）；`cayw-ipc` 的帧协议当前为 v2，新增同一响应的有序分帧传输。这是不同层的版本，不能为统一数字而修改。Core 能力序号从 0 开始，Cells 从 1 开始，转换必须检查边界。
- Workspace 执行器本身不是权限边界，不能直接暴露给模型；经 Host 完成严格校验、授权、调用开始、预算和终态记录后再执行。`fs.grep`/`fs.glob`/`code.outline`/`code.diff_hunks` 只有这一条实际分发路径。
- 根目录句柄固定工作区；路径被重命名后不能重新按外部路径打开来换根。Unix 进程组不等于安全沙箱；macOS 的 PTY 与进程清理按对应 Issue 验收。Windows Job Objects 不在当前首发范围。

## 文档分工

- `README.md`：面向使用者与开发者，介绍项目自身的愿景、核心思路、运行示例与文档入口；不堆放项目来源或替代关系、Issue/PR 流水账、内部验收细节或具体模型测试结果。
- `docs/architecture.md`：组件职责与依赖方向、部署形态、身份与生命周期、执行/恢复/权限约束。改动组件边界或执行语义前先读它。
- `docs/issue1-sdk-ipc-contract.md`：公开 SDK 与 IPC 的身份、事件游标、错误、版本和断连约定；各包边界见 `crates/*/README.md`。
- `docs/memory-context-work.md`：主 session、WorkItem、记忆、上下文压缩、审批询问、Git 恢复点与主动工作的目标设计；不记录进度。
- `docs/development-map.md`：21 个 GitHub Issues 的分阶段路线图（A–E 及后续平台支持）、硬依赖表和 mermaid 依赖图。
- GitHub Issues（https://github.com/changw98ic/CAYW/issues）：每个任务功能范围、交付和验收的权威来源；平台范围以本文件的首发决定为准。路线图维护依赖、阶段、入口及本地状态，远端 Issue 未同步时须明确说明。
- `docs/validation/`：各次验收的命令、环境和结果记录。
- `docs/lessons.md`：从验收记录提炼的已知坑与经验，只写可复用的教训。
- `AGENTS.md`（本文件）：开发命令、架构与证据规则；不记录 Issue 进度或测试数量。

修改路线图时：
- 依赖表和 mermaid 图必须同步更新；新增依赖前确认目标 Issue 存在且不形成环。
- 取消或拆分任务时同步修正所有相关链接，不留悬空引用。
- 状态只有在对应交付和可复跑验收证据完成后才能从“计划”改为“已完成”。
- `README.md` 只提供路线图入口，不重复维护 Issue 状态和内部推进顺序；交付优先级与依赖关系在路线图中说明。

## 架构约束与后续方向

- **Headless Core 为中心**：Core 独立运行，不依赖 UI、Server、VerifyTool 或任何 plugin。TUI / WebUI / Server 可单独安装；StrongFlow / JEv / Fusion / Observer 及第三方扩展统一称为 plugin，都可插拔，普通 Chat 不依赖它们。
- **macOS 本地产品只有一个 Client**：一台设备共享 Client 的 IPC 地址、访问码、连接、重连、工作区路由和进程监管。工作区保留独立目录、SQLite、Runtime、Session、模型选用、MCP/Pi 实例和架构 plugin 启用关系，但不能持有独立 Client 连接状态或 plugin 进程生命周期。TUI 与 WebUI 始终经唯一 Client 路由。
- **本地启动不依赖模型配置**：没有模型时 Client、TUI 和 WebUI 仍能启动，也能创建和查询 Session；第一次执行 `prompt`、`enqueue` 或 `resume` 才返回 `model_not_configured`。`cayw conf` 是唯一交互式首次配置入口。模型方案每台设备一份（`<CAYW_HOME>/models.json`），各工作区（含主 session 工作区）选用其中一个；工作区只保存方案选用，不读取或迁移旧配置。完全显式 Headless 只使用显式 `--config`，不读取本地 Client 状态。模型密钥是可选明文 `api_key`，公开输出不得回显。
- **先夯实 Stage A，#6 全链不抢跑**：先按路线图补齐 Stage A 底座（SDK/IPC、验证基线、Luau、Device、预置 CodeMode）的验收，再做 #6 的真实模型、统一权限、持久化和取消全链；早期原型或单项测试不能替代这些交付。
- **CodeMode 是统一工具编排入口**：优先用 Luau 实现（Monty 只作可选对照），底层由受控的 Rust 能力执行；所有执行路径共用权限、调用配对、取消和预算。
- **模型 auto 审批**：本地 Client 使用 `ModelAuto`，模型通过 CodeMode 的 `approval.pending`、`approval.decide` 和独立的 `capability.decide` 决定原操作，不要求用户人工审批。SDK 默认 `Explicit`，由调用者决定。操作许可、执行结果与用户验收是不同事实，不能互相代填。Git 恢复点用于误删误改恢复，不是审批前置条件。
- **记忆、上下文与主动工作**（目标设计，见 `docs/memory-context-work.md`）：主 session 是默认工作区 `~/CodeAsYouWish`，状态仍在 `CAYW_HOME/workspaces/<目录摘要>/`，不另建数据根；上下文管理是 Runtime 内置组件，不是 plugin；不设用量上限；用户要求忘掉后以后不再使用，不擦日志；Git 恢复点使用 CAYW 私有快照仓库，不在用户目录创建 `.git`，也不读写用户仓库。
- **默认不向 Agent 暴露 Bash/Shell/Node/Python 通用执行入口**。常规文件、检索、Git、构建/测试需求由预置 CodeMode 能力覆盖；真实缺口按任务申请开放（#8），申请次数不能自动授权。这条限制只针对 Agent 的工具暴露，不限制开发本项目时使用的工具链。
- **Session 与 Worker 解耦**：Session 是持久逻辑，Worker 是可更换的执行者。恢复时先核对 unknown 副作用，不能盲目重放。
- **plugin 同时按角色和实现方式分类**：Client plugin 包括 TUI、WebUI；WorkspaceArchitecture plugin 包括 StrongFlow、JEv、Fusion、Observer 和本地 External 架构 plugin。所有 plugin 进程由唯一 Client 启停和监管，架构 plugin 仅按工作区启用，不能绕过 Client 直连工作区。可信 Native plugin 通过 Cargo feature 静态链接（`cayw-plugins`）；External plugin 通过独立进程 IPC 接入（进程隔离不等于安全沙箱）。plugin 不能直接读写 Core 数据库，不能绕过审批、调用配对、取消和预算。普通架构 plugin 不绑定或冻结普通 Session；StrongFlow 保留专用 binding、冻结、恢复和显式 Fork 合同。卸载必须等待原 supervisor 和外部进程确认退出；清理未知时不自动重启或重放。
- **VerifyTool 是测试工具**（`cayw-verify-tool`），运行真实 SDK/IPC/Host 路径做验证，不是 Core 运行依赖。
- **MCP / Skills 由宿主统一接入**，Core 不重复创建 loader 或 MCP 连接；CodeGraph 等持久代码索引、跨文件语义分析和外部 search 由宿主提供。Workspace 已有有界文本检索与 Rust 单文件语法大纲，不能把它们称为完整语义索引，也不能在 Core 再建一份。
- **StrongFlow plugin 卸载后**：已绑定的 Session 提示不可用并保持冻结，只提供由用户确认的显式 Fork 转换，不能静默绕过。
- **Device 持有权威内容**；可选 Server 下 Device 只出站连接，无需入站端口。

## 证据与授权约束

- 结项看交付和可复跑验收，不以文档完成或模型自报代替。证据需绑定源码/构建、配置、平台、输入、权限和实际结果。
- 不写固定毫秒级的脆弱 CI 断言。
- fixture/合成数据与真实 Provider/任务证据分开记录。真实模型调用或付费测试需要明确授权，默认不运行。
- 本项目使用 Apache License 2.0（`LICENSE`）。引入第三方依赖或借鉴代码时确认其许可证与 Apache-2.0 兼容。
- 不更改许可证、仓库权限、旧仓库状态、网站或外部自动化，除非任务明确授权。
