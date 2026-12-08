# 已知坑与经验

从 `docs/validation/` 里反复出现的问题提炼。每条写现象、原因和做法；原始证据看对应记录。

## 测试与 CI

- **fork 继承锁文件描述符。** 其他线程启动子进程时，子进程在 exec 前会短暂持有父进程打开的锁文件，导致 `workspace is busy` 或内容库忙（`integrate-f01-f20-macos-20261027.md`）。产品侧由事务守卫主动解锁、Host 对已知的非变更性 busy 拒绝在原截止时间内重试；测试里直接打开 Workspace 也必须同样重试，不能裸 `unwrap()`。`cayw-host` 的 `host_settlement_discards_uncommitted_prepared_batches_before_a_write` 就因此在 Linux 并发下约 1/12 失败。
- **`drop(rt)` 不等于连接已关闭。** 后台提交/维护循环会临时 upgrade 同一个 Runtime 的引用，丢弃句柄后片刻内离线策略修改仍会被拒（`runtime policy cannot change while another runtime connection is open`）。测试要在截止时间内只重试这一条拒绝；`request_quota` 的 `trusted_runtime_limit_adjustment_persists_without_clearing_audit` 原来并发下约 1/5 失败。
- **不写固定毫秒断言。** 时序相关的检查用握手或事件顺序，不用 sleep 加阈值（`product-eval/interaction.md`）。
- **测试套件不能静默跑零个测试。** feature 组合不对时 `cargo test` 会显示 `running 0 tests` 仍然通过；CI 对 crash/持久化恢复套件显式列出 `--test` 和 feature。
- **检查器本身也会错。** 外部验证脚本曾把调用配错、对预算语义要求错误终态（`issue-8-task-capabilities-macos.md`）。修检查器时保留原失败记录，并说明没有改产品、没有放宽预算。
- **固定测试模型要报告用量。** 测试 Provider 成功结束却不报告用量，会让下一轮因预算未结算被拒（`integrate-f01-f20-macos-20261027.md`）。
- **本机 CLI 目录必须是 0700。** `cayw serve` 拒绝权限过宽的 `~/.cayw`（`local CLI directory must be a private directory (0700)`），`cayw-runtime --test ipc` 里起二进制的测试会因此在 ready 行超时。共享开发机上先检查这个目录，或用私有的临时 `HOME` 跑测试。
- **已知未修的 flake（实为通知丢失）：** `cayw-runtime` 的 `full_chain_serve_ipc_luau_cross_workspace_openai_sse_memory_and_context_maintenance` 在 Linux 和 macOS CI 上都会偶发失败（dev 原始 lockfile 下同样复现）。加探针确认：失败的每一次都是 `relay_task_status` 走了 steer 分支（主 session 仍在运行），所以不会新建 `status-notice:` 任务。其中一部分 steer 被消费了（主 session 里有这条通知和随后的回答），测试的预期过窄；另一部分 steer 进了正在收尾的运行，主 session 回到 idle，历史里没有这条通知，通知丢失。这是产品缺陷，需要单独修：收尾时没消费的 steer 要转成待投递报告或新任务。
- **Linux 构建需要 C++ 编译器。** `mlua-sys`（Luau）编译需要 `c++`；只有 `cc` 的环境会在 build script 失败，这是环境问题，不是代码问题。

## 运行记录与恢复

- **`outcome_unknown` 不能改写。** 结果不明的副作用只能通过可信核对（`capability_reconciled`/`reconciled`）定案，不能当成功、失败或取消，也不能自动重放。`scripts/trace_check.py` 会列出未核对的 unknown。
- **进程退出原因未知时如实记录。** SWE-bench 第 7 题原进程退出时任务仍为运行中；部分补丁可以单独评分，但不能写成任务完成（`swe-bench-pro-v2-sol-batches-01-03.md`、`unknown-stop-cause-20261117.md`）。
- **Agent 收工前没跑测试。** SWE-bench Pro 第 1、3 批的十道题都没有 `test.run` 调用就交了补丁。补丁碰巧通过不代表流程正确；用 `scripts/trace_check.py` 对事件记录检查。
- **环境故障与产品失败分开。** 评分时 Go 编译器崩溃、下载报错按环境故障记录，在全新官方容器里用同一补丁补评（第 9 题）。
- **长会话性能问题先看 Core。** 每次 `MessageUpdate` 重新编码整份历史曾让任务在 300 秒超时（`f01-f20-search-rust-20261029.md`）。先看投影和事件数量，不先怪模型或网络。

## 依赖与供应链

- `cargo deny --locked check` 在 CI 的 `supply-chain` 任务里跑，配置在 `deny.toml`。豁免必须写原因和解除条件：`zip` 的公告要升到 zip 9（CAYW 只读不解压）；`libsqlite3-sys` 的公告要把钉死的 `rusqlite =0.40.1` 升到 0.41。
- npm 依赖当前有已知公告（Pi 适配器的钉扎主版本、visual-editor 的 `vite`），CI 只报告不阻塞，修复走 Dependabot 安全更新或单独 PR。
