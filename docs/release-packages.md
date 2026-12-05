# 下载安装包

从 [GitHub Releases](https://github.com/changw98ic/CAYW/releases) 选择与你的系统和架构匹配的安装包。自动发布流程提供以下格式。旧版本的下载项以对应发布页为准。

| 系统 | 文件 | 安装方式 |
| --- | --- | --- |
| 搭载 Apple 芯片的 Mac | `cayw-VERSION-macos-arm64.dmg` | 打开磁盘映像，在终端运行映像里的 `install.sh`。 |
| 搭载 Apple 芯片的 Mac | `cayw-VERSION-macos-arm64.tar.gz` | 解压，在终端运行解压目录里的 `install.sh`。 |
| Ubuntu 24.04，x86_64 | `cayw_VERSION-1_amd64.deb` | 通过 APT 安装本地包。 |
| Fedora 44，x86_64 | `cayw-VERSION-1.x86_64.rpm` | 通过 DNF 安装本地包。 |

## 先校验下载

把安装包及其同名 `.sha256` 文件放在同一目录。终端进入该目录，用实际的文件名替换下例中的 `FILE`。只有校验通过才继续。

```sh
shasum -a 256 -c FILE.sha256  # macOS
sha256sum -c FILE.sha256     # Linux
```

## 安装

在 macOS 上打开 `.dmg`，然后在终端运行下列命令。把 `VERSION` 换成发布页上的版本号。使用 `.tar.gz` 时，将命令中的脚本路径换成解压后的路径。

```sh
sh '/Volumes/CAYW VERSION/install.sh'
export PATH="$HOME/.local/bin:$PATH"
cayw
```

DMG 是安装文件的磁盘映像，沿用同一个安装脚本。脚本会校验四个程序，并安装到 `~/.local/bin`。更新前先正常退出正在运行的全部 CAYW 程序，再给安装命令加 `--force`。磁盘映像未进行 Apple Developer ID 签名与公证。

在 Linux 上，用对应的包管理器安装下载的本地文件。安装前正常退出已有 CAYW 进程。包管理器负责安装 `/usr/bin` 下的四个程序及它们需要的系统库和证书包。

```sh
sudo apt install ./cayw_VERSION-1_amd64.deb      # Ubuntu
sudo dnf install ./cayw-VERSION-1.x86_64.rpm      # Fedora
cayw
```

不配置模型也可启动和管理会话。发送第一条消息前运行 `cayw conf`。Linux 包的验收覆盖安装、终端连接与退出、网页服务和离线文件任务。其他发行版、架构及完整平台能力另行验收，见 [#19](https://github.com/changw98ic/CAYW/issues/19)。

## 发布流程

发布流程进入默认分支后，可在 GitHub Actions 手动运行 **Release packages**，只构建和验收附件。将含有该流程且与 Cargo 产品版本一致的 `vX.Y.Z` 标签推到仓库时，两个平台的安装验收通过后，CI 会创建 GitHub Release。已发布的附件保持原样。

`package-cli.sh` 在各平台从同一个 Git 提交构建四个程序，并按平台生成第三方许可清单和 `BUILD.json`。`package-release.py` 将同一套程序组装成该平台的两个下载格式。macOS 任务解压 tar 包，并从挂载的 DMG 安装。Linux 任务在干净的 Ubuntu 和 Fedora 容器中分别用 APT 和 DNF 安装。验收确认 Client 接管已启动的终端界面，随后用已安装的程序执行离线任务。GitHub Actions 保存下载文件和验收记录。
