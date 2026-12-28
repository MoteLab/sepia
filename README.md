<p align="center">
  <img src="./assets/icons/paper-wing-warm-gold.png" width="84" height="84" alt="Sepia" />
</p>

<h1 align="center">Sepia</h1>

<p align="center">
  轻量、零 GPU / 零 WebView 依赖的桌面 EPUB  阅读器，基于 Rust 与 <a href="https://cpui.io">CPUI</a> 构建。
</p>

<p align="center">
  <a href="https://github.com/MoteLab/sepia/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/MoteLab/sepia/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="./LICENSE-MIT"><img alt="License" src="https://img.shields.io/badge/License-MIT%20OR%20Apache--2.0-blue" /></a>
  <a href="https://github.com/DEEIX-AI/cpui"><img alt="Built with CPUI" src="https://img.shields.io/badge/Built%20with-CPUI-6e40c9" /></a>
  <img alt="Rust" src="https://img.shields.io/badge/Rust-2024-b7410e" />
  <img alt="Platforms" src="https://img.shields.io/badge/Platforms-Windows%20%7C%20Linux%20%7C%20macOS-555" />
</p>

<p align="center">
  <a href="https://github.com/MoteLab/sepia/releases/latest">下载最新版本</a> · <a href="#从源码构建">从源码构建</a> · <a href="https://github.com/MoteLab/sepia/issues">问题反馈</a>
</p>

## 特性

- **原生轻量**：Rust + CPUI 原生渲染，无 GPU、Electron 或 WebView 依赖，空闲零轮询。
- **中文横排**：支持中文标点禁则、中西文微距、两端对齐，单页 / 双页 / 连续滚动切换保持阅读位置。
- **主题与字体**：内置暖纸、纸白、青绿、夜间四套主题，正文默认使用系统字体。在「设置 → 排版 → 字体」中可选择已安装字体或内置的霞鹜文楷、Literata、JetBrains Mono。选定主字体后，可按使用顺序勾选后备字体。
- **书架与工具**：本地 SQLite 书架与多窗口进度同步，支持两级 BLAKE3 文件识别、全文搜索、书签与脚注弹窗。
- **安全与可控**：EPUB 按需解压与后台进度校准，内置资源安全上限，常驻缓存严格限制在 88 MiB 以内。

## 下载与安装

前往 [GitHub Releases](https://github.com/MoteLab/sepia/releases/latest) 下载预构建包（均附 `SHA256SUMS.txt`，内置完整字体与 OFL 许可）：

- **Windows x64 安装版**（`Sepia-*-windows-x64-setup.exe`）：当前用户安装，支持 `.epub` 文件关联、中文路径直开与开始菜单快捷方式
- **Windows x64 便携版**（`Sepia-*-windows-x64-portable.zip`）：解压即用，免安装
- **Linux x64 / macOS arm64**（`Sepia-*-linux-x64.tar.gz` / `Sepia-*-macos-arm64.tar.gz`）：解压后直接运行 `sepia`

## 从源码构建

需要安装 [Rustup](https://rustup.rs)（自动选择 `rust-toolchain.toml` 锁定的工具链）和 [Git LFS](https://git-lfs.com)（用于拉取内置字体，界面与回退字体来源及复现方法见 [packaging/fonts/README.md](packaging/fonts/README.md)）：

```sh
git lfs pull
cargo run --locked
cargo run --locked --release -- book.epub
```

### 工作区结构

仅 `sepia-app` 直接依赖 CPUI，其余核心模块均可无窗口独立编译与测试：

| Crate | 职责 |
| --- | --- |
| `sepia-core` | 文档 IR、`BookSource`、阅读锚点与主题 |
| `sepia-epub` | EPUB 2/3 解析、精选 CSS 映射与资源护栏 |
| `sepia-layout` | 字体栈、文本塑形、中文断行与分页/滚动布局 |
| `sepia-render` | 字形光栅化、图片/SVG 解码与 LRU 缓存 |
| `sepia-storage` | SQLite 书库、文件指纹与原子配置 |
| `sepia-app` | CPUI 桌面壳、书架/阅读界面与 Worker 调度 |
| `xtask` | 依赖边界检查、回归测试、截图与性能基准 |

### 开发检查与回归

```sh
cargo fmt --all --check
cargo xtask check-deps
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings
cargo test --workspace --locked --no-default-features
```

回归测试、无头排版截图与性能基准：

```sh
cargo xtask regress      # 六类 EPUB 样本全量回归（报告写入 target/v10-regression/report.md）
cargo xtask snapshots    # 生成无头排版截图（输出至 target/snapshots/）
cargo xtask bench        # 生成基准样本并运行无窗口 Release 基准
cargo xtask perf         # 测量冷启动、首屏、空闲 CPU、常驻内存与发布体积
```

### Windows 打包与验证

在 Windows 上安装 [NSIS 3](https://nsis.sourceforge.io) 并拉取 Git LFS 字体后：

```powershell
cargo build --release --locked -p sepia-app --bin sepia
.\packaging\windows\package.ps1
.\packaging\windows\verify.ps1
```

产物输出至 `dist/`，包含 NSIS 安装包、便携 ZIP 与 `SHA256SUMS.txt`。

## 开源许可

Sepia 本身采用 [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE) 双重许可开源。
