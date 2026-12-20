use crate::{FillKind, FlowItem, PageDecoration, PageLayout, PositionedImage, PositionedLine};

pub(super) fn paginate_items(
    items: Vec<FlowItem>,
    margin_x: f32,
    margin_y: f32,
    content_w: f32,
    content_h: f32,
    scale: f32,
) -> Vec<PageLayout> {
    if items.is_empty() {
        return vec![PageLayout {
            page_index: 0,
            lines: Vec::new(),
            images: Vec::new(),
            decorations: Vec::new(),
        }];
    }

    let max_y = margin_y + content_h;
    let mut pages: Vec<PageLayout> = Vec::new();
    let mut cur_lines: Vec<PositionedLine> = Vec::new();
    let mut cur_images: Vec<PositionedImage> = Vec::new();
    let mut cur_decos: Vec<PageDecoration> = Vec::new();
    let mut cursor_y = margin_y;

    let flush_page = |pages: &mut Vec<PageLayout>,
                      cur_lines: &mut Vec<PositionedLine>,
                      cur_images: &mut Vec<PositionedImage>,
                      cur_decos: &mut Vec<PageDecoration>,
                      cursor_y: &mut f32| {
        let page_index = pages.len();
        pages.push(PageLayout {
            page_index,
            lines: std::mem::take(cur_lines),
            images: std::mem::take(cur_images),
            decorations: std::mem::take(cur_decos),
        });
        *cursor_y = margin_y;
    };

    let mut iter = items.into_iter();
    while let Some(item) = iter.next() {
        let page_non_empty =
            !cur_lines.is_empty() || !cur_images.is_empty() || !cur_decos.is_empty();
        match item {
            FlowItem::Rule {
                height_px,
                thickness_px,
                width_px,
                space_before,
                space_after,
                page_break_before,
            } => {
                let top_gap = if page_non_empty { space_before } else { 0.0 };
                if page_non_empty && (page_break_before || cursor_y + top_gap + height_px > max_y) {
                    flush_page(
                        &mut pages,
                        &mut cur_lines,
                        &mut cur_images,
                        &mut cur_decos,
                        &mut cursor_y,
                    );
                } else {
                    cursor_y += top_gap;
                }
                let rule_y = cursor_y + (height_px - thickness_px) * 0.5;
                let rule_x = margin_x + (content_w - width_px) * 0.5;
                cur_decos.push(PageDecoration {
                    x: rule_x,
                    y: rule_y,
                    width: width_px,
                    height: thickness_px,
                    kind: FillKind::Rule,
                });
                cursor_y += height_px + space_after;
            }
            FlowItem::Image {
                block_index,
                x,
                width,
                height,
                space_before,
                space_after,
                page_break_before,
                keep_with_next_h,
                data,
            } => {
                let top_gap = if page_non_empty { space_before } else { 0.0 };
                let needed = cursor_y + top_gap + height + keep_with_next_h;
                if page_non_empty && (page_break_before || needed > max_y) {
                    flush_page(
                        &mut pages,
                        &mut cur_lines,
                        &mut cur_images,
                        &mut cur_decos,
                        &mut cursor_y,
                    );
                } else {
                    cursor_y += top_gap;
                }
                cur_images.push(PositionedImage {
                    block_index,
                    byte_offset: 0,
                    x,
                    y: cursor_y,
                    width,
                    height,
                    resource_key: data.resource_key,
                    alt: data.alt,
                    alt_runs: Vec::new(),
                    is_svg: data.is_svg,
                    inline_svg: data.inline_svg,
                });
                cursor_y += height + space_after;
            }
            FlowItem::Line(line) => {
                let top_gap = if page_non_empty {
                    line.space_before
                } else {
                    0.0
                };
                let keep_with_next_h = if line.is_heading {
                    heading_following_height(&line, iter.as_slice(), content_h)
                } else {
                    0.0
                };
                let needed_bottom = cursor_y + top_gap + line.line_height_px + keep_with_next_h;
                if page_non_empty && (line.page_break_before || needed_bottom > max_y) {
                    flush_page(
                        &mut pages,
                        &mut cur_lines,
                        &mut cur_images,
                        &mut cur_decos,
                        &mut cursor_y,
                    );
                } else {
                    cursor_y += top_gap;
                }

                let top_px = cursor_y;
                let baseline_px = top_px + line.baseline_in_line;
                for mut image in line.images {
                    image.y += top_px;
                    cur_images.push(image);
                }

                if line.is_code {
                    cur_decos.push(PageDecoration {
                        x: margin_x,
                        y: top_px,
                        width: content_w,
                        height: line.line_height_px + 1.0,
                        kind: FillKind::CodeBg,
                    });
                }
                if line.is_blockquote {
                    cur_decos.push(PageDecoration {
                        x: margin_x + (6.0 * scale).round(),
                        y: top_px,
                        width: (3.0 * scale).max(2.0),
                        height: line.line_height_px + 1.0,
                        kind: FillKind::QuoteBar,
                    });
                }
                for deco in line.decorations {
                    cur_decos.push(PageDecoration {
                        x: margin_x + line.x_offset_px + deco.x,
                        y: baseline_px + deco.y_from_baseline,
                        width: deco.width,
                        height: deco.height,
                        kind: deco.kind,
                    });
                }
                if line.table_divider_after {
                    cur_decos.push(PageDecoration {
                        x: margin_x,
                        y: top_px + line.line_height_px + (line.space_after * 0.5),
                        width: content_w,
                        height: (1.0 * scale).max(1.0),
                        kind: FillKind::Rule,
                    });
                }

                cur_lines.push(PositionedLine {
                    clusters: line.clusters,
                    top_px,
                    baseline_px,
                    line_height_px: line.line_height_px,
                    x_offset_px: line.x_offset_px,
                    block_index: line.block_index,
                    byte_start: line.byte_start,
                    inline_offset: line.inline_offset,
                    byte_end: line.byte_end,
                    is_heading: line.is_heading,
                    runs: line.runs,
                });
                cursor_y += line.line_height_px + line.space_after;
            }
        }
    }

    if !cur_lines.is_empty() || !cur_images.is_empty() || !cur_decos.is_empty() || pages.is_empty()
    {
        flush_page(
            &mut pages,
            &mut cur_lines,
            &mut cur_images,
            &mut cur_decos,
            &mut cursor_y,
        );
    }

    pages
}

// Keep a wrapped heading with up to two following lines. Stop at an explicit
// page break and only reserve what would actually fit on a fresh page.
fn heading_following_height(heading: &crate::RawLine, following: &[FlowItem], height: f32) -> f32 {
    let mut reserved = 0.0;
    let mut gap = heading.space_after;
    let mut body_lines = 0;
    for item in following {
        let (needed, after) = match item {
            FlowItem::Line(next) if !next.page_break_before => {
                // All rows in a table share a block. Only the first row
                // (including any wrapped lines) belongs to its heading.
                if !next.is_heading || next.block_index != heading.block_index {
                    body_lines += 1;
                }
                (
                    gap + next.space_before + next.line_height_px,
                    next.space_after,
                )
            }
            FlowItem::Image {
                height,
                space_before,
                keep_with_next_h,
                page_break_before: false,
                ..
            } if body_lines == 0 => {
                body_lines = 2;
                (gap + space_before + height + keep_with_next_h, 0.0)
            }
            _ => break,
        };
        if heading.line_height_px + reserved + needed > height {
            break;
        }
        reserved += needed;
        if body_lines == 2 {
            break;
        }
        gap = after;
    }
    reserved
}
