# Sepia

以 Rust 和 CPUI 实现的桌面 EPUB 2/3 阅读器。开发前安装 Rustup 和 Git LFS，在仓库根目录运行命令。Rustup 会按 `rust-toolchain.toml` 选用 Rust 1.100.1 和配套的 rustfmt、Clippy。克隆时请取回 `assets/fonts` 下的 LFS 字体。

```sh
cargo run --locked
cargo run --locked --release -- example.epub
cargo run --locked --release -- --bench
cargo run --locked --release -- --bench example.epub
cargo run --locked --release -- --empty-window
```

不传书籍时打开内置文本样本。用 `--progress-file target/demo-progress.json` 为手动试读指定独立的进度文件。`--bench` 执行一次无窗口基准，`--empty-window` 只创建空窗。

## 模块与依赖

| 业务 crate | 职责 | 允许直接依赖的工作区成员 |
| --- | --- | --- |
| sepia-core | 文档模型、阅读锚点、分片、JSON 进度 | 无 |
| sepia-epub | EPUB 归档、资源限制、HTML/CSS 解析与目录 | core |
| sepia-layout | 字体、文本整形、分页、锚点映射 | core |
| sepia-render | 图像解码、页面光栅化与缓存 | core、layout |
| sepia-app | 命令行、CPUI 窗口、阅读交互与后台任务 | core、epub、layout、render |

只有 `sepia-app` 可直接依赖 CPUI。`xtask` 是开发工具，业务 crate 不能依赖它。`check-deps` 读取 Cargo 元数据中的包名，检查可选依赖、特定平台依赖、构建依赖和开发依赖。

Dev 构建保留源码行号，第三方依赖使用 `opt-level = 2`。首次编译较慢，排版调试可直接使用增量构建。测量性能时使用 Release。

## 本地检查

Windows MSVC 工作流使用以下命令。关闭默认特性可以验证无 SVG 解码的构建。

```sh
cargo fmt --all --check
cargo xtask check-deps
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings
cargo test --workspace --locked --no-default-features
```

## 可复现的 EPUB 基准

```sh
cargo xtask samples
cargo xtask bench
```

`samples` 在 `target/samples` 生成混排、两种分段的 2 MiB 单章、千项目录、大图和 SVG 样本。`bench` 会重新生成这些文件，逐本启动独立 Release 进程，测量开书、解析首章、排版首个分片和绘制第一页。每本书预热 3 次、采样 30 次，使用 1200 × 900 物理像素视口和 1.5 倍缩放。字体上下文复用，每轮新建渲染器。

各阶段的 P50、P95 和可用的进程内存峰值写入 `target/epub-bench.txt`。对比改动前后的性能时请在同一台机器上运行，并在复测前另存上一次输出。两个命令都不使用个人书籍和阅读进度。

## 翻页诊断

`SEPIA_FRAME_LOG=1` 开启 CPUI 帧计时并将诊断写入标准错误。默认关闭，不采集帧数据，也不请求额外刷新。复测离屏交互时先运行 `cargo xtask samples`，再执行下列命令。

```sh
SEPIA_FRAME_LOG=1 cargo test --locked --release -p sepia-app --bin sepia frame_bench::input_to_paint -- --ignored --exact --nocapture
```

在 PowerShell 中先执行 `$env:SEPIA_FRAME_LOG = '1'`，再运行上面从 `cargo test` 开始的部分。结束后执行 `$env:SEPIA_FRAME_LOG = $null`。

离屏基准在 CPUI 中连续翻页、交替增减字号。每组预热 4 次，分别统计 60 次翻页和 30 次字号调整的 P50/P95。`target` 下的临时进度目录会随测试结束清理。手动试读时也可以开启诊断，例如 `SEPIA_FRAME_LOG=1 cargo run --release --locked -- --progress-file target/demo-progress.json target/samples/mixed.epub`。

| 日志字段 | 含义 |
| --- | --- |
| `input`、`request`、`action` | 输入序号、派发请求序号和操作类型。排队翻页保留原始输入起点 |
| `status` | `complete` 已取得帧计时，`cancelled` 已派发但丢弃，`undispatched` 未派发，`error` 加载失败，`unconfirmed` 未能取回计时 |
| `boundary` | 相对上次采纳页面的变化，含同片、跨片、跨章、切书和首次打开 |
| `cache`、`layout_reused` | 页面缓存命中情况和排版是否复用 |
| `dispatch_us`、`queue_us` | 处理输入到派发、派发到后台开始处理 |
| `layout_us`、`render_us`、`adopt_us` | 排版耗时、光栅化耗时、处理输入到 UI 接受结果的累计耗时 |
| `persist_us` | 采纳页面后执行进度保存逻辑的耗时。锚点未变时跳过写盘 |
| `cpui_input_us`、`cpui_layout_us`、`cpui_paint_us`、`cpui_total_us` | 目标页面所在帧的 CPUI 输入、构建与布局、绘制和总耗时 |
| `input_frame_to_paint_us` | 输入所在帧开始到目标页面 CPUI 帧结束的估计值，包括采纳后的进度保存。排除取回计时的下一帧等待 |

诊断只记录序号、固定标签和时长，不写入正文、书名或本地路径。CPUI 在下一帧才提供上一帧的计时，开启诊断后每个新页面请求一次补帧。桌面窗口下该指标不能确认显示器呈现时刻。离屏基准会额外核对 CPUI 的绘制结果。
