# OS 沙箱（sandbox-runtime）安全说明

本文说明 CAYW 可选的 OS 级沙箱：它覆盖哪些子进程、怎么配置、找不到 `srt` 时怎么处理，以及还没覆盖的地方。验证记录见 [validation/sandbox-runtime-linux-20261207.md](validation/sandbox-runtime-linux-20261207.md)。

## 用的是什么

直接使用 Anthropic 开源的 [sandbox-runtime](https://github.com/anthropic-experimental/sandbox-runtime)（npm 包 `@anthropic-ai/sandbox-runtime`，CLI 名 `srt`，Beta Research Preview）。CAYW 不复制它的代码，只在启动子进程时调用 `srt` CLI：

- macOS：`srt` 用 `sandbox-exec`（Seatbelt）动态生成配置。
- Linux：`srt` 用 bubblewrap，并移除网络命名空间；还需要 `socat` 和 `ripgrep`。缺少依赖时 `srt` 直接报错退出，不会不加沙箱就运行命令。
- 网络：所有流量只能经过 `srt` 在宿主侧启动的 HTTP/SOCKS 代理，代理只放行 `allowedDomains` 中的域名；列表为空即无网络。

## 覆盖范围

| 子进程启动位置 | 是否经过沙箱 | 说明 |
| --- | --- | --- |
| Host profile：`build.run` / `test.run` / `check.run` / `lint.run` / `format.run`（`cayw-host` → `cayw-device`） | 是（`sandbox.mode` 非 `off` 时） | 模型能触发的主要进程入口 |
| `terminal_handoffs` 交互终端（PTY，仅 macOS） | 否 | 非 `off` 模式下与 `terminal_handoffs` 同时配置会在 Host 构造时报错，不会悄悄不加沙箱 |
| Git 读/写（`git.*`，宿主固定的 git 程序和参数） | 否 | 程序、参数和环境由宿主决定，模型不能选择；后续可单独接入 |
| External plugin、MCP stdio、Pi 兼容 npm 扩展、visual editor 伴随进程、vision 后端 | 否 | 由用户显式安装/启用，并有各自的审批和生命周期；进程身份核对依赖原可执行文件名，包一层 `srt` 需要单独设计和验证 |
| Runtime 自身的 `ps`/`kill`/TUI 启动等运维子进程 | 否 | 不受模型控制 |

## 配置

`cayw serve --config` 读取的 headless 配置文件新增 `sandbox` 段（缺省等同 `mode: "off"`，未知字段会被拒绝，路径必须是绝对路径）：

```json
{
  "sandbox": {
    "mode": "required",
    "srt_program": "/usr/local/bin/srt",
    "node_program": "/usr/local/bin/node",
    "allow_write": ["/var/tmp/cayw-cache"],
    "allowed_domains": ["crates.io", "*.crates.io", "static.crates.io"],
    "deny_read": ["/Users/me/.ssh", "/Users/me/.aws"]
  }
}
```

Rust 调用方用 `HostConfig::sandbox`（`cayw_host::SandboxConfig`）设置同样的字段。

- `mode`
  - `off`（默认）：不加沙箱。每个 profile 结果仍带 `"sandbox": {"mode":"off","enforced":false,"reason":"sandbox disabled by configuration"}`。
  - `auto`：找到 `srt` 就用；找不到时照常运行，但结果和审计记录写明 `"enforced": false` 和原因（例如 `srt unavailable: srt was not found on PATH`）。
  - `required`：找不到 `srt` 时拒绝启动，调用以普通失败结束（不是 `outcome_unknown`），进程不会运行。
- `srt_program`：`srt` 的绝对路径；不填则在 CAYW 进程的 `PATH` 中查找。
- `node_program`：`srt` 是 Node 脚本时使用的 Node；不填则在 `PATH` 中查找。Device 会清空子进程环境，所以不依赖 `#!/usr/bin/env node`。
- `allow_write`：工作区和私有临时目录之外的额外可写路径，不能是 `/`。
- `allowed_domains`：可访问域名，支持 `*.example.com` 和 `:port`；不允许裸 `*`。
- `deny_read`：禁止读取的路径。

## 每次启动做什么

1. Host 在构造时解析一次 `srt`（及 Node），并只把这个启动器加入 Device 的程序允许列表。
2. 每次 profile 启动前，确认工作区路径仍指向 Host 持有的根目录（比较 dev/inode）；路径被改名或替换时拒绝启动，避免把写权限授予后来占用这个路径的目录。
3. 在系统临时目录下新建 0700 私有目录，写入 0600 的 `srt-settings.json`，另建 `tmp/` 作为子进程的 `TMPDIR`。
4. 实际执行：`[node] srt --settings <私有设置> -- /usr/bin/env TMPDIR=<tmp> <profile 程序> <profile 参数>`。`srt` 会把 `TMPDIR` 改成自己的路径，所以在沙箱内用 `/usr/bin/env` 恢复 profile 自己的 `TMPDIR` 或私有临时目录。
5. 写入权限只有：工作区、私有 `tmp/`、`allow_write`。网络只有 `allowed_domains`。
6. 进程结束后删除私有目录；结果 JSON 的 `sandbox` 字段记录模式、是否生效、`srt` 路径、可写路径、放行域名和禁读路径，并随调用终态进入审计。

## 残余风险

- **读取默认不受限**：这是 `srt` 的默认行为。沙箱内进程能读取 `$HOME` 下的密钥文件，只是写不出去、也连不上未放行的网络。需要时用 `deny_read` 收紧。
- **放行的域名可被用来外传数据**：`allowed_domains` 里的服务（例如允许上传的 git 托管）本身就是出口。
- **Linux 代理依赖环境变量**：不遵守 `HTTP_PROXY` 等变量的程序只是连不上网，不会绕过（网络命名空间已移除）。
- **`srt` 是 Beta Research Preview**：配置格式可能变化；CAYW 固定使用 `--settings` 和 `--` 两个 CLI 约定，升级 `srt` 后应重新跑 `real_srt_*` 测试。
- **未覆盖的启动位置**见上表；`off`/`auto` 降级不是安全边界，只保证“没有沙箱”被如实记录。
- **macOS Seatbelt 路径未在 macOS 上验证**；CAYW 侧代码与平台无关，但 Seatbelt 下的实际拦截效果需要在 macOS 上重新运行 `real_srt_*` 测试确认。
