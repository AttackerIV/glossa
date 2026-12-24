# glossa

[English](README.md) · **简体中文**

`glossa`（源自古希腊语 *γλῶσσα*，意为书页边缘的注释）是一款为阅读而生的极简中英查词与翻译工具。复制单词弹出词典卡，复制句子直接译文，也可以手动输入，看完按 `Esc` 即可关闭。没有设置面板、不需要 API Key，也不驻留后台守护进程。

<p align="center">
  <img src="docs/screenshots/word-card.png" alt="glossa 单词卡界面（being）" width="380" />
  <img src="docs/screenshots/prose.png" alt="glossa 句译界面" width="380" />
</p>

## 功能特性

- 句子与段落优先使用 Bilibili `Index-Translate-9B` 翻译，按字数分级控制超时（2.5 到 12 秒），失败或超时后自动回退到 Microsoft Edge，并对异常线路执行 5 分钟内存冷却。
- 英文单词在 2 秒预算内并发查询有道词典 JSON 与 Free Dictionary API，按精确大小写缓存最多 128 张成功词卡；未命中或超时时自动降级为句译。
- 基于 `cpui` 纯 CPU 渲染，不依赖 GPU 上下文、GTK4 运行时或 OpenSSL。
- 在 Linux 桌面下自动读取 GTK4 或 GTK3 主题配色与界面字体；在 Windows 上自动跟随系统深浅色、DWM 强调色、ClearType 与中文字体回退。
- 在 Linux Wayland 与 Windows 上，窗口打开期间均支持实时监听剪贴板（`Copy` 复制模式）与划词即译（`Select` 模式）；启动与切换模式时忽略已有旧内容，本地跳过密码管理器与临时剪贴板排除标记（Wayland `CLIPBOARD_STATE=sensitive`、Windows 标准排除格式），并抑制窗内自复制循环。
- 窗口尺寸、字号及 `Copy` / `Select` 监听模式自动保存在 `$XDG_STATE_HOME/glossa/state.toml`（Linux）或 `%LOCALAPPDATA%\glossa\state.toml`（Windows）。
- 自动遵循系统代理设置，并使用内置 `rustls`（`webpki-roots`）直连加密通信。

## Linux 安装

### 通过 Nix 安装

在你的 Flake 配置中加入输入：

```nix
{
	inputs = {
		nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
		glossa = {
			url = "github:AttackerIV/glossa";
			inputs.nixpkgs.follows = "nixpkgs";
		};
	};
}
```

启用 Home Manager 模块：

```nix
{
	imports = [ inputs.glossa.homeManagerModules.default ];
	programs.glossa.enable = true;
}
```

也可以不安装直接试用：

```bash
nix run github:AttackerIV/glossa
```

### 其他 Linux 发行版（Wayland）

从 [GitHub Releases](https://github.com/AttackerIV/glossa/releases) 下载对应架构的 `glossa-<version>-<arch>-linux.tar.gz`（要求 `glibc >= 2.35`），将 `glossa` 解压到 `PATH`（例如 `~/.local/bin`），并通过发行版包管理器安装 `wl-clipboard`。

- 实时 `Copy` 与 `Select` 监听需要支持 `wlr-data-control` 或 `ext-data-control-v1` 的 Wayland 合成器（如 Niri、Sway、Hyprland、COSMIC，或搭配 `wl-clipboard >= 2.3.0` 的 KDE Plasma 6）。
- 在 GNOME Wayland 下，Mutter 禁止未聚焦窗口后台监听剪贴板；可直接使用手动输入，或通过系统快捷键触发 `--from-selection` / `--from-clipboard`。

## Windows 安装与使用

从 [GitHub Releases](https://github.com/AttackerIV/glossa/releases) 下载便携包 `glossa-<version>-x86_64-windows.zip`，解压出 `glossa.exe` 即可直接运行，无需安装器，也不驻留后台托盘。

`glossa.exe` 当前未做商业代码签名，首次双击可能触发 Windows Defender SmartScreen 拦截（点击“更多信息 → 仍要运行”即可）。发布产物由仓库公开 GitHub Actions 直接构建，也可以自行通过 `cargo build --release` 从源码编译。

## 使用方式

直接启动浮窗进入待命状态。普通启动停留在空页，只翻译之后新复制或手动输入的内容：

```bash
glossa
```

通过命令行或系统/窗口管理器自带的快捷键工具触发单次查询。若已有窗口打开，新命令会自动转发到现有窗口并将其聚焦。在平铺式 Wayland 合成器中，可按 `app-id` `io.github.attackeriv.glossa` 配置浮窗规则：

```bash
glossa --from-selection
glossa --from-clipboard
glossa --text "conserve"
```

设置 `GLOSSA_DEBUG=1` 可将诊断日志输出到 `stderr`；`glossa` 从不在 `/tmp` 下写日志文件：

```bash
GLOSSA_DEBUG=1 glossa
```

设置 `GLOSSA_NO_WATCH=1` 可关闭窗口打开期间的实时剪贴板监听。

### 窗口快捷键

- 在底部输入框按 `Enter` 翻译手动输入的内容。
- 按 `Ctrl+=`、`Ctrl+-` 或 `Ctrl+0` 放大、缩小或重置字号。
- 在词卡或句译中拖选任意文本后，按 `Ctrl+C` 或右键即可复制选中片段。
- 点击底栏复制按钮左侧的划词图标，在 `Copy`（复制翻译）与 `Select`（划词即译）模式间切换。
- 点击右下角复制按钮，一键复制完整纯文本译文或结构化词卡。
- 按 `Esc` 关闭窗口；若输入法正在拼写预编辑（preedit），`Esc` 会先取消输入法组合而不关窗。

## 本地开发

进入开发 Shell 并运行完整检查套件：

```bash
nix develop
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
nix flake check
```

运行可选的联网冒烟测试（验证有道、Free Dictionary API、`Index` 与 `Edge`）：

```bash
cargo test -- --ignored
```

提交信息遵循 [Conventional Commits](https://www.conventionalcommits.org/) 规范（由 CI 自动校验）。

## 上游服务说明

`glossa` 面向单机个人日常低频阅读。程序仅将你主动触发翻译的文本直连发送至以下上游服务，不经过第三方代理、不做批量抓取、也不内置用户密钥。实时剪贴板监听会在本地跳过敏感或排除标记条目（Wayland `CLIPBOARD_STATE=sensitive`；Windows 监控/历史排除格式与 UIA 密码框），且不在 `/tmp` 写入日志。

- [Bilibili Index-Translate](https://index-translate.bilibili.com/)：主句译引擎。
- [Microsoft Translator](https://www.microsoft.com/en-us/translator/)（Edge 端点）：备用句译引擎。
- [有道词典](https://dict.youdao.com/)：英汉释义与音标。
- [Free Dictionary API](https://github.com/meetDeveloper/freeDictionaryAPI)：英英释义。

`glossa` 与上述服务方无官方隶属关系，网页端点亦不附带官方 SLA 保证。如任何服务方希望移除对应集成，请在本仓库提交 Issue，我们会及时下架。

## 致谢

- [cpui](https://github.com/DEEIX-AI/cpui)：驱动窗口界面的纯 CPU 渲染 Rust UI 库。
- [wl-clipboard](https://github.com/bugaevc/wl-clipboard)：Linux Wayland 下的剪贴板读写与监听支持。
- [FluentRead](https://github.com/Bistutu/FluentRead)：直连免密翻译路由与词典解耦设计的灵感来源。

## 许可证

MIT。详见 [LICENSE](LICENSE)。
