use std::collections::VecDeque;

use crate::{
    FillKind, FlowItem, LayoutParams, PageDecoration, PageLayout, PositionedImage, PositionedLine,
    RawLine,
};

/// Commit each line as soon as its page is known. Only a heading can need
/// future lines: keep its wrapped tail and up to two following lines.
pub(super) struct Paginator {
    margin_x: f32,
    margin_y: f32,
    content_w: f32,
    content_h: f32,
    scale: f32,
    cursor_y: f32,
    pending: VecDeque<FlowItem>,
    page: PageLayout,
    pages: Vec<PageLayout>,
}

impl Paginator {
    pub fn new(params: &LayoutParams) -> Self {
        Self {
            margin_x: params.margin_x_px(),
            margin_y: params.margin_y_px(),
            content_w: params.content_width_px(),
            content_h: params.content_height_px(),
            scale: params.scale_factor.max(0.5),
            cursor_y: params.margin_y_px(),
            pending: VecDeque::new(),
            page: empty_page(0),
            pages: Vec::new(),
        }
    }

    pub fn push(&mut self, item: FlowItem) {
        if self.pending.is_empty() && !matches!(&item, FlowItem::Line(line) if line.is_heading) {
            self.place(item, 0.0);
        } else {
            self.pending.push_back(item);
            self.flush_ready(false);
        }
    }

    pub fn finish(mut self) -> Vec<PageLayout> {
        self.flush_ready(true);
        self.pages.push(self.page);
        self.pages
    }

    fn flush_ready(&mut self, end_of_chunk: bool) {
        while let Some(item) = self.pending.front() {
            let mut reserve = 0.0;
            if let FlowItem::Line(line) = item
                && line.is_heading
            {
                let Some(height) = heading_following_height(
                    line,
                    self.pending.iter().skip(1),
                    self.content_h,
                    end_of_chunk,
                ) else {
                    break;
                };
                reserve = height;
            }
            let item = self.pending.pop_front().expect("examined pending item");
            self.place(item, reserve);
        }
    }

    fn make_room(&mut self, before: f32, height: f32, after: f32, forced: bool) {
        if self.page.lines.is_empty()
            && self.page.images.is_empty()
            && self.page.decorations.is_empty()
        {
            return;
        }
        if forced || self.cursor_y + before + height + after > self.margin_y + self.content_h {
            let next = empty_page(self.pages.len() + 1);
            self.pages.push(std::mem::replace(&mut self.page, next));
            self.cursor_y = self.margin_y;
        } else {
            self.cursor_y += before;
        }
    }

    fn place(&mut self, item: FlowItem, reserve: f32) {
        match item {
            FlowItem::Rule {
                height_px,
                thickness_px,
                width_px,
                space_before,
                space_after,
                page_break_before,
            } => {
                self.make_room(space_before, height_px, 0.0, page_break_before);
                self.page.decorations.push(PageDecoration {
                    x: self.margin_x + (self.content_w - width_px) * 0.5,
                    y: self.cursor_y + (height_px - thickness_px) * 0.5,
                    width: width_px,
                    height: thickness_px,
                    kind: FillKind::Rule,
                });
                self.cursor_y += height_px + space_after;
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
                self.make_room(space_before, height, keep_with_next_h, page_break_before);
                self.page.images.push(PositionedImage {
                    block_index,
                    byte_offset: 0,
                    x,
                    y: self.cursor_y,
                    width,
                    height,
                    resource_key: data.resource_key,
                    alt: data.alt,
                    alt_runs: Vec::new(),
                    is_svg: data.is_svg,
                    inline_svg: data.inline_svg,
                });
                self.cursor_y += height + space_after;
            }
            FlowItem::Line(line) => self.place_line(line, reserve),
        }
    }

    fn place_line(&mut self, line: RawLine, reserve: f32) {
        self.make_room(
            line.space_before,
            line.line_height_px,
            reserve,
            line.page_break_before,
        );
        let top_px = self.cursor_y;
        let baseline_px = top_px + line.baseline_in_line;
        for mut image in line.images {
            image.y += top_px;
            self.page.images.push(image);
        }

        if line.is_code {
            self.page.decorations.push(PageDecoration {
                x: self.margin_x,
                y: top_px,
                width: self.content_w,
                height: line.line_height_px + 1.0,
                kind: FillKind::CodeBg,
            });
        }
        if line.is_blockquote {
            self.page.decorations.push(PageDecoration {
                x: self.margin_x + (6.0 * self.scale).round(),
                y: top_px,
                width: (3.0 * self.scale).max(2.0),
                height: line.line_height_px + 1.0,
                kind: FillKind::QuoteBar,
            });
        }
        for deco in line.decorations {
            self.page.decorations.push(PageDecoration {
                x: self.margin_x + line.x_offset_px + deco.x,
                y: baseline_px + deco.y_from_baseline,
                width: deco.width,
                height: deco.height,
                kind: deco.kind,
            });
        }
        if line.table_divider_after {
            self.page.decorations.push(PageDecoration {
                x: self.margin_x,
                y: top_px + line.line_height_px + (line.space_after * 0.5),
                width: self.content_w,
                height: (1.0 * self.scale).max(1.0),
                kind: FillKind::Rule,
            });
        }
        self.page.lines.push(PositionedLine {
            clusters: line.clusters,
            top_px,
            baseline_px,
            line_height_px: line.line_height_px,
            x_offset_px: line.x_offset_px,
            block_index: line.block_index,
            byte_start: line.byte_start,
            byte_end: line.byte_end,
            inline_offset: line.inline_offset,
            is_heading: line.is_heading,
            glyphs: line.glyphs,
        });
        self.cursor_y += line.line_height_px + line.space_after;
    }
}

fn empty_page(page_index: usize) -> PageLayout {
    PageLayout {
        page_index,
        lines: Vec::new(),
        images: Vec::new(),
        decorations: Vec::new(),
    }
}

// None means we need another item before deciding the page. Stop at an
// explicit break and never reserve more than can fit on a fresh page.
fn heading_following_height<'a>(
    heading: &RawLine,
    following: impl Iterator<Item = &'a FlowItem>,
    height: f32,
    end_of_chunk: bool,
) -> Option<f32> {
    let mut reserved = 0.0;
    let mut gap = heading.space_after;
    let mut body_lines = 0;
    for item in following {
        let (needed, after) = match item {
            FlowItem::Line(next) if !next.page_break_before => {
                // Table rows share a block, only its first row is a heading.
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
            _ => return Some(reserved),
        };
        if heading.line_height_px + reserved + needed > height {
            return Some(reserved);
        }
        reserved += needed;
        if body_lines == 2 {
            return Some(reserved);
        }
        gap = after;
    }
    end_of_chunk.then_some(reserved)
}
