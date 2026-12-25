# Quota Bar

常驻 Windows 11 任务栏左侧的额度条，显示 Codex、Claude、Antigravity（agy）的剩余额度和 DeepSeek API 余额。用 Rust 编写，单个 exe，无需安装。

![任务栏额度条、列表面板和详情卡片](assets/screenshot.png)

*图中额度、余额和时间均为虚构数据。*

## 使用

运行 `dist\quota-bar.exe`。

- **左键**点额度条：打开列表面板，鼠标移到某一行会弹出详情。点别处或按 Esc 关闭。
- **右键**点额度条：立即刷新、设置 DeepSeek API key、代理保护（默认开启）、开机自动启动（默认关闭）、退出。
- 「剩余 ⇅」可在剩余和已用百分比之间切换。
- 剩余 ≤20% 变黄，≤10% 变红。数字变淡表示最近一次更新失败，显示的是旧数据。
- Codex 账号有额度重置卡时，列表和详情里会显示张数和最早到期时间；没有则不显示。只显示，不会替你使用。
- 任务栏空间不够时会自动精简：先收起 agy 的第二个额度池，再去掉进度条，最后只留最紧张的一项。

## 代理保护

查询 Claude、Codex 和 agy 之前，程序先在本机确认流量会进入 Mihomo 的 TUN 网卡（包括 IPv6 地址）。不满足就不发请求，显示「代理未开」，并每 10 秒在本机重新检测，代理开启后自动恢复。DeepSeek 直接查询，不受限制。

- 默认开启，可在右键菜单或列表面板里关闭，选择会保存。设置文件缺失或损坏时按开启处理。
- 只认 Mihomo 的 TUN 模式。只开系统代理、没开 TUN 时，也会按「代理未开」处理。
- 保护开启时，这些查询会忽略系统代理和 `HTTPS_PROXY`，直接走 TUN。
- agy 和 claude 命令行由它们自己联网，程序只检查已知的域名（agy 是两个 Google 域名，claude 是 `api.anthropic.com` 和 `platform.claude.com`）；运行期间隧道断开会立即结束它们。
- 保护不了 Mihomo 内部设为直连的规则，也不影响 Claude Code、Codex 等其他程序。
- 检测与发出请求之间有极短间隔，隧道恰好在这一瞬间断开时无法拦截。

## 数据来源

| 服务 | 来源 | 自动刷新 |
| --- | --- | --- |
| Codex | `~/.codex/auth.json` 的登录 → `chatgpt.com/backend-api/wham/usage` | 3 分钟 |
| Claude | `~/.claude/.credentials.json` 的登录 → `api.anthropic.com/api/oauth/usage` | 5 分钟 |
| Antigravity | 本机 `agy usage --output-format json`（需 agy ≥ 1.5.22） | 5 分钟 |
| DeepSeek | API key → `api.deepseek.com/user/balance` | 10 分钟 |

- 程序自己只读取登录信息，不改写。Codex 的令牌过期后会提示，正常用一次 codex 即可恢复。
- Claude 的令牌约 8 小时过期一次。过期后，程序会先确认代理，再在后台运行官方命令行 `claude -p /usage`（需 Claude Code ≥ 2.1.351），由它刷新自己的登录。这条命令不调用模型，不消耗额度；运行时不加载 hooks、插件和 MCP，也不留会话记录。失败时最多每 10 分钟再试一次。
- Claude 的整个登录到期后无法自动刷新，需要运行 `claude auth login` 重新登录。
- Codex 和 Claude 的接口不是公开文档化的 API，对方改动后可能需要更新本程序。
- DeepSeek key 存在 Windows 凭据管理器（`quota-bar/deepseek-api-key`），也可以改用环境变量 `DEEPSEEK_API_KEY`。
- 显示偏好和代理保护开关存在 `%USERPROFILE%\.quota-bar\config.json`。

## 排查

```powershell
.\dist\quota-bar.exe --check | Out-String
```

会查询一次并打印结果，不输出任何凭据。结果里有你的额度和余额，公开粘贴前请先检查。

## 构建

```powershell
cargo test
cargo build --release
```

需要 Windows 11 和 Rust（GNU 或 MSVC 工具链均可）。编译产物默认在 `target\release\quota-bar.exe`，把它复制到 `dist\` 即可，复制前先退出正在运行的程序。

如果项目放在网盘同步目录里，可以新建 `.cargo\config.toml` 设置 `build.target-dir`，把中间文件放到同步目录之外（该文件不会提交）。

## 代码结构

| 文件 | 内容 |
| --- | --- |
| `src/providers.rs` | 四家额度的读取与解析 |
| `src/guard.rs` | 代理保护 |
| `src/worker.rs` | 后台轮询、失败重试、限流等待 |
| `src/view.rs` | 额度条、列表、详情的排版 |
| `src/app.rs` | 嵌入任务栏、面板窗口、菜单 |
| `src/gfx.rs` | Direct2D 绘制 |
| `src/keydialog.rs`、`src/config.rs` | key 输入窗口、本地设置 |

## 许可证

本项目使用 [MIT 许可证](LICENSE)。品牌图标不在授权范围内。

## 致谢

额度接口、解析规则、界面样式和图标参考 [stablyai/orca](https://github.com/stablyai/orca)（MIT，Copyright (c) 2026 Lovecast Inc.），许可证全文见 `THIRD_PARTY_LICENSES.txt`。各品牌图标归其所有者所有。
