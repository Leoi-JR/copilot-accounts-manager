# Copilot Accounts Manager

一个用 Rust 编写的 GitHub Copilot 账户管理工具，包含两个二进制：

- **`copilot-accounts`** — 交互式 TUI，管理账户、查看用量、切换账户
- **`copilot-bridge-watch`** — 自动切号代理，配合 [betahi-copilot-bridge](https://github.com/betahi/copilot-bridge) 使用，在触发速率限制时自动切换账号并重启 bridge

## 功能特性

### copilot-accounts（TUI）
- 🖥️ 交互式终端界面，管理多个 GitHub Copilot 账号
- 🔐 GitHub 设备码授权，安全添加账号
- 📊 实时查看每个账号的 Premium 用量（已用/总量/剩余百分比）
- 🔄 一键切换当前使用账号

### copilot-bridge-watch（自动切号代理）
- 🚦 监听对外端口，透明代理所有请求到 copilot-bridge
- ⚡ 检测 429 速率限制响应，自动切换到用量最少的可用账号并重启 bridge
- 🕐 记录每个账号的限速时间（5小时冷却窗口），避免重复选到被限账号
- 💬 所有账号均耗尽时，直接在 Claude Code 对话框显示友好提示及各账号解禁倒计时
- 🔁 启动时自动选择 premium 剩余最多（且 used ≤ 297）的账号

## 快速开始

### 前置要求

- Rust 1.70+（[安装 Rust](https://www.rust-lang.org/tools/install)）
- Node.js + npx（用于运行 copilot-bridge）

### 安装

```bash
git clone https://github.com/Leoi-JR/copilot-accounts-manager.git
cd copilot-accounts-manager
cargo build --release
```

## 使用方法

### 1. 管理账号（TUI）

```bash
./target/release/copilot-accounts
```

| 快捷键 | 功能 |
|--------|------|
| `↑/↓` 或 `k/j` | 上下移动 |
| `Enter` 或 `s` | 切换到选中账号 |
| `a` | 添加新账号（GitHub 设备码授权） |
| `d` | 删除账号 |
| `r` | 刷新当前账号用量 |
| `q` / `Esc` | 退出 |

### 2. 自动切号代理

替代原来直接运行 `npx betahi-copilot-bridge@latest start`：

```bash
./target/release/copilot-bridge-watch --port 50041 --host 0.0.0.0
```

然后将 Claude Code（或其他工具）的 `ANTHROPIC_BASE_URL` 指向 watchdog 端口：

```
ANTHROPIC_BASE_URL=http://127.0.0.1:50041
```

> **端口说明**：`--port 50041` 是对外端口（Claude Code 连接这里），bridge 内部自动使用 `50042`（port+1），用户无需关心。

**支持透传任意 bridge 参数：**

```bash
./target/release/copilot-bridge-watch --port 50041 --host 0.0.0.0 --model claude-sonnet-4.6
```

**工作流程：**

```
Claude Code → copilot-bridge-watch（:50041）→ copilot-bridge（:50042）→ GitHub Copilot
                       ↓ 检测到 429
               查询所有账号用量
               切换到最优账号
               重启 copilot-bridge
```

**所有账号耗尽时，Claude Code 对话框直接显示：**

```
All Copilot accounts are rate limited.
Next available: jensoo-xcw in 2h 15m (resets at 03:41 UTC)
Other accounts: leoi33 in 3h 02m, kizy34 in 4h 55m
```

## 项目结构

```
copilot-accounts-manager/
├── Cargo.toml
├── src/
│   ├── lib.rs          # 共用逻辑（Account、fetch_usage、token 路径等）
│   ├── main.rs         # copilot-accounts TUI 入口
│   └── bin/
│       └── watchdog.rs # copilot-bridge-watch 入口
└── README.md
```

## 技术栈

- **TUI**: Ratatui + Crossterm
- **HTTP 代理**: Axum + Reqwest
- **异步运行时**: Tokio
- **CLI 参数**: Clap
- **数据序列化**: Serde / Serde_json
- **日期时间**: Chrono

## 许可证

MIT License

## 作者

[Leoi-JR](https://github.com/Leoi-JR)

---

**注意**：本项目用于管理 GitHub Copilot 账户，请确保遵守相关服务条款和隐私政策。
