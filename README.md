# Sepia

基于 Rust 和 CPUI 的桌面 EPUB 2/3 阅读器，支持目录跳转、图文排版、主题切换和阅读进度恢复。

## 运行

安装 Rustup 和 Git LFS 后，在仓库根目录执行以下命令。Rustup 会自动选择项目指定的工具链。

```sh
git lfs pull
cargo run --locked
cargo run --locked --release -- example.epub
```

不传文件时打开内置样本。阅读进度默认保存在应用本地数据目录的 `progress.json`，可用 `--progress-file target/demo-progress.json` 指定试读记录。崩溃日志保存在同一数据目录的 `logs/panic.log`。

默认使用暖纸，可从工具栏或「排版」切换到纸白、青绿或夜间。详见[阅读主题与对比度](docs/reading-themes.md)。

## 开发检查

`sepia-core` 定义文档模型和阅读进度，`sepia-epub` 解析书籍，`sepia-layout` 负责排版分页，`sepia-render` 绘制并缓存页面，`sepia-app` 管理窗口和阅读交互。只有 `sepia-app` 直接依赖 CPUI。

```sh
cargo fmt --all --check
cargo xtask check-deps
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

关闭 SVG 的检查命令见 [Windows CI](.github/workflows/ci.yml)。

## 性能基准

`cargo xtask samples` 在 `target/samples` 生成测试书籍。`cargo xtask bench` 会重新生成样本并将 Release 基准结果写入 `target/epub-bench.txt`。

单次无窗口测试用 `cargo run --locked --release -- --bench example.epub`，测量空窗启动时改用 `--empty-window`。

## 翻页诊断

生成样本后，运行离屏基准测量翻页和调整字号的延迟。

```sh
SEPIA_FRAME_LOG=1 cargo test --locked --release -p sepia-app --bin sepia frame_bench::input_to_paint -- --ignored --exact --nocapture
```
