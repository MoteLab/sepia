# 阅读主题与对比度

默认的「暖纸」保留一点暖色，纸面、状态栏和侧栏的黄调接近。原版「暖黄」的纸面是 `#F6EFE2`，状态栏是 `#EBE1CE`，侧栏是 `#EFE6D5`。三者在 CIELAB（sRGB、D65）中的 b* 分别为 +7.12、+10.51、+9.37。新版为 +3.12、+3.15、+3.14。b* 正值越大越偏黄，不能用亮度对比度判断黄调。

| 主题 | 纸面、工具栏及目录 | 正文 | 辅助文字 | 链接 | 窗口背景及状态栏 | 设置侧栏及分组 |
| --- | --- | --- | --- | --- | --- | --- |
| 暖纸 | #F6F4EE | #33312D | #69645C | #875332 | #EAE8E2 | #EFEDE7 |
| 纸白 | #FCFCFA | #1C1E21 | #626871 | #396598 | #F2F2EF | #F6F6F3 |
| 青绿 | #E8F0E6 | #243027 | #556659 | #306942 | #DCE7D9 | #E0EBDD |
| 夜间 | #181A1E | #D0D4DA | #969EAB | #82AEE0 | #1F2228 | #1C1E24 |

以下数值是未抗锯齿的不透明色对比度，均以 1 为基准。辅助文字包括引用和图注。暖纸主题的界面主次文字分别使用 `#2A2824` 和 `#5F5A52`，状态栏进度使用后者。其他主题的进度沿用表中的辅助文字颜色。

| 主题 | 正文与纸面 | 辅助文字与纸面 | 链接与纸面 | 进度与状态栏 |
| --- | ---: | ---: | ---: | ---: |
| 原暖黄 | 12.22 | 4.04 | 4.70 | 3.56 |
| 暖纸 | 11.80 | 5.34 | 5.76 | 5.58 |
| 纸白 | 16.26 | 5.47 | 5.86 | 5.01 |
| 青绿 | 11.81 | 5.26 | 5.59 | 4.80 |
| 夜间 | 11.71 | 6.45 | 7.53 | 5.90 |

## 选色依据

- [Firefox 阅读模式](https://github.com/mozilla-firefox/firefox/blob/main/toolkit/themes/shared/aboutReader.css) 的 Sepia 用 `#F4ECD8` 配 `#5B4636`，正文对比度 7.51，背景 b* 为 +10.66。比原暖黄更黄。
- [Readium CSS 的默认颜色](https://github.com/readium/readium-css/blob/develop/css/dist/ReadiumCSS-before.css) 是 `#FFFFFF` 配 `#121212`，对比度 18.73。暖纸比纯白略暗，保留与纸白的区别。
- 按 [WCAG 2.2 相对亮度](https://www.w3.org/TR/WCAG22/#dfn-relative-luminance) 计算，较亮和较暗颜色的相对亮度各加 0.05 后相除。正文采用[增强对比度](https://www.w3.org/TR/WCAG22/#contrast-enhanced)的 7∶1，辅助文字和链接采用[最低对比度](https://www.w3.org/TR/WCAG22/#contrast-minimum)的 4.5∶1。这里仅检查指定色对，不代表整套应用通过了无障碍认证。

运行 `cargo test --locked -p sepia-core reading_text_and_controls_meet_contrast_targets` 检查三种前景色与三种背景色的组合。人工对照时保持同一段文字、字号、屏幕亮度和色温，查看纸面、引用和状态栏，再打开目录检查侧栏。
