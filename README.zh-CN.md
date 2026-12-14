<div align="center">

<img src="assets/brand/tokencup.svg" width="88" alt="Tokencup 标志">

# Tokencup

**这周的额度，到底被哪个项目吃掉了？**

AI 编程的额度还剩多少、花在了哪里、订阅回没回本，一眼看清。<br>
支持 Claude Code、Codex、Antigravity、Kimi Code 等 17 个工具的桌面看板和浮窗。

**安装包 8.7 MB · CPU 占单个核心 1.7% · 8 毫秒查出 30 天用量**

[![MIT](https://img.shields.io/badge/license-MIT-f0643c)](LICENSE) ![Windows 10 / 11](https://img.shields.io/badge/Windows-10%20%2F%2011-3d8bff) ![Rust](https://img.shields.io/badge/engine-Rust-1d1f24?logo=rust) ![Tauri 2](https://img.shields.io/badge/app-Tauri%202-1d1f24?logo=tauri)

[English](README.md) · 简体中文

[安装](#安装) · [功能](#功能一览) · [性能](#性能) · [支持的工具](#支持的工具) · [隐私](#隐私) · [常见问题](#常见问题)

</div>

![Tokencup 总览和浮窗](docs/images/hero-zh.webp)

<p align="center"><sub>所有截图均为示例数据。</sub></p>

用订阅写代码，最要紧的是额度。工具只会告诉你“本周已用 70%”，不会告诉你这 70% 花在了哪里。Tokencup 读取你电脑上已有的记录，把答案摆出来。

## 功能一览

| 功&#8288;能&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp; | 能看到什么 |
|:--|:--|
| 📊 **用量和花费** | 花费、Token、请求数、缓存命中率和错误率。可看今天、24 小时、7 天、30 天或任意日期，并和上一段时间对比 |
| 📁 **项目** | 每个项目的花费、Token、趋势和所用模型，不同工具的用量合在一起看。git worktree 自动归到原仓库，也可以手动合并、改名或隐藏 |
| 💬 **会话** | 按标题、项目或模型搜索，查看时间线、Token 明细，以及 AI 干了多久、等了你多久 |
| ⚡ **实时状态** | 输出速度、正在跑的会话、上下文用量、缓存剩余时间，以及每个工具占用的 CPU 和内存 |
| 🏆 **模型榜** | 对比花费、输出速度、首字延迟、缓存命中率和错误率，还能看出模型是不是比上周慢了 |
| ⏳ **额度和余额** | 多个账号的 5 小时额度、周额度和单个模型的额度，附重置倒计时；也能看 API Key 套餐和余额 |
| 🔔 **预算和提醒** | 设置每日、每月预算，额度快用完时收到通知 |
| 💵 **价格** | 使用公开价格表，每天检查更新。中转站和私有模型可以自己填价格 |
| 📌 **浮窗和托盘** | 始终置顶，三种大小，可调透明度、鼠标穿透、快捷键呼出，全屏时自动隐藏 |
| ⌨️ **终端** | 在 Claude Code 状态栏、tmux 或命令提示符里显示今日花费和额度 |
| 🖥️ **多台电脑** | 用 6 位数字配对，用量汇总在你自己的网络里加密直传，不需要服务器 |
| 📥 **以前的记录** | 可以导入 cc-switch、Token Monitor、TokenTracker、codeburn、magpie 和 Claude-Code-Usage-Monitor 的历史，同一笔用量不会重复计算 |
| 🎁 **用量总结** | 任意一天、一周、一个月、一季度或一年的总结和分享卡片 |
| 🎨 **外观** | 浅色和深色主题、三套配色、中英文界面，按 `Ctrl+K` 快速跳转 |

## 性能

用量工具要整天陪着 AI 一起运行，就不该抢它们的资源。Tokencup 的后台用 Rust 编写，只读取日志里新增的部分。界面使用 Windows 自带的网页组件，安装包里不用再塞一个浏览器。

![Tokencup 平均占用单个 CPU 核心的 1.7%，12 个会话同时写入时占 2.4%。查询 30 天总览用 8 毫秒，终端状态栏用 29 毫秒。安装包 8.7 MB；cc-switch 为 21.8 MB，TokenTracker 为 84.0 MB，Token Monitor 为 121.9 MB，CodeBurn 为 129.7 MB。](docs/images/performance-zh.webp)

在 16 线程的电脑上，单个核心的 1.7% 约等于整个处理器的 0.1%。内存连同网页组件约 200 MB。看板和浮窗都关掉后，网页组件会退出，Tokencup 继续在托盘里运行。

<details>
<summary><b>这些数字怎么测的</b></summary>

2026 年 12 月 14 日测于 Windows 10，处理器为 Ryzen 7 9800X3D。配置低一些的电脑会慢一点。

| 数字 | 测法 |
|---|---|
| 单个核心的 1.7%，内存 200 MB | 一台电脑正常使用一天：Tokencup 所有进程（含网页组件）11.4 小时的 CPU 时间；内存是最后一刻的专用工作集 |
| 单个核心的 2.4% | 示例数据，6 个 Claude Code 会话和 6 个 Codex 会话同时写入，持续一分钟，只算后台。`busy_sessions` |
| 8 毫秒 | 示例数据，只算数据库查询，不含画面绘制。`year_of_usage_performance` |
| 29 毫秒 | 示例数据，11 次的中位数，含程序启动。`year_of_usage_status_performance` |
| 安装包大小 | 各项目 GitHub 发布页上的 Windows x64 安装包，1 MB = 1,048,576 字节：Tokencup 0.1.0、[cc-switch](https://github.com/farion1231/cc-switch/releases) 4.0.54、[TokenTracker](https://github.com/mm7894215/TokenTracker/releases) 1.5.55、[Token Monitor](https://github.com/Javis603/token-monitor/releases) 0.109.0、[CodeBurn](https://github.com/getagentseal/codeburn/releases) 0.9.28 |

这些项目的功能范围不同，比如 cc-switch 还能切换供应商。这里只对比了安装包大小，没有测过其他软件的内存和速度。

代码样式的名字是本仓库里的基准测试，运行方法：`cargo test --release --workspace <名字> -- --ignored --nocapture`。

</details>

## 更进一步

### 看清额度花在哪

除了金额，Tokencup 还会算出每个项目、每次会话、每个模型用掉了**周额度的百分之几**，比如“这个项目用掉了 Claude 本周约 29% 的额度”。

![每个项目用掉的周额度](docs/images/projects-zh.webp)

同样是 1 美元的用量，不同模型消耗的额度可能差好几倍。Tokencup 会从你自己的用量里学出这个差别，Fast 模式也单独成行。这些数字是估算，所以都带误差范围；数据不够时会直接告诉你。

### 用完之前就知道

所有账号的 5 小时额度和周额度放在一处，附重置倒计时。按现在的速度撑不到重置时，会标出几点用完，也可以提前发通知。

![剩余额度、用完时间预测和各模型的额度消耗](docs/images/quota-zh.webp)

### 写代码时随时瞄一眼

浮窗始终置顶，有三种大小，显示实时输出速度、正在跑的会话、各订阅剩余额度和今日花费。按 `Ctrl+Shift+U` 显示或隐藏。另外还有托盘图标，以及给终端用的[状态栏命令](crates/cli/README.md)。

![三种大小的浮窗](docs/images/widget-zh.webp)

### 算算订阅值不值

每个账单周期都会对比：你付了多少订阅费，同样的用量按 API 价要花多少。

![每个账单周期的回本情况](docs/images/payback-zh.webp)

### 回顾你的一年

任意一周、一个月或自选时间段，都能生成分享卡片。每年 12 月 1 日到 1 月 31 日会开放“Vibecoding 年度总结”，把你的一年讲成故事，测出你是 16 种编程人格里的哪一种，还能导出海报。分享前可以隐藏金额和项目名。

![Vibecoding 年度总结中的四页](docs/images/wrapped-zh.webp)

## 安装

**Windows 10 / 11（x64）：** 从 [Releases](https://github.com/deepslit/tokencup/releases) 下载安装包，国内用户也可以从 [Gitee](https://gitee.com/deepslit/tokencup/releases) 下载。安装包还没有代码签名，Windows SmartScreen 会弹出提醒。如果页面上还没有版本，请先从源码构建。

**macOS 和 Linux：** 暂时没有安装包。自动测试会在这两个系统上打包、启动并导入示例数据，但还没有人在上面日常使用过。欢迎从源码构建，并[告诉我们哪里有问题](https://github.com/deepslit/tokencup/issues)。[测试范围和已知问题](docs/PLATFORMS.md)（英文）。

<details>
<summary><b>从源码构建</b></summary>

需要 Rust 稳定版、Node 22.12 以上、pnpm 10，以及 [Tauri 的系统依赖](https://tauri.app/zh-cn/start/prerequisites/)。

```bash
git clone https://github.com/deepslit/tokencup.git
cd tokencup
pnpm install
pnpm tauri build
```

安装包生成在 `target/release/bundle/`。

</details>

首次启动时，Tokencup 会自动找到你的工具、登录状态和以前用过的统计软件，不需要注册账号。

## 支持的工具

| | 工具 |
|---|---|
| **已用真实用量验证** | Claude Code、Codex、Antigravity、Kimi Code |
| **只用模拟记录测试过** | Gemini CLI、OpenCode、GitHub Copilot CLI、Grok Build、Qoder、ZCode、CodeBuddy Code、CodeBuddy IDE、WorkBuddy、Pi、Oh My Pi、MCode（MiniMax）、DeepSeek Harness |

如果你在用第二行的工具，欢迎[告诉我们](https://github.com/deepslit/tokencup/issues)数字对不对。

**额度和余额：** 支持 Claude、ChatGPT / Codex、Antigravity 订阅，以及 Kimi、GLM、MiniMax、MiMo、DeepSeek、OpenRouter、硅基流动等平台的 API Key 套餐和余额。厂商提供已用百分比时，才能估算每个项目占了多少额度。

## 隐私

- **数据留在你的电脑上。** 没有遥测，没有账号，没有云端。
- **不保存 AI 的回复和文件内容。** 会保存的有：会话标题（第一条提问的开头）、所在文件夹、git 分支、AI 改过的文件路径和运行过的命令名。
- **不改动其他软件的文件。** 只读取。
- **登录信息只发给对应的厂商**，用来查询剩余额度。Google 的登录权限从不使用，打开它的登录文件只为认出是哪个账号。
- **下载内容**包括公开价格表和每天从 GitHub 获取的新版信息。只有 GitHub 连不上时才会改问 Gitee，它只能看到你的 IP 地址。两项都可以在设置中单独关闭。只有点击“立即更新”才会下载安装包。

详见 [docs/PRIVACY.md](docs/PRIVACY.md)。

## 常见问题

**为什么百分比和厂商显示的不完全一样？**<br>
厂商只公布总数。Tokencup 估算的是这个总数怎么分到你的各项工作上，并把厂商的总数和自己的估算并排显示。

**我用的是订阅，为什么会显示美元？**<br>
那是同样的用量按 API 价要花的钱，不是你的账单。

**还有别的好工具吗？**<br>
有。想在终端里看报表，可以用 [ccusage](https://github.com/ryoppippi/ccusage)；想在 macOS 菜单栏看额度，可以用 [CodexBar](https://github.com/steipete/CodexBar)。Tokencup 擅长的是看清额度花在了哪里。

## 参与开发

```bash
pnpm dev                  # 只启动界面，使用示例数据
pnpm tauri dev            # 完整应用
cargo test --workspace
```

请先看 [CONTRIBUTING.md](CONTRIBUTING.md) 和 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

## 致谢

Tokencup 使用了 [cc-switch](https://github.com/farion1231/cc-switch) 等项目的 MIT 许可代码，完整名单见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。本项目与 Anthropic、OpenAI、Google 及文中提到的其他厂商没有关联。

[MIT](LICENSE)
