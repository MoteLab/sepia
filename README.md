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

## 目录与设置

点击左上角的侧栏图标或按 `Ctrl+B` 切换目录。展开时，当前章节或小节会高亮并滚入视野。点击目录顶部的文件夹图标打开 EPUB，取消选择后目录会保持展开。浏览其他条目后，点击右上角的定位图标可回到当前条目。按 Esc 也可收起目录。

在「设置 → 外观 → 界面 → 目录遮盖」中可以选择目录展开时的正文布局。

- 「原位遮盖」为默认方式。目录临时盖住左侧正文，字号、分页和阅读位置保持不变。选择章节或点击正文会收起目录。
- 「调整正文区域」让目录与正文并排显示。正文随目录移动，途中保持原有换行和页码。若可用行宽改变，阅读器会按目标宽度预先分页，等目录到位、新页就绪后一起更新正文与页码。空间不足时会临时缩小页边距。跳转章节和点击正文翻页时，目录保持展开。

点击右下角的齿轮或按 `Ctrl+,` 打开独立的设置窗口。macOS 上用 `⌘B` 切换目录，用 `⌘,` 打开设置。可以在左上角搜索设置，按 Esc 清空搜索或关闭窗口。改动过的选项旁会显示「恢复默认」，窄窗口下显示为「重置」。

- 「外观」提供暖纸、纸白、青绿、夜间四种[阅读主题](docs/reading-themes.md)，默认为暖纸。「缩放比例」同时调整界面和正文，范围为 80% 至 150%，默认 100%。
- 「排版」可以切换阅读模式、调整正文字号、行距和页边距。「限制行宽」默认开启，宽窗口下正文居中，每栏最多约 42 个全角字。关闭后使用页边距以内的全部宽度。
- 「快捷键」列出目录、设置、翻页和章节跳转的按键。

「外观」下的状态栏和动态效果默认开启。状态栏从底部滑入或淡出收起，正文、页码和目录滚动位置保持不变，齿轮始终在右下角。关闭动态效果后，目录、状态栏和控件会直接切换到目标状态。

系统标题栏默认关闭，可拖动顶部空白区域移动窗口，双击最大化或还原。开启后由桌面环境绘制边框和标题栏。

设置即时生效，关闭设置窗口或退出时保存至应用配置目录的 `settings.json`，所有书籍共用。

## 阅读模式

在「设置」的「排版」里选择单页、双页或连续滚动。切换模式、缩放和调整窗口后，阅读器会按原文位置恢复。双页按从左到右的顺序显示，每次翻一组。正文区宽度不足 600 个逻辑像素时临时显示单页，展开窗口后恢复双页。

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

将鼠标悬停在状态栏右侧的信息图标上，可查看阅读锚点、DPI、排版与光栅耗时以及缓存占用。生成样本后，运行离屏基准测量翻页和调整字号的延迟。

```sh
SEPIA_FRAME_LOG=1 cargo test --locked --release -p sepia-app --bin sepia frame_bench::input_to_paint -- --ignored --exact --nocapture
```
