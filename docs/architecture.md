# CAYW 架构

[项目说明](../README.md) · [开发路线图](development-map.md) · [SDK / IPC 契约](issue1-sdk-ipc-contract.md)

## 文档范围与职责

CAYW 定位为 Rust 原生、模块化的 **Agent OS kernel**：这是用户空间的 Agent 运行基础设施，负责模型循环、工具编排、会话状态、执行归属和恢复。这里的 kernel 描述 Agent 的共同运行底座，不包含操作系统内核、驱动或硬件虚拟化承诺。

本文描述组件职责、依赖方向与架构约束。各任务的交付进度、阶段划分与 Issue 状态由[开发路线图](development-map.md)和对应 GitHub Issue 维护；验收命令、源码差异与通过范围留在 `docs/validation/`。本文不重复路线图状态，也不以文档描述代替验收。

“当前/已有”表示已核对的源码或历史证据；“目标/必须/不能”等描述架构约束，不自动表示对应实现已完成。尚未完整验收的能力以对应 GitHub Issue 为准。已有代码不能写成“全部未实现”，包名、示例或历史测试也不能作为全部功能通过的证据。

## 目标与非目标

目标是提供可独立嵌入的 Headless Core：通过 API 完成流式多轮 Chat、统一工具执行、审批、取消、持久化和核对后恢复。Session 与可更换执行者解耦；同一底座服务 SDK、TUI、WebUI、远程接入和可选工作流。首个真实闭环先落实一个协议，再逐步扩大 Provider 支持。

Core Only 的完整真实模型闭环是 [#6](https://github.com/changw98ic/CAYW/issues/6) 的目标，需先夯实 Rust pi 内核和 Stage A 的 SDK/IPC、验证、Luau、Device、预置 CodeMode 能力。当前离线实现与有限原型不替代该验收。审批只建设满足主链的必要能力，不先叠加通用框架；身份、权限、调用配对、幂等、取消和预算是必需约束。

本架构不要求先部署 UI、Server、VerifyTool 或 plugin，不承诺所有协议、设备和存放档位一次完成，不引入重复 loader、重型内核索引或无约束 Shell。最终运行和依赖不包含 Codex；普通开源依赖允许。可借鉴 WinWinCode/CodePatchBay 的设计与适配经验，代码和许可证不自动继承。项目继续使用 [Apache License 2.0](../LICENSE)。

## 组件职责与依赖方向

“Headless Core”是产品能力边界，不等同于单个 `cayw-core` crate。`cayw-core` 保存持久事实和状态契约，`cayw-runtime` 将它与 Agent、Cells、Host 等组合成公开运行入口。根 [Cargo.toml](../Cargo.toml) 是实际包与依赖的依据。

| 组件 | 职责 | 依赖与边界 |
| --- | --- | --- |
| `cayw-ai` / `cayw-providers` | 消息、模型请求/流事件、参数声明与协议适配 | 不负责设备权限、Session 权威状态或 UI |
| `cayw-agent-types` | 跨组件的 Agent 事件与工具结果 | 只保存已有数据类型和构造器；依赖 `cayw-ai`，不是独立磁盘格式；Agent 原路径重导出同一类型 |
| `cayw-agent` | AgentLoop：历史、模型流、工具批次、steering/follow-up、取消 | 消费 Provider 与宿主注册工具；自身历史在内存中，不冒充持久化 Runtime |
| `cayw-queue` | 持久 Task 身份、状态、优先级、公平顺序、取消目标和资源准入 | 不依赖 Runtime、Host、Device 或 Agent 执行实现；跨组件锁、授权和清理仍由 Runtime 协调 |
| `cayw-core` | Session、Attempt lease、事件日志、执行/调用/审批事实与核对 | 对执行写入检查完整 lease；不加载 UI、Server 或外部代码索引 |
| `cayw-runtime` / `cayw-ipc` | 公开 Rust 入口、调度与生命周期协调；本地传输；macOS 本地产品的唯一 Client 与工作区路由 | Core Only 继续使用显式 Runtime；本地 TUI、WebUI 和工作区 Runtime 统一经过一台设备上的唯一 Client，不另建工作区连接管理器或 IPC 专用执行器 |
| `cayw-codemode` / `cayw-cells` | Luau 编排、分段 cell、输出、会话值、执行记录与共享读协调 | 通过宿主能力接口调用 Rust，不自带环境文件/进程/网络权限 |
| `cayw-host` / `cayw-workspace` / `cayw-data` | 授权、审计和预算后分派文件、检索、数据、Git 与配置好的进程能力 | Workspace/Data 执行器本身不是模型权限边界，不能另作旁路暴露 |
| `cayw-device` | 进程树归属、交互进程、停止确认、资源记账和准入底座；可选用 `srt`（sandbox-runtime）包装启动 | 本地执行不依赖远程 Server；进程组不是安全沙箱，OS 沙箱只覆盖显式接入的启动路径（见[安全说明](security-sandbox.md)） |
| `cayw-requests` | 长尾能力申请、可信评估、精确任务授权与撤销 | 申请本身不执行、不自授权；仍经过原 Host/Device |
| `cayw-bridge` | 宿主已有 MCP/Skills/搜索能力的目录、来源快照和调用桥接 | 不在 Core 再创建连接或 loader |
| `cayw-plugins` / `cayw-content` / `cayw-remote` | plugin、Device 内容存放/备份、远程绑定路由 | 各自边界与局部实现分开验收；不成为普通 Chat 的强依赖 |
| `cayw-tui` / `cayw-webui` / `cayw-verify-tool` | Client plugin、浏览器入口与验证消费者 | 本地 TUI/WebUI 由唯一 Client 启停和监管，并经 Client 路由到工作区；Runtime 不反向依赖这些消费者，VerifyTool 仍可直接消费公开接口 |
| `cayw-visual-editor` | HTML/CSS、Vite React 与 Vue 3 页面的可选编辑应用；源码映射、预览和直接操作 | Rust 持有草稿与源码权威，保存通过 Host 公开接口执行文件权限、调用记录和摘要核对；可选 Node 进程解析 JSX/TSX/SFC 并启动 Vite，Core 不依赖编辑器 |
| `cayw-codeintel` | 工作区相对路径、内容摘要、文件版本与符号位置 | Host、Editor 与 Trace 可注入同一个进程内共享实例；轻量大纲不等于完整跨文件语义索引 |
| `cayw-output-filter` | 固定进程 profile 的显示过滤与原文引用 | 原文通过宿主注入的内容接口保存；过滤不改变进程实际终态 |
| `cayw-context` / `cayw-run-inspector` | 从模型请求账本、Core 事件生成上下文和运行过程视图 | 派生展示，不另建执行权威或伪造缺失费用 |
| Observer | 启用 `plugins` 的本地 Client 把派工子任务的终态转发到固定只读会话 `cayw-observer`。会话事件保存任务身份和状态，标记失败与结果不明 | 复用原任务回执和 Core 会话事件。队列满时记录漏报，任务继续执行 |
| `cayw-trace-debug` | 可选本机调试插件应用：按 Session 游标消费认证 IPC 事件，维护自己的追踪文件与网页，并对捕获的 Luau 节点本地重新求值 | 经认证 IPC 消费 Runtime 事件，不直接读写 Core 或 Cells 数据库；复用 `cayw-codemode` 求值，但重放执行器不持有真实 Host/Runtime 写接口；Runtime 与普通无界面任务不依赖它 |
| `cayw-panel` / `cayw-plannotator` / `cayw-artifacts` | 面板登记、带来源的批注与产物动作 | 界面通过公开 Runtime 接口提交动作；批注不成为授权 |
| `cayw-web-access` / `cayw-vision` | 宿主显式启用的网页与图像能力 | 调用沿原 Host 权限和预算执行；存储由宿主注入，不反向依赖 Runtime |
| `cayw-pi-compat` | 可选外部扩展适配 | 与 Runtime 共用 plugin 目录和 Bridge；Node 只用于显式启用的适配器，当前 npm 范围限于固定版本的 hello 工具 |

依赖从接入方指向公开接口，再由 Runtime 组合运行底座。Host 实现 CodeMode 的能力接口，Runtime 注入实际实现；接口调用不要求 CodeMode 反向依赖具体 UI 或某个 MCP 客户端。可选 Native plugin 由 Cargo feature 决定编译组合，External plugin 由宿主通过 IPC 注入。模型响应中的工具或 plugin 名称不能新增依赖或授予权限。

本地 Agent 循环依赖 Provider，并不依赖 TUI、Server 或 VerifyTool。VerifyTool 可以依赖真实 Runtime 做验证，这不形成 Runtime 对 VerifyTool 的反向依赖。运行数据会往返流动，但不改变这些软件依赖方向。

可视化编辑器按 `--framework` 显式选择 HTML、React 或 Vue。HTML 使用 Rust 解析与静态预览；React/Vue 的 Node 进程保留项目 Vite 配置和插件，分别提供磁盘原页面与内存草稿预览。Node 只返回带精确源码位置的补丁，Rust 校验文件、UTF-8 字节位置和旧文本后提交草稿。普通编辑不调用模型，也不向模型增加通用 Node 工具。项目 Vite 配置以本机用户身份执行，进程隔离不是沙箱。多文件保存逐个核对文件摘要，不承诺跨文件事务；中途仅保存部分文件时，保留持久未知状态并停止后续写入。

## 部署形态

| 形态 | 必需组成 | 可选接入 | 权威内容与限制 |
| --- | --- | --- | --- |
| Core Only | Runtime、持久化 Core、Agent/Provider、Cells/CodeMode、宿主受控能力及所需 Device 底座 | 独立 Rust API 客户端；需要进程边界时使用显式 Headless IPC | 不读取本地 Client 状态；显式 `--config` 中的模型是权威配置；不需要 UI/Server/VerifyTool/工作流 |
| Local | 一台设备上的唯一 Client，以及由它路由的一个或多个工作区 Runtime | 由 Client 监管的 TUI、WebUI 和工作区架构 plugin | 所有工作区共享 Client 的 IPC 地址、访问码、连接、重连和进程监管；每个工作区仍保留独立目录、SQLite、模型选用、MCP/Pi 实例和架构 plugin 启用关系；模型方案列表的目标位置是设备级（见本地模型配置） |
| Remote | Device 上的同一运行底座，外加远程绑定与路由 | 远端 Server、客户端及 TLS 代理 | Device 主动连出，无需对外入站端口；Server 不因转发任务而取得执行或内容权威 |

以下是部署与数据流图，不是每个节点都已完成验收的声明。

```mermaid
flowchart LR
  subgraph Local["Device / 本地用户空间"]
    SDK["显式 Core Only SDK / IPC"]
    TUI["TUI Client plugin"]
    WEB["WebUI Client plugin"]
    CLIENT["唯一 Client"]
    RTA["工作区 A Runtime"]
    RTB["工作区 B Runtime"]
    CAP["受控 Host + Device"]
    DBA["工作区 A SQLite / 配置"]
    DBB["工作区 B SQLite / 配置"]
    SDK --> RTA
    TUI --> CLIENT
    WEB --> CLIENT
    CLIENT --> RTA
    CLIENT --> RTB
    RTA --> CAP
    RTB --> CAP
    RTA --> DBA
    RTB --> DBB
  end
  RTA --> MODEL["工作区选择的 Provider"]
  RTB --> MODEL
  CLIENT --> OUT["可选 Device 出站连接"]
  OUT --> TLS["公开 URL / TLS 入口"]
  TLS --> SRV["可选 Server"]
  REMOTE["远程客户端"] --> TLS
```

Core Only 是可嵌入库的组合，不要求每个 crate 都成为独立进程。Worker 也不必一一对应操作系统进程。本地产品只有一个 Client 连接状态；工作区 Runtime 不是第二个 Client。图中的 Client 回环监听与 Device 不开放公网入站端口并不冲突。

### 本地模型配置

本地产品无需先配置模型。唯一 Client、TUI 和 WebUI 在工作区没有模型时仍可启动，也可创建和查询 Session；第一次执行 `prompt`、`enqueue` 或 `resume` 时才返回 `model_not_configured`。启动过程不弹出模型向导。`cayw conf` 是唯一交互式首次配置入口，不保留 `cayw configure`。

本地模型方案保存在设备级的 `<CAYW_HOME>/models.json`：所有工作区（包括主 session 工作区）共用这一份列表，各自的选用保存在 `<CAYW_HOME>/workspaces/<目录摘要>/model-selection.json`。不读取或迁移旧的工作区模型列表及 `config.json.model`；完整显式 Headless 的 `--config` 保留独立模型配置语义（见[记忆、上下文与主动工作设计](memory-context-work.md#设备模型列表)）。模型密钥使用可选普通字段 `api_key`，可以明文保存在权限为 0600 的本地私有文件中；不使用 Keychain、加密、OAuth、`api_key_env` 或进程环境回填。新建方案时省略密钥表示模型服务不需要认证。编辑已有方案时，同一 `service`、`api`、`base_url` 和 `api_version` 下省略密钥保留原值；可用 `credential: keep/replace/remove` 显式控制凭据，兼容 `clear_api_key: true` 或 `api_key: null` 删除。删除不能同时提供新密钥，`clear_api_key` 不能与 keep/replace 冲突。凭据目标改变时，必须提供新密钥或显式清除，不能把旧密钥静默搬到新地址。启动输出、doctor、Settings RPC、Headless 客户端运行信息和公开模型视图都不能回显密钥。

模型配置默认不设置单次输出上限。`max_output_tokens` 留空时，CAYW 不主动给模型请求添加这个上限；服务端仍执行自己的限制。显式设置的模型上限和任务总用量预算仍然有效。Messages 接口要求发送 `max_tokens`，因此使用该接口时必须填写单次输出上限，CAYW 不代填。

完全显式 Headless 与本地 Client 状态分开。显式 `--db`、`--token-env` 和 `--config` 运行只使用该配置中的 `model`，不读取或创建 `CAYW_HOME` 下的工作区模型状态。

### 可选服务降级

可选服务包括 web_access、vision、content 配额、background、MCP 和 Pi。网页默认搜索条数不超过宿主配置的最大值。内容单件与总量预算独立生效，不能为了默认单件设置而扩大用户指定的总量预算。

构造失败或打开失败只禁用该服务，不阻止 Host、Runtime 或 Client 启动。每个禁用项记录名称和可见原因，通过 `runtime.health`、`client.health` 和 `cayw doctor` 显示，并在启动时向 stderr 输出一条警告。MCP 与 Pi 各自安装，一个失败不影响另一个；清理失败如实报告，不重试、不重放。

真正非法的用户配置仍在 `HeadlessConfig::load` / `into_runtime_config` 明确拒绝。核心持久化、权限和预算错误仍然阻止启动。请求策略列出被禁用服务的操作时，打开工作区不失败；使用该操作返回 `service disabled: <reason>`。

## 身份、归属与生命周期

| 身份 | 含义与生命周期 | 不可混用的标识 |
| --- | --- | --- |
| Client | 一台设备唯一的本地连接与进程监管者；持有共享 IPC 地址、访问码、重连和工作区路由 | 不等于工作区、Runtime、Session 或某个 TUI/WebUI 进程 |
| Workspace | 独立目录、SQLite、Runtime、模型选用、MCP/Pi 实例和架构 plugin 启用关系 | 不持有独立 Client 连接状态、IPC 地址或 plugin 进程监管权 |
| 主 session（目标设计） | 默认工作区 `~/CodeAsYouWish` 中长期存在的用户入口；负责对话、记忆、工作路由、询问和结果交付 | 不是 Client，也不是第二个数据根；不直接操作其他工作区的文件 |
| WorkItem（目标设计） | 主 session 工作区中的一项持续工作，关联多次 Task、Session、等待和交付 | 不等于 Task 或 Session；Task 结束、Session idle 都不代表工作完成 |
| Session | 持久对话、历史、游标、待处理义务与来源关系；可以跨进程退出继续存在 | 不等于一次模型请求、Worker 或 PID |
| Task | 一次显式 prompt/任务准入，绑定 Session、意图、队列与预算 | 断线续读不是新 Task；重新提交可能产生新副作用 |
| Attempt | Task 的一次受围栏执行；lease 含 `session_id/attempt_id/worker_id/fence` | 旧 attempt 不能更新新执行，fence 必须随接管推进 |
| Worker | 可替换执行者的逻辑身份 | 不把 PID 当稳定身份，进程需另外绑定启动身份 |
| Execution / cell | 一段确切编排源码，绑定 Task、Attempt、父模型调用和源码 hash | `cell_id` 不是任意 Session 可用的句柄 |
| 模型工具调用 / 子能力调用 | 父调用 ID 配对模型 tool result；子调用另有 execution + sequence、实参、授权和终态 | 子能力成功不能被另一条模型调用或 wait 收据顶替 |
| IPC / 远程 request | 一条连接或协议范围内的请求关联与回执 | 不等于 Session 事件游标，也不是自动重放许可 |

Session 当前有 idle、running、awaiting_approval 三种状态；StrongFlow plugin 缺失的冻结是额外约束，不应伪装成成功结束。Session idle 表示可继续对话，不是整个会话永久终结。历史未知结果单独保留；原执行者停止与清理确认仍是新工作准入的前提。Task、调用、执行和审批的终态不能被之后的新任务改写。

Task 队列区分 queued、running、draining 与 completed/failed/cancelled/interrupted/outcome_unknown。draining 表示工作已停止准入，但清理或持久化仍需核对；不能提前释放执行容量。运行身份和完整 lease 在与执行写入相同的事务内核对。恢复要先确认原执行者停止并取得独占归属，不能只凭一次“进程不在”的观察接管。

本地操作者可用 `cayw reconcile --inspect` 查看未知调用，并用 `--decision` 提交已经独立核实的精确结果。唯一 Client 的核验器读取工作区外的私有确认记录，再沿原 Runtime/Core 核对流程追加决定；原未知事件保留。actor 和 evidence 文本本身不授予权限，SDK 与显式 Headless 的宿主核验策略保持独立。使用方法及边界见[本地未知结果核对](local-reconciliation.md)。

依据：[Core 类型](../crates/cayw-core/src/types.rs)、[持久任务队列](../crates/cayw-queue/src/queue.rs)、[SDK/IPC 身份契约](issue1-sdk-ipc-contract.md)。

## AgentLoop、ModelPort 与上下文

AgentLoop 是模型请求、流式响应、工具执行和下一轮请求的共同循环；当前由 `cayw-agent::Agent` 承担。本文的 ModelPort 是协议适配职责名，现有对应接口是 `cayw_ai::Provider`，不表示仓库另有同名 trait 或第二套模型框架。

Provider 接收明确的模型请求和取消令牌，返回文本、思考、工具调用等流事件以及确定的结束或错误。当前 OpenAI 适配及其他适配器的实际范围以源码/各包说明为准；“兼容接口”不能替代逐项能力验证。流截断、参数无效、重复调用编号或错误结束不能被当成可执行工具意图。

本地 Client 按网关地址、访问凭据和模型划分 Magpie 请求的等待范围。CAYW 在模型输出前收到可重试的临时限流时，同一范围内的新请求在记录派发前等待。等待中的任务可以取消，并在原执行资源都已安全释放时让出工作区名额。等待期满后，先发一个请求确认恢复。确认成功后，其余请求继续通过原调度和预算检查。

被限流的前台模型轮次最多自动补发一次。补发重新检查预算，沿用原任务时限，不重跑已经完成的工具。后台摘要、压缩和记忆写入共用模型请求的等待状态。这个机制不设置固定并发上限；Magpie 自行处理、未返回给 CAYW 的限流不会触发等待。

工具声明和 Schema 由宿主注入。Agent 对参数严格校验，工具结果按原调用配对，批次历史保持调用顺序；并行执行策略不能破坏这一历史。Messages 适配器在响应完整、调用编号唯一且工具已声明时，将参数错误交给 Agent 生成“未执行”的错误结果，允许模型在原轮数、取消和预算限制内修正。原始无效参数仍保留在历史与协议元数据中；下一轮只为传输生成明确标记无效参数的对象，必须与同一调用的已知错误结果配对。断流、截断、身份错误及未知效果仍停止，不自动重放业务调用。宿主可排入 steering/follow-up，但不能因此跳过尚未结算的调用。最终工具结果进入下一次 Provider 请求，过程输出则通过带来源的事件供客户端消费。

流式正文、思考与工具参数事件只携带内容索引和增量；用量更新只携带用量与响应身份，不重复附带整条回复。消费者按顺序更新当前消息，块边界和终态保存完整快照。尚未完成的工具参数保留原始文本并标记不可执行，不能因取消而变成有效调用。

Agent 的内存历史由 Runtime 与持久记录衔接。上下文包含消息、已配对工具结果、显式系统/能力说明及本轮选取的技能内容；不默认把所有 Skills、Schema 或代码库灌入每轮。Runtime 在共享预算准入通过后，才构造本次 Provider 输入；配置了模型 token 上限时，准入要求已用量小于上限，已用量等于已结算用量、未知用量扣记与未终结预留之和。每次请求按实际发送输入的 UTF-8 字节上界加输出上限预留，输出上限取请求/模型上限与剩余额度的较小值。未配置上限时不预留、不阻塞，也不覆盖请求的输出上限。旧请求最终用量未知时，按它的有界预留只扣记一次并立即释放占用，不再要求绑定新 Task 的续期授权；记录仍标记用量未知，不把未知写成零。失败的 assistant 和因输出截断而未执行的工具提议，以明确的 Runtime 失败说明发送；原消息、参数错误、配对结果和事件均保留。截断调用须有同序、已知且未执行的错误结果，并核对 Core 的 `ToolStarted`，包括 Fork 原历史中的执行事实；发生过执行或结果未知时拒绝省略。已经执行的工具调用和结果完整保留，这条输入投影不重放旧 Task；未知用量已按预留扣记并释放，可信核对仍可把该扣记替换为实际用量。长会话读取优化、裁剪/摘要策略仍需验证，不得为缩短上下文丢弃调用配对、原始执行证据或未知状态。依赖快照冻结的是执行读取依据，不等同完整对话快照或冻结外部文件系统。

早期有限 Magpie 记录仅证明原始 Agent 循环的相应场景；当前持久化模型全链、协议兼容矩阵与模型真实任务成本分别按 [#6](https://github.com/changw98ic/CAYW/issues/6)、[#10](https://github.com/changw98ic/CAYW/issues/10) 验收。参见[原始内核说明](rust-pi-core.md)、[Provider 代码](../crates/cayw-ai/src/providers/openai.rs)和[适配器边界](../crates/cayw-providers/README.md)。

宿主通过 `AgentControl::stop_with_error` 停止当前 Agent 时，具体原因以 `error` 终态返回；主动取消仍使用 `abort`，返回 `aborted`。停止原因只属于当前运行，空闲时设置不影响未来运行。Runtime 在未知副作用触发停止时传递明确的未知结果说明；子调用、任务和原始记录中的未知状态仍独立保留。该 Rust 控制接口不暴露为模型工具或新的 IPC 方法，Core、IPC 和检查器协议版本不变。

能力调用的执行时限在审批通过并取得执行名额后开始。排队和审批等待由调用取消令牌及 Runtime 的任务总时限控制，不能消耗尚未开始的能力执行时限。Runtime 的已知宿主失败和总时限错误通过 `stop_with_error` 传递原始原因；它们不等于用户取消。对话工具卡根据持久执行终态更新当前状态，原始工具返回仍保留；运行检查器的总耗时延伸至后续执行终态。

模型可经同一受控 CodeMode 路径创建、按版本更新、列出及预览原生产物，也可读取计划批注与运行检查器。会话身份由当前调用绑定。原生产物记录和工作区文件各自保存。用户验收和批注提交由宿主记录。

会话运行期间，WebUI 和 TUI 可以追加后续任务。Runtime 把请求编号与任务一起持久化，同一编号和同一输入返回原任务。执行仍走原调度队列和会话执行者约束，界面可以按任务身份移除尚未领取的排队项。问人等待 `user.ask` 不占能力执行通道。仅当没有正在运行的模型、代码和其他执行资源时，调度器可以让出任务执行名额，收到回答后再领取名额继续。

产物服务使用工作区 Runtime 状态目录的独立 SQLite 库。创建和按版本更新在事务提交后返回。普通启动后通过同一个产物库查询。会话的产物面板先读取标题和版本，打开单张卡时才读取 HTML。显式恢复包用于导出和恢复原生产物及动作记录。产物库按需打开，错误由产物操作返回。

Trace 网页状态使用 `cayw.trace.state.v1`：首次响应 `reset=true`，后续按 `after` 序号返回发生变化的项目及会话采集状态；客户端合并项目，断开后重新获取起始快照。原始事件通过受同一鉴权保护的 `/api/events/{session}/{cursor}` 按需读取。磁盘捕获的 `cayw.trace.v1` 和 Core 协议不因此改名；网页状态与完整捕获是不同数据合同。

## 主 session、上下文管理与恢复点

本节说明组件职责和语义；完整设计见[记忆、上下文与主动工作设计](memory-context-work.md)。

- 主 session 是默认工作区 `~/CodeAsYouWish` 中长期存在的用户入口。它的状态与其他工作区一样位于 `CAYW_HOME/workspaces/<目录摘要>/`，不形成第二个数据根。它只操作自己的工作区；其他工作区的工作派给对应的执行 session，并经唯一 Client 路由。
- WorkItem 保存在主 session 工作区。被派工的工作区只在 Task 上记录 `work_id` 和唯一的 `dispatch_key`，重复派工返回原 Task。只有程序核对的结果或用户确认才能把验收记为通过；模型自报不算。
- 上下文管理是 Runtime 内置组件，不是 plugin。它接在现有的请求准备链上，用持续摘要、后台压缩和本地装配控制输入大小；装配不拆开调用与结果，不改写原始记录和 unknown 状态。JEv plugin 以后可以提供增强压缩，失败时回退到内置组件。
- 摘要、压缩、记忆写入和 Dream 的模型调用是单独的维护请求类别：只记这次调用的用量上界，不设用量上限；在途记录和未知用量不阻塞前台，用量计入来源 session 的预算树。维护请求没有执行 lease 和 Task，不能直接复用 `reconcile_model_request`，需要独立的核对入口。用户说忘掉后，以后不再使用那段内容，日志不擦除。
- 本地 Client 使用 ModelAuto：模型通过 CodeMode 的 `approval.pending`、`approval.decide` 决定当前 Task 的待决调用，无需另一次人工审批。`capability.decide` 单独处理 capability request，保留独立 request_id 和 evaluation ticket。`approval.decide` 和 `capability.decide` 提交成功后，将原始 JSON 回执写入当前执行的输出流。后续 Luau 错误仍按原样报告，不替换已经保存的回执。审批只授权操作，不等于执行成功或用户验收；SDK 默认 Explicit 模式保留明确调用审批 API 的方式。
- Git 恢复点使用 CAYW 私有的快照仓库，不在用户目录创建 `.git`，也不读写用户自己的仓库。它是程序内部步骤，不向模型开放 Git 命令，也不改变 Host 为模型提供 Git 能力的配置要求。没有 Git 时警告并继续工作。

## 一轮持久执行

下图说明目标主链与当前实现共同遵循的结算顺序；不代表 #6 真实 Provider 全链已经通过。

```mermaid
sequenceDiagram
  participant U as SDK / UI
  participant R as Runtime / Core
  participant A as AgentLoop / Provider
  participant C as Cells / Luau
  participant H as Host / Device
  U->>R: 显式 prompt，创建 Task / Attempt
  R->>R: 持久化身份、事件与准入事实
  R->>A: 消息与已授权工具声明
  A-->>R: 流式消息与 execute_code 调用
  R->>C: 绑定父调用、源码与执行身份
  C->>H: 每项子能力独立校验与授权
  opt 需要审批
    H-->>R: 保存精确目标的待决审批
    R-->>A: 当前 Task 的待决审批
    A->>C: CodeMode approval.decide（ModelAuto）
    C->>R: 持久化 model-auto 决策
    R->>H: 核对仍有效的授权
  end
  H->>H: 记录开始，再执行受控操作
  H-->>C: 结算结果 / 已知失败 / unknown
  C-->>R: 有界输出页和执行事实
  R->>R: 保存调用配对与实际结算状态
  alt 结果已知且允许继续
    R->>A: 进入后续模型轮次
  else unknown 或清理尚未确认
    R-->>U: 保留 unknown 事实或等待本次清理，不冻结后续工作
  end
  R-->>U: 按游标读取结果与状态
```

执行前拒绝、确定未执行、已知失败、成功、结果未知是不同事实。参数、名称、元数据上限、序号、lease 和预算的执行前拒绝都是已知失败，不得把 Session 冻结成 needs_reconciliation。未知状态只保留给无法确认是否已产生外部效果的情况，例如可能已经提交的持久写入或 worker panic/lost。输出转换/展示失败不能抹去已发生的 Host 成功；预算耗尽也不能把未知效果改成普通失败。需要核对时，主链停止新副作用，保留原调用、执行身份和可用回执。

`agent.run` 只编排子任务，工作区操作仍由子任务各自经过 Host 授权、记录与结算。它通过可信 Rust 服务声明 `delegates_workspace_calls`，在自身准入后释放 Host 执行队列，并且不持有工作区写入围栏等待子任务。实际文件、进程等调用继续持有各自的围栏；否则前台父调用等待子任务时，子任务会反过来等待父调用的写锁。普通外部服务仍按可能直接修改工作区处理。编排调用的响应丢失或终态落盘失败仍保留未知状态。

## CodeMode：Luau 优先与 Rust 能力底座

Luau 是当前优先方向，已有运行时；Monty 只作可选同契约比较，不阻塞 [#3](https://github.com/changw98ic/CAYW/issues/3) 与 [#5](https://github.com/changw98ic/CAYW/issues/5) 主线。不存在凭语言选择给出的“最快”保证。常规编码需求优先由预置、受控的 Rust 能力覆盖。

模型可见入口统一为 `execute_code`。`cayw-codemode::CodeModeTool` 是直接执行适配；持久化 Runtime 使用 Cells 的 `CellTool`，不能再同时注册另一个同名入口。Luau 通过 `cayw.call` 调用 Host，不直接取得环境文件系统、网络或任意进程权限。一次脚本被接纳不等于内部所有调用获准。

### cell、exec / wait 与跨单元状态

| 原语 | 语义与边界 |
| --- | --- |
| `exec` / `cell_id` | 当前在 `execute_code` 的 `action: exec` 中创建执行单元；保存原源码/hash、父调用与不可由模型伪造的身份 |
| `wait` / cursor | 读取同一 cell 的增量输出并按需继续让出的活 VM；不重新执行原脚本，不把它当新工具效果 |
| `yield_time_ms` | 控制本次返回/等待窗口；窗口结束不等于取消整个受管执行，也不重置总预算 |
| `yield_control` | 让出活执行，待显式 wait 继续；进程退出后不能借 wait 复活原 Luau 栈 |
| `store` / `load` | 当前会话的有界值存取，无需审批。值可跨 cell 共享，写入检查版本冲突。会话由 Runtime 绑定，调用开始和终态照常记录。 |
| `ALL_TOOLS` / `toolDefinition` / `tool_search` | 按需目录与 Schema 自省；目录可见性和执行授权分别检查 |
| `text` / `image` / `audio` / `notify` / `exit` | 类型化、有界、带游标的输出与退出；媒体 MIME/编码和体积需校验，notify 是进度元数据 |

`max_output_tokens` 是现有 API 字段名，Cells 当前按保守的**序列化 UTF-8 字节预算**计费，不是 Provider tokenizer 或媒体 token 估算。页预算不足以容纳下一项时保留游标并报告所需预算，不能静默跳过输出。文本、媒体和 JSON 输出支持也不等于每个 Provider 都能接收相同多模态格式；UI 呈现与模型协议支持分别核对。

重启可恢复 cell 记录、输出、会话值和子调用事实，不能恢复已经丢失的 Lua 栈。明确未执行的调用、已结算调用和未知调用分别处理；丢失的 VM 不自动重跑源码，即使没有未知调用，也只能记录中断并由宿主决定后续新执行。

省略 `yield_time_ms` 时等待输出、待审批、脚本主动让出、完成或取消；宿主配置 `max_yield_time` 时使用该上限。显式 `0` 仍立即取页。这只决定何时返回当前页，不是执行时限。

依据：[CodeMode 边界](../crates/cayw-codemode/README.md)、[CellTool](../crates/cayw-cells/src/tool.rs)、[Cells 类型与输出](../crates/cayw-cells/src/types.rs)。

### 依赖快照与共享只读

宿主给只读调用提供确切依赖版本、指纹和权限上下文，冻结该次读取依据；外部目录还保留来源实例、代际和 manifest 摘要。只有能力、参数、权限和依赖都匹配且策略声明可共享的读取，才可合并在途执行或复用已验证结果。当前 Runtime 的共享读取已有 fs.read 接线和独立复核，不代表所有只读能力都已支持共享。

每个原调用仍独立授权、扣预算、记录原始身份和终态，不能让缓存命中成为绕过审批/撤销的通道。写入、版本变化或权限/来源失效后不能使用旧快照的结果。只读优化不合并有副作用的操作，也不能把 unknown 包装成缓存成功。可推广能力集合、共享者取消策略和长会话优化以实际实现及后续验证为准。

依据：[共享读取验证](validation/shared-read-runtime.md)、[Cells 缓存](../crates/cayw-cells/src/cache.rs)、[Bridge 来源快照](../crates/cayw-bridge/src/model.rs)。

### 统一结果与原文读取

`result.store/get/batch_get/search/release` 是 Runtime 的统一结果入口。内容由 Device 的 `cayw-content` 保存，引用同时携带会话、可选任务、内容摘要、大小与编码。读取继续核对原作用域和权限。释放只改变可读状态，目前不回收物理内容，也不返还内容配额。

进程过滤保留 stdout、stderr 的正式原文引用。结果外置与显示转换发生在原 Host 调用结算之后。转换失败不能把实际成功改写成未执行，也不能成为自动重放理由。

### 共享文件版本与观测

`cayw-codeintel` 以工作区相对路径和内容摘要发布单调文件版本，符号位置绑定对应版本。Host、Editor 与 Trace 可注入同一进程内的实例。Editor 成功保存后发布新版本；索引失败不会反向改写已完成的磁盘保存。独立进程需要自己的明确接入，不能把 `Arc` 描述为跨进程共享。

上下文视图复用模型请求账本。运行过程视图复用 Core 与 Agent 事件。缺少价格依据时费用显示未知。不同入口的分页游标各有作用域，Trace 本地记录位置不等于 Session 事件游标。

### 预置能力与受控进程

[#5](https://github.com/changw98ic/CAYW/issues/5) 的目标能力集包括文件与变更批次、检索/结构化定位、数据处理与编码、结构化 Git、构建/测试/检查/格式化、交互进程、人机澄清与宿主协作。它是交付范围，不意味着这些能力已经全部注册或验收。

当前 Host 按配置提供目录：固定文件/数据/Workspace 能力已有实现；Git、构建/测试等仅在宿主配置相应可执行路径或精确 profile 后出现。Workspace 有界文本检索与 Rust 单文件语法大纲不等于完整语义索引。变更批次有恢复日志，不承诺多文件在同一时刻原子可见；完整 Git 写操作等按任务范围继续验收。

受控 `exec_command` / `write_stdin` 与交互会话可以服务项目构建、测试和其他已授权需求，但必须绑定 Host 选择的程序/参数/环境、工作区、Device 进程归属与 `terminal_handoffs` 等生命周期约束。默认禁用的是无约束 Bash/Shell/Node/Python 或任意进程旁路，不是禁止使用正常项目工具链。不能让命令文本或模型字段替代宿主授权。

profile 进程（`build/test/check/lint/format.run`）默认使用 `auto` 模式的 OS 沙箱：`HostConfig::sandbox` / 配置文件 `sandbox` 段，直接调用 Anthropic 开源的 `srt`（macOS Seatbelt、Linux bubblewrap）。只允许写工作区、每次启动的私有临时目录、默认放行的工具链缓存目录（Cargo、rustup、npm、pnpm、Yarn、Bun，可用 `default_tool_caches: false` 关闭）和显式配置的 `allow_write` 路径，网络默认关闭、按域名白名单放行。`required` 找不到 `srt` 时拒绝启动；`auto` 找不到时照常运行但在结果与审计中写明 `enforced: false` 和原因；每个 profile 结果都带 `sandbox` 记录。Git、终端交互、plugin、MCP 等其他启动路径尚未接入。终端交互（`terminal_handoffs`）在默认 `auto` 下照常可用，每次 `exec_command` 结果与审计记录 `enforced: false` 和“终端交互不在 OS 沙箱覆盖范围”的原因；只有显式 `required` 才拒绝与 `terminal_handoffs` 同时配置。边界、配置和残余风险见[OS 沙箱安全说明](security-sandbox.md)。当前支持与限制参见 [Host](../crates/cayw-host/README.md)、[Workspace](../crates/cayw-workspace/README.md)及[交互进程验证](validation/device-interactive-process.md)。

## 权限申请、审批、取消与预算

普通已配置能力经原 Host gate 执行。真实长尾缺口才进入 [#8](https://github.com/changw98ic/CAYW/issues/8) 的按需 ReAct 申请：说明用途、能力缺口、操作和确切范围；可信宿主核对，不接受模型自报的批准、actor 或有效权限。

首次有效申请即可由可信宿主评估。重复次数只提示同一能力缺口是否反复出现，不决定评估资格，也不自动授权。宿主可记录用户明确的项目测试或脚本意图，模型自己声明不能代替。普通任务不因没有提交申请而消耗终身申请额度；申请任务已知结束后释放活动准入额度，保留原审计和授权失效记录。可信宿主可以调整申请运行限额，不能借调额清除历史未知。当前 Runtime 的调额会持久记录并更新该实例共用的申请句柄；该实例的克隆可以继续使用同一份额度，活动任务也可继续。另一个独立 Runtime 打开时，调额在写入前拒绝，防止其继续使用旧额度。全部 Runtime 关闭后，宿主也可通过管理入口或下次启动配置调整，原任务、事件和决定保持不变。评估不可用、拒绝或超时不应阻塞无关的普通已授权工具。

授权限定于 Session/Task/Attempt、目标能力、参数、profile、权限策略与期限。它只能使用底层已经允许的资源，不能增加文件根、程序、参数、服务连接或 Device 权限。审批针对精确父工具调用或子能力调用，记录可信决策者和依据，迟到许可不能复活已取消任务。详见 [Requests](../crates/cayw-requests/README.md)与[Runtime 权限](../crates/cayw-runtime/src/permissions.rs)。

取消沿 Task、Agent、cell、Host、Device/External 传播。取消请求、停止准入、实际停止、记录终态和清理完成是不同事实。未来新调用必须被围栏，已开始效果仍需结算/核对。清理失败时保持 draining 与原容量，持久化失败时不承认相冲突的完成；取消不能清空 unknown。完成和取消按持久队列事务定序：先提交的完成不能被之后的取消改写，先提交的取消不能被迟到成功覆盖。

预算贯穿轮次、并发/队列、调用次数、时间、输出、内存和进程生命周期。yield/wait、重连、重新审批或能力申请不能重新获得整份预算。可信宿主可以明确提高会话树的模型额度；已结算用量和未知用量扣记计入已用量，新 Task、子会话、Fork 或重开本身不增加额度。确定尚未派发的取消，可在持久记录确认后释放该请求未用预留；可能已派发的请求若最终用量未知，按它的有界预留只扣记一次并立即释放占用，不形成永久阻塞。可信宿主核对后可用可信实际用量替换该扣记。作用域以真实 Task 和执行归属为准，UI 不能凭展示状态释放名额。安全停止且无活动或清理待核对任务后，可信宿主可以调整调度和资源配置，并存实例不能按不一致策略准入。复杂 CPU/GPU 硬治理按 #18 后续推进，不以尚未完成的机制冒充当前硬限制。

## MCP、Skills 与外部检索

宿主统一持有 MCP 连接和 Skills loader，Core 只消费被注入的目录与能力桥。本地唯一 Client 为每个工作区创建独立 MCP Registry 和 Pi plugin 实例；工作区打开失败、关闭或 Client 退出时，Client 必须等待这些资源完成清理，不能让一个工作区复用另一个工作区的实例。发现名称、读取 Schema/Skill、执行调用是独立权限操作；发现结果和 Skill 文本均不授予执行权限。

Bridge 保存来源 ID、版本、origin、实例/代际、manifest 摘要和原调用关联。来源卸载/替换后，旧快照或迟到结果不能装作当前来源；已开始但未获可靠回执的调用保持 unknown。模型不能通过一个看似相同的工具名改绑连接或伪造来源。

CodeGraph、跨文件 AST/语义索引和外部 search 在宿主侧按需接入，不塞进 Core。已有 Workspace 文本检索和单文件语法能力可直接提供受控局部读，但不替代这些外部服务。普通 Chat 不应因缺少某项检索扩展而失去基本运行能力。参见 [Bridge](../crates/cayw-bridge/src/registry.rs)、[Runtime 桥接验收](validation/runtime-bridge.md)和 [#9](https://github.com/changw98ic/CAYW/issues/9)。

## 持久化、事件游标、幂等与恢复

子任务先持久保存为 Queued，再按工作区执行并发与同一根任务树的子代理并发统一调度。执行满额只延后执行，接受容量由 `max_queued_runs` 控制。前台父任务只有在全部 Cell 等待、模型无活动、进程与终端已结束且无 unknown 或记账错误时让出名额，继续前重新申请。后台子代理立即返回句柄，父任务不为提交主动让出名额。排队子任务重启后不能以普通任务权限重放。前台等待祖先链上的活跃终端占满工作区或同根树执行名额时，`agent.run` 明确报告等待成环，提示先关闭终端或改用后台子任务；独立并发任务不计入这条等待链。

`bg.run` 先持久受理为 Queued，`max_tasks` 只限制实际后台执行，接受容量沿用 `max_queued_runs`。未启动取消记录为 `not_started`；失去原执行者的排队任务明确失败，不自动重放。后台日志默认持续写盘，`max_output_bytes` 只表示显式输出预算；完成记录与日志默认保留，只有显式 `max_retained_finished` 才清理，unknown 不清理。`bg.list` 返回完整会话列表。

当前权威 Session 存储是 SQLite，Core 协议/存储为 **v4**，本地 IPC 帧为 **v2**；不同层版本不强行统一。#1 最早评论中的 JSONL、Unix socket/命名管道草案已由当前 SQLite 和认证 loopback TCP 实现取代，不再并建旧路径。

Core 将正文增量和 Host 事件追加到事件日志，读取时从完整检查点重建尾部；不对每个字重复写入整个会话投影。其他状态变更在事务内写入完整检查点。旧版本事件迁移到唯一的 v4 结构，原始 JSON、游标和执行归属保留为迁移证据。

Session 事件追加记录并与其状态投影一起提交，保存原 lease 和严格递增游标。`events(after, limit)` 排除 after；消费者持久保存最后连续处理的游标，再在新连接显式读取后缀。Cell 输出游标和 IPC 请求 ID 各有自己的范围，不能互换。事件订阅断开可以续读，不能据此重发原 prompt。当前持有活动 prompt 的 IPC 连接丢失会触发该调用的取消/未知结算，单独的事件连接断开则不等于重新提交任务。

调用记录保留源码/hash、精确参数、父调用、子序号、Task/Attempt、授权、来源与结算。幂等是对同一身份和输入的重复/迟到操作做拒绝或返回既有事实；不承诺跨外部系统的 exactly-once。数据库和执行日志需要一致，但不能仅因都使用 SQLite 就宣称 Core、Requests、进程日志等跨组件事务天然原子；Runtime 需协调 closing/draining 和恢复围栏，失败时保留待核对事实。

| 发现的事实 | 恢复动作 |
| --- | --- |
| 原执行者仍在或无法取得独占归属 | 不接管，不启动重复执行 |
| 有证据证明尚未开始 | 记为 not-executed；后续重试必须是显式、重新检查授权的动作 |
| 已有可靠成功/失败收据 | 按原调用身份保存/核对既有结果，不重复副作用 |
| 操作可能执行但没有可靠终态 | 保持 outcome_unknown，冻结新副作用，等待可信宿主证据 |
| VM 已消失 | 保留 interrupted/核对状态与输出，不自动重跑源码 |
| 执行已停但进程清理/状态提交失败 | 保留 draining/容量与原归属，显式恢复后再释放。这是生命周期义务，不等于效果未知；已完成的工具结果不能因为调度记录失败被改标 unknown |

后台任务独立保存原执行者、根进程和已观察后代身份，以及自己的 Device 清理记录。父任务清理不能代替后台任务清理。失去执行者或持久化失败后保持未知结果，不自动重新执行。可信 Rust 宿主先通过 `background_confirm_cleanup` 用独立记录核对原身份，再通过 `background_recover` 显式结算结果；清理确认本身不证明命令成功或失败。

核对追加证据，不改写旧模型工具结果或原日志；对未知效果的核对不能用一个新调用伪装成原调用的成功。取消、重开、reset 或 Fork 都不能把 unknown 自动变成已知。具体协议、边界与复跑场景见 [SDK/IPC 契约](issue1-sdk-ipc-contract.md)、[Core 存储](../crates/cayw-core/src/store.rs)及 [#7](https://github.com/changw98ic/CAYW/issues/7)。

模型用量通过同一公开 Rust `reconcile_model_request` 入口显式核对。可信宿主可证明精确请求未发出，或提供完整响应捕获对应的最终用量报告；默认没有验证器，也没有模型可调用的核对入口。Runtime 核对原请求身份与游标、共享预算树的停止状态、原执行者锁、响应身份、先前观察和额度，再追加一条控制记录。完整报告还须由宿主核对请求/响应关联、原内容事件前缀和协议计数转换。原 Failed/Cancelled/Dropped、Task、消息和观察保持不变，只派生已结算 token、已按预留扣记的未知量和剩余额度；费用仍未知。报告的实际用量可以高于原预留并照实结算。缺失、部分、无效或矛盾报告不改写记录，也不会中止响应；请求保持用量未知并按预留扣记一次。取消的本地零值不作为证据。核对不执行旧工具，也不自动创建下一任务。

请求账本记录每次模型请求的预留、开始、观察、结束事实和用量。配置了模型 token 上限时，准入要求已用量小于上限；已用量等于已结算用量、未知用量扣记与未终结预留之和。每次请求按实际发送输入的 UTF-8 字节上界加输出上限预留，输出上限取请求/模型上限与剩余额度的较小值，至少为 1，并写入该次请求的 `max_tokens`。未配置上限时不预留、不阻塞，也不覆盖请求的输出上限。已在宿主开始、但最终没有精确用量的请求（取消、Future Drop、缺失或无效用量、记录失败）按它的有界预留只扣记一次并立即释放占用，记录仍标记用量未知并保存扣记额度，不把未知写成零。该扣记计入已用量，但不形成永久阻塞；只要已用量仍小于上限，后续请求可以获准。用量报告在该次请求上结算实际值；高于预留时照实结算，使用受检算术。

可信宿主可按上节入口核对。证明请求未发出时把扣记替换为已知零；提供完整用量报告时以报告的实际用量替换扣记，报告可以高于原预留和原上限。核对要求完整身份、证据和先前观察，不执行旧工具，也不自动创建下一任务。账本不再暴露预留策略或续期记录；公开的账本与上下文概览暴露 `token_limit`、`settled_tokens`、`reserved_tokens`、`charged_unknown_tokens`、`remaining_tokens` 和用量未知标志；没有上限时两个额度金额为 `None`，界面必须显示为不限，不能显示为 0。当前不存在预算续期记录、授权入口或对应 IPC 方法。

## Device、内容权威与资源

Device 管理执行进程、派生进程和交互会话，归属至少关联 Task、Attempt、Worker、启动身份与进程组。进程正常结束、取消、超时、宿主/Worker 退出均要确认原执行者退出和后代清理，再释放名额；Future Drop 或 PID 消失本身不证明外部效果撤销。

当前有进程/PTY 和资源记账实现，macOS 交互进程验证有单独范围。统一 External plugin 进程清理仍有独立失败，不能将 Device 局部通过外推到所有启动路径。进程组不等同安全沙箱；可选 `srt` 沙箱只覆盖 Host profile 进程，范围见[安全说明](security-sandbox.md)；复杂 CPU/内存/GPU 准入和硬限制尚按 [#18](https://github.com/changw98ic/CAYW/issues/18) 推进。当前不开展 Linux/Windows 适配。例外：为让 Ubuntu CI 实际运行进程清理与恢复测试，Device 的进程身份在 Linux 上以 `/proc/<pid>/stat`（PID + 启动时钟滴答 + 进程组）实现，`cayw-content` 目录同步改为在 Linux 上重新打开 `"."` 后 fsync；这只是 CI 验证范围，不代表 Linux 产品支持，PTY 与 Git 读/工作树写仍只支持 macOS 并在 Linux 上失败关闭。

Device 持有会话、工作区与内容的权威事实。可信宿主可在安全停止后启用原先未启用的内容库，也可为同一原目录和 Device 增加配额；旧句柄和并存实例不能按冲突配置继续写入。目录身份、版本冲突和未知效果仍需核对。已有 `cayw-content` 提供本地内容和可选加密备份对象，但不等于远程同步已经验收。存放档位按需实现：本地独立运行先成立，再验证可选同步的密钥持有者、版本/冲突、撤销、读回校验与恢复。Server 不因保存中转对象而成为内容权威；远端失败不阻断本地权威读取。参见 [内容库边界](../crates/cayw-content/README.md)。

## 公开 SDK、版本 IPC 与消费者

公开 SDK 当前由 `cayw_runtime::Runtime`、`cayw_core::SessionStore` 等接口提供，独立客户端不能访问 Runtime 私有状态。本地 IPC 处理器消费同一组 Runtime 操作，包括会话创建、prompt、事件、审批、取消、任务查询与显式恢复/核对。实际对应关系以 [SDK/IPC 契约](issue1-sdk-ipc-contract.md)为准，不在本文发明另一套 API。

当前 `cayw-ipc` 是认证 loopback TCP、LF 分帧 JSON，外层版本 v2。先 hello 再业务分派；未知版本和错误认证明确拒绝，不自动降级。请求/响应和取消确认分别配对。大响应按帧分块发送，由共享客户端检查顺序并重组；帧大小不再作为整个响应的上限。队列、在途数与外部调用期限由各资源所属层管理；断连、超时或协议失败后的在途请求可能结果未知，客户端先查持久事实，不自动重发。它不是远程 TLS 服务。

[#1](https://github.com/changw98ic/CAYW/issues/1) 的独立 SDK/IPC 客户端已交付，并验证离线事件续读、审批、取消、配对和恢复。公开接口要继续通过 TUI 与 VerifyTool 的真实消费、版本拒绝和兼容性用例验证；初版运行或编译全部 feature 不代表完整稳定性或全部组合执行完成。详见 [IPC 边界](../crates/cayw-ipc/README.md)、[独立客户端](../examples/issue1-client/README.md)。

## Native / External plugin、UI 贡献与 StrongFlow

plugin 分成两个角色。Client plugin 包括 TUI 和 WebUI，面向唯一 Client 连接；WorkspaceArchitecture plugin 包括 StrongFlow、JEv、Fusion、Observer 和本地 External 架构 plugin，按工作区启用。所有 plugin 进程都由唯一 Client 启动、停止和监管，plugin 不能绕过 Client 直接连接工作区，也不能给工作区创建第二套进程生命周期。

可信 Native plugin 用 Cargo feature 静态链接，升级需重新编译；不承诺热替换 Rust ABI。External plugin 用独立进程、版本化 IPC，Client 限定启动配置、能力、权限、预算和生命周期。plugin manifest、角色、版本/代际与调用关联必须可核对。独立进程并不防止恶意本地代码访问其进程已经拥有的资源，不能把进程隔离当成安全沙箱；External plugin 目前不经过 `srt` OS 沙箱。卸载只有在原 supervisor 与子进程完成退出核对后才结束。退出确认必须有上限；执行开始后超时、终止失败、等待失败或持久化失败都保留未知状态和精确实例阻断，不能自动拉起同名 plugin 或重放原调用。

启动或握手阶段的失败按进程事实分类。进程从未启动，或终止并等待后确认进程已退出，说明这次启动没有交付调用，是已知失败：记录原因后可以显式重试，不再标成 `outcome_unknown`。只有无法确认的外部进程状态保留 `outcome_unknown`，而且只阻断该 plugin 实例，不阻断 Client、工作区或其他 plugin 启动。清理记录缺少进程身份，或来自旧代际且无法自动核对时，用户确认记录中的进程已停止后执行 `cayw plugins clear NAME` 显式丢弃；活进程必须先停止。清除只丢弃陈旧阻断，不改该 plugin 的启用意图。

plugin 可贡献能力、状态、命令或供 UI 呈现的数据，但 UI 贡献不取得 Core 私有状态或新的执行权。TUI/WebUI 选择如何展示，用户动作仍经唯一 Client、公开接口及原审批/权限路径；模型或 plugin 提供的“批准”只作为数据处理。不先加入新的 UI 框架，也不要求所有 plugin 实现某种界面。

普通 Chat 不依赖 StrongFlow/JEv/Fusion/Observer。普通 WorkspaceArchitecture plugin 不绑定普通 Session；它卸载、崩溃或缺失时，普通 Session 继续保持原状态，不能冻结。StrongFlow 是专用例外：StrongFlow Session 持久绑定流程版本、来源与义务，plugin 卸载或缺失时，原 Session 提示不可用并保持冻结，不在原地去掉义务或伪造完成。允许的转换是用户显式确认后，核对原执行已停止且没有未结未知效果，Fork 为新的普通 Session，保存来源会话/游标；原 Session 与证据保持原状，新会话重新获得自己的权限。

恢复 plugin 须核对原角色、工作区、绑定、版本、实例/代际、清理记录及兼容条件；重新加载同版本并不当然解冻。确认从未启动的已知失败可以直接重试；`outcome_unknown`、活进程清理未确认或精确实例不可得时禁止自动恢复。缺少身份或陈旧的阻断记录由用户执行 `cayw plugins clear NAME` 明确丢弃，清除后再决定启用或禁用。原 StrongFlow Session 恢复后仍按原流程继续，不能因 Fork 或 plugin 重载跳过验收。此处规定架构约束，不把现有 plugin 库、Runtime 接线和所有卸载/清理场景统称为已验收。

Observer 使用有界异步通道；消费者变慢时发布等待空位；卸载或关闭通道会唤醒等待的发布者，不因队列暂满丢弃已接受的事件。消费者须独立运行，不能等待正在发布的同一任务。Observer 可以不安装；安装后的订阅负责及时消费。执行授权、持久化和必要审计是主链事实，不能为了“诊断不阻塞”而跳过。JEv/Fusion 已有局部离线适配，结果/分歧不自动成为事实、审批或 StrongFlow 交付证据；真实服务、成本和产品集成按 [#17](https://github.com/changw98ic/CAYW/issues/17) 继续核验。

参见[plugin 边界](../crates/cayw-plugins/README.md)、[#12](https://github.com/changw98ic/CAYW/issues/12)与[#16](https://github.com/changw98ic/CAYW/issues/16)。

## Trace Debug：实时节点图与本地重新求值

`cayw-trace-debug` 是可独立启停的本机插件应用。它经认证 IPC 按 Session 游标消费事件，维护自己的追踪文件和网页，不直接读写 Core 或 Cells 数据库。Runtime 和普通无界面任务不依赖该包；没有安装插件时仍可正常执行。该接入不依赖 #30 的页面编辑器，也不要求启用其他 plugin feature。

节点适配用 `GraphPlan` 描述输入、初始状态、上下文、Luau 节点和分支边。实际 Runtime 执行通过普通有界输出产生带 `cayw.trace.v1` 标识的节点事实。Cells 保存输出后调用 `CellBackend::output`；Runtime 仅将这类输出发布为 `Host { kind: "trace_node" }`，保留原 execution、Task、父调用、源码摘要和输出游标。它是观测记录，不授予执行权限。原能力调用仍经过原有审批、预算、取消和结算。未提供节点适配的普通执行只显示已观察的调用事实，并列明不能局部求值的上下文缺口。

插件核对 `GraphPlan` 生成脚本与 Core 保存的源码校验值一致，并逐步核对节点顺序、分支、输入和进入前状态。节点代码不能自行发出保留格式的追踪事件；格式或路径不符时隔离该图，原始事件继续保存。网页只在原始运行中根据尚未结算的节点调用显示“等待响应”，不把历史结果或本地重放显示成等待。

编辑仅保存到插件内容版本。节点保存后，插件复用 `cayw-codemode::CodeMode`，从修改点进入前捕获的输入、状态和上下文继续求值。捕获数据保留共享表之间的引用关系。上游节点标为复用，不再次执行；修改点和受影响的下游节点重新执行，结果列出实际执行的节点。缺少进入前上下文的历史记录会报告缺口并阻止局部求值。撤销生成新版本，并从该版本入口完整重放。

重放执行器只持有准确的捕获响应，没有真实 Host 或 Runtime 写接口。未知效果不被清除，缺失响应不回退到真实调用。旧版本和旧结果保持原状。页面区分实际 Runtime 记录与本地求值；此能力限于捕获的 Luau 节点，原生源码修改后的新二进制仍须对应编译。

每个节点保存后的快速路径不运行整项目编译检查、构建或测试。插件开发时的 Cargo 验证是开发步骤，不在产品的节点保存路径中。首版支持无环分支图和 Luau 节点；详细契约、启动与复跑入口见 [Trace Debug](../crates/cayw-trace-debug/README.md)。

## 可选 Server：绑定、重连、TLS 与吊销

Server 负责远程绑定、认证吊销和路由；Device 使用自己主动建立的连接接收请求，执行仍落在 Device 的 Runtime/Host 上。当前 `cayw-remote` 有出站 WebSocket 中转与回显/取消示例，不能据此宣称独立两机、真实 Runtime 工具流或部署 TLS 代理已经验收。

绑定先持久保存待绑定身份及凭据，再发送握手；成功响应丢失时用同一绑定请求恢复同一身份，不申请一个新的 Device 来掩盖不确定状态。密钥与绑定 ID 的实际生命周期遵守现有远程契约，不进入模型参数。Server 不通过绑定取得设备文件/工具权限。

监听地址是服务进程接收连接的位置，公开 URL 是 Device/客户端可达的入口；TLS 代理终止位置、可信代理与来源限制要明确，不能通过忽略证书校验凑出连接。重连需重新认证并核对吊销与原请求状态，不能自动重放旧任务。当前 Device 客户端单次连接与宿主显式重连的边界见 [远程说明](../crates/cayw-remote/README.md)，不可将其写成已完成自动重连产品。

在线/离线吊销必须阻止旧身份继续获准工作，迟到消息不能改变新 attempt 或终态。取消与断连可能产生 unknown，仍回到原 Device 执行事实核对。完整 [#15](https://github.com/changw98ic/CAYW/issues/15) 验收要有两个独立机器的版本、TLS、绑定响应丢失、断连重连、吊销和取消证据；本地回显或 loopback fixture 不替代它。

## TUI、WebUI 与 VerifyTool

TUI 和 WebUI 是可选 Client plugin。它们始终连接设备上的唯一 Client，再由 Client 按 `workspace_id` 路由到对应工作区 Runtime；它们不保存工作区独立连接地址、访问码、重连状态或 Runtime 进程生命周期。Client 统一启动、停止和监管两种界面进程。上一代 Client 留下的界面进程仍存活时，本次 Client 照常启动，只把该界面插件标为清理未确认（显示为 `cleanup_unknown`）并阻止它的下一次启动，另一个界面插件和其余功能不受影响；用户用 `client.plugins.stop` 加原 `launch_id` 停止该精确进程。清理记录无法读取或校验时，界面插件不可用并给出 doctor 警告，Client 仍然启动。两种界面都负责展示事件、工具、审批、取消与恢复状态，而不自行执行隐藏工具或修改数据库。各自交付范围与验收以对应 Issue 和 `docs/validation/` 记录为准。

WebUI 默认只监听回环地址并免登录，仍严格校验 Host、Origin 与跨站请求。只有显式 `--lan IP:PORT` 才开放局域网；账户可选，未配置时允许访问并给出非阻塞提示，配置后使用账号密码与 HttpOnly 会话。账号配置以 WebUI 设置为主，仅允许真实回环连接且 Host 匹配本机管理地址的请求修改；不信任转发头。LAN 模式配对一个仅回环管理入口，与局域网入口共享状态，保存时立即应用并撤销旧登录。Client IPC 保留独立内部认证，不向浏览器暴露。UI 断连续读保存的事件游标，不自动再提交 prompt。发送使用普通 prompt 路径，不预览或申请模型预算续期。配置的上限用完时，TUI 和 WebUI 显示一句明确的预算耗尽说明，并按已知失败释放发送状态，保留草稿且不自动重发。plugin 缺失、unknown、取消中、清理未确认和 Fork 确认都要显示真实状态，不能用“完成”掩盖。

VerifyTool 是开发/验收消费者，不是运行必需服务。它运行真实 SDK/IPC/Host 路径，使用明确标记的离线模型 fixture、故障点和原始观测。它不另造执行内核，也不能把 fixture 授权写成用户批准。参见 [VerifyTool 约束](../crates/cayw-verify-tool/README.md)与[网页验证](validation/webui-runtime.md)。

## 当前页面的可视化编辑

[Issue #30](https://github.com/changw98ic/CAYW/issues/30) 由独立可选应用 `cayw-visual-editor` 承接。支持 HTML/CSS 与原生 JavaScript 页面，也支持显式选择的 Vite React 和 Vue 工程，使用源码位置映射和页面操作覆盖层。它不把页面先转成预注册组件模板，也不在 Core 中增加页面解析器。

项目预览和编辑器分别使用本机地址。项目脚本不能取得编辑器访问令牌。预览消息必须校验来源、发送窗口和消息结构，不能借消息获得任意文件或进程能力。

源码读取和保存通过 `cayw-host` 的公开 Rust 接口执行。编辑器为当前项目提供精确权限和持久调用记录。保存带原文件摘要，过期映射不能覆盖外部改动；未确认保存结果时保留未知状态，不能通过重启自动恢复写入。页面资源读取保持固定目录句柄，不能因路径替换而换根。

确定性样式、文本与结构操作不需要模型。HTML 以单文件为保存单位；React/Vue 按实际源文件保存，跨文件保存仍受部分完成与未知结果规则约束。无法映射的动态区域保持渲染并标明操作范围。预览刷新不承诺保留脚本内存中的临时状态。使用范围与真实验收入口见[可视化编辑说明](visual-editor.md)。

## 测试与验收约束

每份证据只证明自己的源码、依赖、配置、输入、权限、平台和场景。macOS ARM64 已有记录不能外推到其他架构；历史 Linux 结果只作历史，当前不重新开展 Linux/Windows 工作。真实模型/付费测试需要当次明确授权；普通测试保持离线或本地 HTTP。性能保存原始样本，不用固定毫秒级 CI 断言，不从微基准推断模型任务收益。

关键故障覆盖包括：副作用前后崩溃、终态提交失败、审批/撤销竞态、跨实例取消、旧 lease/迟到结果、cell 输出分页、共享读取失效、进程清理失败、plugin 卸载与显式 Fork、绑定回执丢失和吊销。语义与状态收敛是断言对象，历史通过数量不是当前新组合的结论。

阶段划分、硬依赖、Mermaid 图与各 Issue 状态由[路线图](development-map.md)维护；本架构不更改 Issue 范围或依赖，不把 TUI、VerifyTool、可选 Server、Monty 对照或后续平台反向加为 Core Only 前置条件。接口、平台范围或约束变化时，同步更新本文件、README 与路线图；实现细节继续链接到源码和专门契约，验收事实留在对应记录和 Issue 中。
