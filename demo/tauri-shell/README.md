# Tauri 外壳 Demo（技术验证）

本目录是一个**独立的 Tauri 2 最小示例**，用于在 GitHub Actions 的 Windows
runner 上验证构建链：编译 Rust 后端、加载静态前端、打出 exe / 安装包。它与正式
客户端 `crates/openscan-client` 互不依赖，不参与主 Cargo workspace。

## 目录结构

```
demo/tauri-shell/
├── dist/                  # 静态前端（vanilla HTML/JS，无 npm 构建步骤）
│   └── index.html
└── src-tauri/
    ├── Cargo.toml         # 独立 [workspace]，脱离主工程
    ├── build.rs
    ├── tauri.conf.json
    ├── capabilities/      # 窗口权限声明
    ├── icons/             # 应用图标
    └── src/main.rs        # 后端 + greet 命令
```

## 为什么放在这里

正式客户端当前是「Rust 本地服务 + 浏览器打开内嵌页面」。此 Demo 用来评估将来
切换到 Tauri 原生窗口外壳的可行性：独立窗口、托盘、开机自启、系统通知等能力。
验证结论再决定是否迁移正式客户端。

## 构建

由 `.github/workflows/tauri-demo.yml` 在 `windows-latest` 上执行 `cargo tauri build`，
产物作为 workflow artifact 留存（草稿预发布，非正式发版）。

本地前置依赖（仅本机开发需要，CI 已托管）：Rust stable、WebView2 运行时、
Tauri CLI（`cargo install tauri-cli --version "^2"`）。
