//! Embedded text fixtures shared by workspace unit and integration tests.

pub const CHINESE: &str = "\
第一章　秋夜读书

窗外起风了，梧桐叶贴着青砖墙一路翻滚过去，发出沙沙的声响。案头那盏老旧的台灯微微偏着头，把暖黄色的光圈洒在摊开的书页上——纸面略微泛黄，墨迹清晰而不刺眼，连行尾的句号都像是轻轻按进纤维里的。

“你瞧，真正耐读的版面从来不喧宾夺主。”老先生合上书脊，指节在封面上轻叩了两下，“字距太紧则局促，行距太疏则涣散；标点若孤零零落到下一行开头，读到兴头处便像忽然踩空了一级台阶。”

我点点头，又翻回前几页细看。长段落里有顿号、分号、破折号、省略号，还有嵌套的双引号与书名号：《东京梦华录》《陶庵梦忆》《浮生六记》……每一行收束得都极从容，既没有被生硬裁断的半行字，也没有突兀的留白。

至于偶见的生僻字与异体字——譬如“饕餮”“踽踽独行”“氤氲”“霪雨霏霏”“𠂔”“龘”——若主字体未收录，引擎也应当无缝回退到系统后备字库，而不是在纸面上留下刺眼的空白方框（□）。

第二章　慢下来的阅读

现代屏幕越来越亮，信息流越来越快，可静下心读完一本长书的体验却反而稀缺起来。人们总以为阅读器不过是把文字画到窗口里，真正用上三五个小时，才会察觉那些细微之处的差别：

第一，字体边缘不能发虚，也不能因为错误的缩放比例而出现彩色镶边。无论是在 100%、125%、150% 还是 200% 缩放的显示器上，文字都应该严格对齐物理像素。

第二，翻页与调整字号必须干脆利落。改变主题配色时，正文版式纹丝不动；拖拽窗口边缘或增减字号后，视线原本停留的那一句仍稳稳落在当前页顶端，不让人在茫茫字海里重新寻找刚才读到哪里。

第三，软件自身要足够克制。静坐读书的半小时里，风扇不该转起来，内存不该一路攀升，一切后台预热与索引都应当悄无声息地完成，在不需要时彻底休眠。

夜深了，风渐渐小下去。杯中残茶已凉，但这一页恰好翻到章节末尾，合上灯时，心里竟有久违的踏实感。";

pub const ENGLISH: &str = "\
Chapter 1: On Quiet Typography

Good typography is invisible until it fails. When you sit down with a well-set book, the eye glides across each line without noticing the quiet geometry holding the page together: generous margins, steady rhythm, balanced word spacing, and a typeface whose counters remain open even at modest sizes.

\"A reader should never have to fight the container,\" she remarked, tapping the edge of the notebook. \"Whether the text is set in Literata, Georgia, or a warm serif tuned for screens, every line break should feel intentional—never cramped, never stranded.\"

Consider the ordinary hazards of English prose: long compound words such as internationalization or counter-revolutionaries, hyphenated phrases, nested quotations ('like this inner remark'), em-dashes—which should not leave awkward gaps—and ellipses... All of them test how gracefully a layout engine measures runs, handles line breaking, and paginates paragraphs without splitting a single line in half across a page boundary.

Chapter 2: Rhythm, Contrast, and Patience

On desktop monitors ranging from standard 100% scaling to crisp 200% HiDPI panels, pixel alignment matters just as much as font design. A bitmap blitted at a fractional scale quickly turns crisp stems muddy. Aligning layout metrics to physical pixels and caching rasterized glyphs keeps frame times low while preserving the quiet clarity of printed paper.

When the reader resizes the window or bumps the font size from 18px to 22px, the book must not lose its place. By anchoring position to stable UTF-8 byte offsets within normalized semantic blocks, the viewport can reflow on demand and return immediately to the exact sentence where the reader paused.

And when nothing is changing—no page turns, no resizes, no searches—a truly lightweight reader does nothing at all. Zero polling, zero idle redraws, and a calm surface waiting for the next keystroke.";

pub const MIXED: &str = "\
Sepia 中英混排与排版压力测试

在 Rust 生态中构建零 GPU 依赖的桌面阅读器，核心渲染链路可以拆解为：CPUI 窗口宿主 → Parley 文本塑形（Text Shaping）→ Swash 灰度光栅化 → RGBA Bitmap 1:1 物理像素呈现。这条管线完全绕过了 Chromium / WebView，在 1080p 与 4K（3840×2160）屏幕上都能严控常驻内存预算（目标 ≤ 88 MiB 缓存上限）。

1. 标点与断行边界测试（CJK + Latin）
当一句话里同时出现“中文引号”、（全角括号）、《书名号》、英文缩写（如 EPUB 3.3、UTF-8、DPI 125%/150%）、长标识符 `ReadingAnchor::from_byte_index` 以及破折号——例如“这是一段测试文本”——排版引擎既要保证行首不落入句号、逗号、右括号，又要避免长英文单词撑破栏宽。

2. Unicode 大小写折叠与字节偏移一致性
诸如 “İstanbul”、“Straße”、“café”、“你好 Rust 📚” 等字符串中，UTF-8 字节长度与 Unicode 标量值个数、字素簇（Grapheme Cluster）个数均不相同。因此 Sepia 全链路统一采用规范化文本 `plain_text` 的 UTF-8 `byte_offset`（与 `parley::Cluster::from_byte_index` 对齐），在改变字号、切换主题（Day / Sepia / Sage / Night）或拖拽窗口宽度时，精准恢复到用户原本阅读的那一行。

3. 性能与异步唤醒模型
所有耗时操作（排版、分页、光栅化）都在后台 Worker 线程按优先级执行，完成后封装带 `layout_generation` 与 `paint_generation` 的 `RenderResult`，通过 CPUI 的 `Waker::wake()` 主动唤醒主线程更新画面；快速连翻时，主线程直接丢弃过期版本号的结果，杜绝闪现旧页。

4. 粗体与多字重对比说明
在正文渲染中，标题采用较粗字重与较大字号，正文采用常规字重；同时验证 `18px / 20px / 24px` 切换以及生僻字（如“饕餮、氤氲、踽踽、龘”）自动回退到系统字体后，字形缓存（LRU 8 MiB）能否正确命中且不产生越界或残缺。";

pub const LONG_PARAGRAPH: &str = "\
这是一段刻意构造的超长单段落压力测试文本，用来模拟现实中某些粗制滥造的 EPUB 文件把整章甚至数千字塞进同一个 <p> 标签里的极端场景。清晨六点半，城市的轮廓还浸在淡灰色的薄雾里，远处的立交桥像一条缓慢苏醒的铁带，车灯连成细碎而克制的光点。老陈背着装满旧书的帆布包走出地铁口，冷空气立刻钻进领口，他顺手把围巾往上拉了拉，心里琢磨着今天要整理的那批民国旧刊和现代译本。书店的卷帘门拉起来时发出清脆的金属摩擦声，室内立刻弥漫出一股熟悉的味道——那不是霉味，而是木架、陈纸、牛皮胶与淡淡松木油混合在一起的气息。他先把前一天打包好的几箱书搬到靠窗的长桌上，一一拆封、清点、核对版权页和印次，遇到散页或脱胶的本子，就放到左手边的修补托盘里，等午后阳光斜照进来时再慢慢用浆糊和宣纸加固。很多人来书店闲聊时总爱问：如今手机和平板那样方便，为什么还要花心思计较一页纸的留白、一行字的字数、一段话的呼吸感？老陈通常不急着反驳，只是倒两杯热茶，把同一部中篇小说的两种版本摊在桌面上让人自己看——一本排得密不透风，天头地脚挤得只剩一条细缝，标点乱撞，读不到三页眼睛就发酸；另一本则版心从容，字形清朗，段首稳稳缩进两格，中英文夹杂处也留着恰到好处的喘息空间，读上半个钟头依然神清气爽。其实数字阅读何尝不是如此？技术从来不该是阅读体验的借口，屏幕尺寸千变万化，DPI 从 100% 一路跨到 125%、150%、200%，如果软件偷懒地把整张低分位图拉大糊在屏幕上，再好的字体也会失去骨力；反过来，如果每一次翻页都要启动一个庞大的浏览器内核、吃掉几百兆内存、连调个字号都要卡顿半秒，阅读原本的静气也就荡然无存了。于是他常想，一款称手的桌面阅读器，最好就像一盏亮度刚好、色温柔和、开关清脆的案头台灯：打开即亮，翻页无声，换肤不重排，缩放不丢位，不管面对的是十万字的随笔集、五百万字的网络长篇，还是像眼前这段足足绵延几十行的超长段落，它都能稳稳当当地排成整齐舒展的页码，在每一页的起止之间做到不多一字、不少一行、不裁半格，让读者的注意力只停留在文字本身的温度与重量上。说到这里，窗外的薄雾已经散得差不多了，第一缕带着暖意的阳光越过对面楼顶，斜斜地落在木桌上，把摊开的纸页照出细密的纹理；老陈擦了擦眼镜，翻开今天的第一本书，记下当前的页码与锚点，准备迎接这一天安静而漫长的阅读时光。清晨六点半，城市的轮廓还浸在淡灰色的薄雾里，远处的立交桥像一条缓慢苏醒的铁带，车灯连成细碎而克制的光点。老陈背着装满旧书的帆布包走出地铁口，冷空气立刻钻进领口，他顺手把围巾往上拉了拉，心里琢磨着今天要整理的那批民国旧刊和现代译本。书店的卷帘门拉起来时发出清脆的金属摩擦声，室内立刻弥漫出一股熟悉的味道——那不是霉味，而是木架、陈纸、牛皮胶与淡淡松木油混合在一起的气息。他先把前一天打包好的几箱书搬到靠窗的长桌上，一一拆封、清点、核对版权页和印次，遇到散页或脱胶的本子，就放到左手边的修补托盘里，等午后阳光斜照进来时再慢慢用浆糊和宣纸加固。很多人来书店闲聊时总爱问：如今手机和平板那样方便，为什么还要花心思计较一页纸的留白、一行字的字数、一段话的呼吸感？老陈通常不急着反驳，只是倒两杯热茶，把同一部中篇小说的两种版本摊在桌面上让人自己看——一本排得密不透风，天头地脚挤得只剩一条细缝，标点乱撞，读不到三页眼睛就发酸；另一本则版心从容，字形清朗，段首稳稳缩进两格，中英文夹杂处也留着恰到好处的喘息空间，读上半个钟头依然神清气爽。其实数字阅读何尝不是如此？技术从来不该是阅读体验的借口，屏幕尺寸千变万化，DPI 从 100% 一路跨到 125%、150%、200%，如果软件偷懒地把整张低分位图拉大糊在屏幕上，再好的字体也会失去骨力；反过来，如果每一次翻页都要启动一个庞大的浏览器内核、吃掉几百兆内存、连调个字号都要卡顿半秒，阅读原本的静气也就荡然无存了。于是他常想，一款称手的桌面阅读器，最好就像一盏亮度刚好、色温柔和、开关清脆的案头台灯：打开即亮，翻页无声，换肤不重排，缩放不丢位，不管面对的是十万字的随笔集、五百万字的网络长篇，还是像眼前这段足足绵延几十行的超长段落，它都能稳稳当当地排成整齐舒展的页码，在每一页的起止之间做到不多一字、不少一行、不裁半格，让读者的注意力只停留在文字本身的温度与重量上。";

pub fn by_name(name: &str) -> &'static str {
    match name {
        "chinese.txt" => CHINESE,
        "english.txt" => ENGLISH,
        "mixed.txt" => MIXED,
        "long-paragraph.txt" => LONG_PARAGRAPH,
        other => panic!("unknown test fixture: {other}"),
    }
}
