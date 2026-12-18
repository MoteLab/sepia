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

## 阅读模式

在「排版」里选择单页、双页或连续滚动。切换模式、缩放和调整窗口后，阅读器会按原文位置恢复。双页按从左到右的顺序显示，每次翻一组。正文区宽度不足 600 个逻辑像素时临时显示单页，展开窗口后恢复双页。

连续滚动支持鼠标滚轮和触控板。上下键按行移动，空格和 Page Down 向下滚动一屏并保留一行，Page Up 向上滚动。到达当前分片或章节的末尾后，继续滚动会进入下一段内容。Home 和 End 定位到本章开头和末尾。

多章节书籍的进度先按 EPUB 中各章的未压缩大小估算，状态栏用「约」标识。首屏绘制后，阅读器在后台逐章统计正文字符数，完成后去掉「约」。进度可能随之变化，阅读位置保持不变。章节解析失败或后台解压额度不足时保留估算值。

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

其中 `spine-1000.epub` 包含 1000 个独立章节，前半本有额外的 HTML 注释。以下命令检查首屏是否只解压当前章，以及校准后前 500 章是否占全书的 50%。

```sh
cargo xtask samples
cargo test --locked -p sepia-app --bin sepia thousand_chapters -- --ignored --nocapture
```

单次无窗口测试用 `cargo run --locked --release -- --bench example.epub`，测量空窗启动时改用 `--empty-window`。

## 翻页诊断

生成样本后，运行离屏基准测量翻页和调整字号的延迟。

```sh
SEPIA_FRAME_LOG=1 cargo test --locked --release -p sepia-app --bin sepia frame_bench::input_to_paint -- --ignored --exact --nocapture
```
