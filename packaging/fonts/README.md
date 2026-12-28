# Sepia 字体来源

正文沿用读者选择的字体与系统回退。天城文及部分符号缺字时，排版引擎按需载入 Noto Sans Devanagari 和 Noto Sans Symbols 2。它们来自 Ubuntu 的 `fonts-noto-core` 20201225-2，保持原文件，使用 [SIL OFL 1.1](../../assets/fonts/licenses/NotoFallback-OFL.txt)。这两款字体也可用于界面文本回退。

[Google Fonts 的 Noto Sans SC](https://github.com/google/fonts/tree/main/ofl/notosanssc) 依据[原许可](../../assets/fonts/licenses/NotoSansSC-OFL.txt)制作了两个已更名的静态字形子集，字重为 440。

- `assets/interface/SepiaInterface.ttf` 内嵌固定界面文字、基础拉丁字母和标点。
- `assets/fonts/SepiaTitles.ttf` 在显示书名、目录和摘录时按需载入。覆盖范围来自 GB 2312 汉字、Big5 常用字和扩展拉丁、假名等字符集合。未收录字符继续使用系统回退。排版引擎不会把它当作正文字体。

常规构建只需用 Git LFS 取回仓库中的字体。如需复现上述两个子集，使用 Python 与 fonttools 4.69.1，在仓库根目录运行以下命令。脚本会校验 `NotoSansSC[wght].ttf` 的 SHA-256（`a3041811a78c361b1de50f953c805e0244951c21c5bd412f7232ef0d899af0da`）并重新生成两个子集：

```sh
python3 packaging/fonts/subset.py '/path/to/NotoSansSC[wght].ttf'
```
