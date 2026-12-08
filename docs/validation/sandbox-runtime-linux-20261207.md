# sandbox-runtime（srt）沙箱接入：Linux 验证记录（2026-12-07）

本记录只证明下列源码、平台和场景。macOS（Seatbelt）**未验证**。

## 环境

- 源码：分支 `feat/sandbox-runtime`，基于 `dev` 的 `71cd856`。
- 平台：Debian GNU/Linux 13 (trixie)，Linux 6.12.113+ x86_64（容器化的开发机，不是 Ubuntu CI）。
- Rust 1.95.0（含 clippy、rustfmt）。
- `@anthropic-ai/sandbox-runtime` 0.0.83（`npm i -g`，`srt --version` = 0.0.83），Node v24.22.1。
- bubblewrap 0.12.0、socat 1.8.0.3、ripgrep 14.1.1。

## 命令与结果

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过 |
| `cargo test -p cayw-device --lib sandbox` | 6 passed |
| `cargo test -p cayw-host --test sandbox` | 8 passed（含真实 `srt` 的 `real_srt_blocks_outside_writes_and_unlisted_network_but_runs_normal_work`） |
| `CAYW_SRT_NETWORK_TESTS=1 cargo test -p cayw-host --test sandbox real_srt` | 2 passed（白名单内 `https://example.com/` = 200，白名单外 `https://www.iana.org/` = 000） |
| `cargo test -p cayw-runtime --test sandbox_config` | 3 passed |
| `cargo test --workspace --locked --no-fail-fast`（`HOME` 指向新的私有目录，已按 CI 执行两处 `npm ci`） | 3026 passed，1 failed，9 ignored（均为仓库原有的 ignored）；失败项见下文，与本改动无关 |

### 真实 srt 测试断言的内容

`real_srt_blocks_outside_writes_and_unlisted_network_but_runs_normal_work` 通过 `test.run` profile（`/bin/sh -c ...`），经 Host 权限、审计和 Device 启动真实 `srt`，断言：

- 写工作区内文件成功（`inside.txt` 内容可从宿主读回）；写私有 `TMPDIR` 成功。
- 写工作区外的兄弟目录失败，宿主侧文件不存在。
- 连宿主 `127.0.0.1` 上的监听端口失败，宿主监听器没有收到连接（沙箱有自己的网络命名空间）。
- 经 `srt` 代理访问未放行的 `http://example.com/` 得到 403。
- 退出码原样传回（`exit 3` → `exit_code: 3`）；结果和审计记录里 `sandbox.enforced` 为 `true`。

### 已知与本改动无关的失败

- `cayw-runtime --test request_quota` 的 `trusted_runtime_limit_adjustment_persists_without_clearing_audit`：只在同一个 `HOME` 下先跑过其他 runtime 测试、`~/.cayw` 留有状态时失败（"runtime policy cannot change while another runtime connection is open"）；在全新 `HOME` 下单独运行通过。用同一份残留 `HOME` 在未修改的 `dev`（`71cd856`）上运行同样失败，属于仓库原有的测试隔离问题，需单独修复。
- 第一次全量运行时 `cayw-providers --test http` 的 3 个用例在 30 秒超时；单独运行和后续全量运行均通过。该 crate 不依赖本改动，属于负载相关的原有不稳定，需单独跟踪。
- 本机 `~/.cayw` 权限为 0755（之前留下的），会让 `cayw-runtime --test ipc` 等用例因 "local CLI directory must be a private directory (0700)" 失败；因此全量测试使用新的私有 `HOME`。这是本机环境问题。

## 未验证

- macOS Seatbelt 路径：CAYW 侧命令行和设置与平台无关，但拦截效果未在 macOS 上运行 `real_srt_*` 测试。
- Ubuntu CI：CI 未安装 `srt`、bubblewrap、socat，`real_srt_*` 测试会打印未运行原因后返回；设置 `CAYW_REQUIRE_SRT_TESTS=1` 可让缺少 `srt` 变成失败。本次没有修改 `.github/workflows/ci.yml`。
- Git、`terminal_handoffs`、External plugin、MCP stdio 等启动路径没有接入沙箱，见 [安全说明](../security-sandbox.md)。
- 没有使用真实模型调用。

## 追加：默认模式改为 `auto`（同一分支，未提交前记录）

- 改动：`SandboxMode` 默认值改为 `Auto`；headless 配置 `sandbox` 段缺省或省略 `mode` 时也是 `auto`；显式 `"mode": "off"` 关闭。
- 终端交互：`auto` 下（无论有没有 `srt`）照常可用，每次 `exec_command` 结果和审计记录 `enforced: false` 及原因 `terminal handoffs are not covered by the OS sandbox`；只有 `required` 在构造 Host 时报错。
- 默认 `auto` 暴露的两个问题及修正：
  - 工作区被改名后，原先按打开时的路径名核对会拒绝沙箱启动。现在改用持有的根目录句柄当前的路径（Linux `/proc/self/fd`，macOS `F_GETPATH`），再比较 dev/inode。
  - 前面多了 `srt`/`/usr/bin/env` 后，无法执行的 profile 程序会变成退出码 126 的“已完成”结果，而不是已知的启动失败。现在沙箱会生效时先检查程序能否执行。
- 本机装了 `srt` 0.0.83（`~/.local/bin`）。全量测试分两种 PATH：
  - PATH 不含 `srt`（模拟没有 `srt` 的 CI）：`cargo test --workspace --locked --no-fail-fast`，3029 passed，2 failed，9 ignored。失败的是 `context_memory_work_followup::full_chain_…` 和 `cayw-workspace::limits_fail_before_user_changes_…`；两者单独重跑通过，且在未修改的 `dev`（71cd856）上用新 HOME 也能复现失败，属于原有的不稳定。
  - PATH 含 `srt`：3001 passed，30 failed，9 ignored。除 `request_quota::trusted_runtime_limit_adjustment_…`（原有，残留 HOME 状态导致）外，其余集中在 `process_cleanup`、`request_processes`、`authority_process_recovery`、`ipc_process_cleanup`：测试 fixture 会把 `leader.pid` 等标记写到工作区之外的临时目录，被沙箱拦住（手工验证：沙箱内写工作区外的父目录报 Read-only file system）。这是默认 `auto` 在装有 `srt` 的机器上的真实行为变化，本 PR 没有放宽沙箱，也没有改这些测试。
