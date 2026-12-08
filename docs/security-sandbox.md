# OS 沙箱（sandbox-runtime）安全说明

本文说明 CAYW 的 OS 级沙箱（默认 `auto`）：它覆盖哪些子进程、怎么配置、找不到 `srt` 时怎么处理，以及还没覆盖的地方。验证记录见 [validation/sandbox-runtime-linux-20261207.md](validation/sandbox-runtime-linux-20261207.md)。

## 用的是什么

直接使用 Anthropic 开源的 [sandbox-runtime](https://github.com/anthropic-experimental/sandbox-runtime)（npm 包 `@anthropic-ai/sandbox-runtime`，CLI 名 `srt`，Beta Research Preview）。CAYW 不复制它的代码，只在启动子进程时调用 `srt` CLI：

- macOS：`srt` 用 `sandbox-exec`（Seatbelt）动态生成配置。
- Linux：`srt` 用 bubblewrap，并移除网络命名空间；还需要 `socat` 和 `ripgrep`。缺少依赖时 `srt` 直接报错退出，不会不加沙箱就运行命令。
- 网络：所有流量只能经过 `srt` 在宿主侧启动的 HTTP/SOCKS 代理，代理只放行 `allowedDomains` 中的域名；列表为空即无网络。

## 覆盖范围

| 子进程启动位置 | 是否经过沙箱 | 说明 |
| --- | --- | --- |
| Host profile：`build.run` / `test.run` / `check.run` / `lint.run` / `format.run`（`cayw-host` → `cayw-device`） | 是（`auto` 且找到 `srt`，或 `required`） | 模型能触发的主要进程入口 |
| `terminal_handoffs` 交互终端（PTY，仅 macOS） | 否 | `auto`（默认）下照常可用，每次 `exec_command` 的结果和审计写明 `enforced: false` 和原因 `terminal handoffs are not covered by the OS sandbox`；只有显式 `required` 才在 Host 构造时报错 |
| Git 读/写（`git.*`，宿主固定的 git 程序和参数） | 否 | 程序、参数和环境由宿主决定，模型不能选择；后续可单独接入 |
| External plugin、MCP stdio、Pi 兼容 npm 扩展、visual editor 伴随进程、vision 后端 | 否 | 由用户显式安装/启用，并有各自的审批和生命周期；进程身份核对依赖原可执行文件名，包一层 `srt` 需要单独设计和验证 |
| Runtime 自身的 `ps`/`kill`/TUI 启动等运维子进程 | 否 | 不受模型控制 |

## 配置

`cayw serve --config` 读取的 headless 配置文件的 `sandbox` 段（整段缺省或省略 `mode` 都等同 `mode: "auto"`；未知字段会被拒绝，路径必须是绝对路径）：

```json
{
  "sandbox": {
    "mode": "required",
    "srt_program": "/usr/local/bin/srt",
    "node_program": "/usr/local/bin/node",
    "allow_write": ["/var/tmp/cayw-cache"],
    "default_tool_caches": true,
    "allowed_domains": ["crates.io", "*.crates.io", "static.crates.io"],
    "deny_read": ["/Users/me/.ssh", "/Users/me/.aws"]
  }
}
```

Rust 调用方用 `HostConfig::sandbox`（`cayw_host::SandboxConfig`）设置同样的字段。

- `mode`
  - `auto`（默认）：找到 `srt` 就用；找不到时照常运行，但结果和审计记录写明 `"enforced": false` 和原因（例如 `srt unavailable: srt was not found on PATH`）。没有 `srt` 的机器（包括未安装 `srt` 的 CI）行为与之前相同，只是多一条记录。
  - `off`：显式关闭，不加沙箱。每个 profile 结果仍带 `"sandbox": {"mode":"off","enforced":false,"reason":"sandbox disabled by configuration"}`。
  - `required`：找不到 `srt` 时拒绝启动，调用以普通失败结束（不是 `outcome_unknown`），进程不会运行。
- `srt_program`：`srt` 的绝对路径；不填则在 CAYW 进程的 `PATH` 中查找。
- `node_program`：`srt` 是 Node 脚本时使用的 Node；不填则在 `PATH` 中查找。Device 会清空子进程环境，所以不依赖 `#!/usr/bin/env node`。
- `allow_write`：工作区和私有临时目录之外的额外可写路径，不能是 `/`。它是在默认工具链缓存目录**之外追加**的。
- `default_tool_caches`：默认 `true`，额外放行当前用户常见工具链的缓存目录；写 `false` 关闭默认放行，只剩工作区、私有临时目录和 `allow_write`。
- `allowed_domains`：可访问域名，支持 `*.example.com` 和 `:port`；不允许裸 `*`。
- `deny_read`：禁止读取的路径。

## 默认 `auto` 与终端交互

- 默认从 `off` 改为 `auto`。没有 `srt` 的机器上，profile 进程照常以原来的方式运行，结果里记录 `{"mode":"auto","enforced":false,"reason":"srt unavailable: …"}`，不会因为缺 `srt` 失败。
- 终端交互（`exec_command`/`write_stdin`）不经过 `srt`。原先“沙箱模式非 `off` 且配置了 `terminal_handoffs` 就在构造时报错”的规则，如果保留，会让默认 `auto` 下已经配置终端交互的用户在打开 Host 时直接失败。现在的规则：
  - `auto`：无论有没有 `srt`，终端交互都照常可用；每次 `exec_command` 的结果带 `"sandbox": {"mode":"auto","enforced":false,"reason":"terminal handoffs are not covered by the OS sandbox"}`，审计随调用终态保存这条记录。profile 进程在 `srt` 可用时仍被沙箱包住，不会因此失去沙箱。
  - `required`：用户明确要求必须有沙箱，而终端交互无法被沙箱包住，所以仍然在 Host 构造时报错 `sandbox does not cover terminal handoffs; disable one of them`。
  - `off`：不涉及。
- 选“照常运行 + 记录”而不是报错的理由：终端交互本来就没有沙箱，`auto` 的语义是“能沙箱就沙箱，不能就如实记录”；把它变成构造失败只会让现有配置失效，并不会多出任何隔离。需要强制时用 `required`。

## 每次启动做什么

1. Host 在构造时解析一次 `srt`（及 Node），并只把这个启动器加入 Device 的程序允许列表。
2. 每次 profile 启动前，取 Host 持有的根目录句柄当前的路径（Linux 读 `/proc/self/fd/<fd>`，macOS 用 `fcntl(F_GETPATH)`），并比较 dev/inode。工作区被改名时，这个路径是移动后的目录，仍是持有的根目录，沙箱照常启动并把写权限给它；持有的根目录已经没有任何名字、或当前名字属于别的目录时拒绝启动，避免把写权限授予后来占用这个路径的目录。
   另外，沙箱会生效时先检查 profile 程序能否执行：不加沙箱时 Device 会把无法执行的程序报成已知的启动失败，前面多了 `srt`/`/usr/bin/env` 后会变成退出码 126/127 的“已完成”结果，所以先检查以保持原来的已知失败。
3. 在系统临时目录下新建 0700 私有目录，写入 0600 的 `srt-settings.json`，另建 `tmp/` 作为子进程的 `TMPDIR`。
4. 实际执行：`[node] srt --settings <私有设置> -- /usr/bin/env TMPDIR=<tmp> <profile 程序> <profile 参数>`。`srt` 会把 `TMPDIR` 改成自己的路径，所以在沙箱内用 `/usr/bin/env` 恢复 profile 自己的 `TMPDIR` 或私有临时目录。
5. 写入权限只有：工作区、私有 `tmp/`、默认工具链缓存目录（`default_tool_caches` 为 `true` 时）、`allow_write`。网络只有 `allowed_domains`。

## 默认放行的工具链缓存目录

`default_tool_caches` 默认为 `true`。目录按 CAYW 进程自己的环境解析（Device 会清空子进程环境，所以沙箱内的工具找到的缓存就是宿主用户的缓存）。只放行这些缓存目录本身，不放行 `$HOME`、`~/.cache` 或 `~/Library/Caches` 整体。

| 工具 | 目录 |
| --- | --- |
| Cargo | `$CARGO_HOME`，否则 `~/.cargo`（含 registry、git） |
| rustup | `$RUSTUP_HOME`，否则 `~/.rustup` |
| npm | `$npm_config_cache`，否则 `~/.npm` |
| pnpm 缓存 | Linux `$XDG_CACHE_HOME/pnpm` 或 `~/.cache/pnpm`；macOS `~/Library/Caches/pnpm` |
| pnpm store | Linux `$XDG_DATA_HOME/pnpm/store` 或 `~/.local/share/pnpm/store`；macOS `~/Library/pnpm`；另加 `$PNPM_HOME` |
| Yarn | `$YARN_CACHE_FOLDER`；否则 Linux `$XDG_CACHE_HOME/yarn` 或 `~/.cache/yarn`；macOS `~/Library/Caches/Yarn` |
| Bun | `$BUN_INSTALL_CACHE_DIR`，否则 `$BUN_INSTALL/install/cache`，否则 `~/.bun/install/cache` |

- 相对路径的环境变量值会被忽略。等于 `$HOME` 或 `/` 的值不会被放行。
- 目录不存在时不会报错：`srt` 会跳过不存在的可写路径（Linux 上已核对 `srt` 0.0.83 的实现）。不过沙箱不会替工具创建缓存目录，如果它的上级目录不可写，工具第一次创建缓存仍会失败。
- 每次启动的 `sandbox.allow_write` 记录会列出实际放行的全部路径（工作区、私有临时目录、默认缓存、用户追加的路径）。
- 已知限制：Linux 上 `srt` 用 bubblewrap 的 `--unshare-pid` 并挂载新的 `/proc`，沙箱内进程看到的 PID 是命名空间内的 PID（例如 2、3）。需要从沙箱外按 PID 识别进程的场景（例如测试 fixture 把自身 PID 写进标记文件）会拿到命名空间内的 PID。macOS Seatbelt 不涉及 PID 命名空间。
6. 进程结束后删除私有目录；结果 JSON 的 `sandbox` 字段记录模式、是否生效、`srt` 路径、可写路径、放行域名和禁读路径，并随调用终态进入审计。

## 残余风险

- **读取默认不受限**：这是 `srt` 的默认行为。沙箱内进程能读取 `$HOME` 下的密钥文件，只是写不出去、也连不上未放行的网络。需要时用 `deny_read` 收紧。
- **放行的域名可被用来外传数据**：`allowed_domains` 里的服务（例如允许上传的 git 托管）本身就是出口。
- **Linux 代理依赖环境变量**：不遵守 `HTTP_PROXY` 等变量的程序只是连不上网，不会绕过（网络命名空间已移除）。
- **`srt` 是 Beta Research Preview**：配置格式可能变化；CAYW 固定使用 `--settings` 和 `--` 两个 CLI 约定，升级 `srt` 后应重新跑 `real_srt_*` 测试。
- **未覆盖的启动位置**见上表；`off`/`auto` 降级不是安全边界，只保证“没有沙箱”被如实记录。
- **macOS Seatbelt 路径未在 macOS 上验证**；CAYW 侧代码与平台无关，但 Seatbelt 下的实际拦截效果需要在 macOS 上重新运行 `real_srt_*` 测试确认。
