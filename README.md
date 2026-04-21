# Copilot Accounts Manager

一个用 Rust 编写的 GitHub Copilot 账户管理工具，提供交互式终端用户界面来管理和监控 Copilot 账户。

## 功能特性

- 🖥️ 交互式终端用户界面 (TUI)
- 👤 账户信息管理
- 🔄 实时数据同步
- ⚡ 异步操作支持
- 📊 账户统计和分析

## 技术栈

- **UI框架**: Ratatui - 强大的 Rust TUI 框架
- **终端操作**: Crossterm - 跨平台终端控制
- **异步运行时**: Tokio - 高性能异步执行
- **HTTP客户端**: Reqwest - 现代化 HTTP 客户端
- **数据序列化**: Serde/Serde_json - 数据序列化和反序列化
- **日期时间**: Chrono - 日期时间处理
- **文件操作**: Dirs - 跨平台目录处理

## 快速开始

### 前置要求

- Rust 1.70+ ([安装 Rust](https://www.rust-lang.org/tools/install))

### 安装

```bash
git clone https://github.com/Leoi-JR/copilot-accounts-manager.git
cd copilot-accounts-manager
```

### 构建项目

```bash
cargo build --release
```

### 运行

```bash
cargo run --release
```

或直接运行编译后的二进制文件：

```bash
./target/release/copilot-accounts
```

## 项目结构

```
copilot-accounts-manager/
├── Cargo.toml           # 项目清单
├── Cargo.lock           # 依赖版本锁定
├── src/
│   └── main.rs          # 主程序入口
├── .gitignore           # Git 忽略规则
└── README.md            # 项目文档
```

## 开发

### 调试模式构建

```bash
cargo build
```

### 运行测试

```bash
cargo test
```

### 代码格式化

```bash
cargo fmt
```

### 代码检查

```bash
cargo clippy
```

## 贡献

欢迎提交 Issue 和 Pull Request！

## 许可证

MIT License

## 作者

[Leoi-JR](https://github.com/Leoi-JR)

---

**注意**: 这个项目用于管理 GitHub Copilot 账户，请确保遵守相关的服务条款和隐私政策。
