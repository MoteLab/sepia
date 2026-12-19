//! A TOC may contain several sections in one spine item. Resolve their source
//! positions once, on the worker that already has the chapter for rendering.
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use sepia_core::{ChapterDoc, ReadingAnchor};

use super::{FlatTocRow, PageTarget, SepiaApp};

#[derive(Default)]
pub(crate) struct ChapterToc {
    start: Option<usize>,
    fragments: HashMap<String, usize>,
    sections: OnceLock<Vec<((u32, u32), usize)>>,
}

pub(super) fn index(rows: &[FlatTocRow], spine_len: usize) -> Arc<[ChapterToc]> {
    let mut chapters = Vec::with_capacity(spine_len);
    chapters.resize_with(spine_len, ChapterToc::default);
    for (index, row) in rows.iter().enumerate() {
        let Some(chapter) = row.spine_index.and_then(|i| chapters.get_mut(i)) else {
            continue;
        };
        // A single row, even one with a fragment, covers the whole file.
        // Only index the ids when there is a second destination to distinguish.
        let Some(first) = chapter.start else {
            chapter.start = Some(index);
            continue;
        };
        if chapter.fragments.is_empty()
            && let Some(id) = &rows[first].fragment
        {
            chapter.fragments.insert(id.clone(), first);
        }
        if let Some(id) = &row.fragment {
            chapter.fragments.entry(id.clone()).or_insert(index);
        } else if rows[first].fragment.is_some() {
            chapter.start = Some(index);
        }
    }
    // A chapter may continue into spine files with no navigation entry.
    // Keep the last chapter until another one starts, skipping front matter
    // before the book's first link.
    let mut preceding = None;
    for chapter in &mut chapters {
        chapter.start = chapter.start.or(preceding);
        preceding = chapter.start;
    }
    chapters.into()
}

impl ChapterToc {
    pub(crate) fn resolve_sections(&self, doc: &ChapterDoc) {
        if self.fragments.is_empty() {
            return;
        }
        self.sections.get_or_init(|| {
            let mut sections = Vec::new();
            for block in &doc.blocks {
                let mut add = |id: &str, local: u32| {
                    if let Some(&row) = self.fragments.get(id) {
                        let position = (block.block_index, block.base_byte_offset + local);
                        sections.push((position, row));
                    }
                };
                if let Some(id) = &block.element_id {
                    add(id, 0);
                }
                for (id, local) in &block.anchor_ids {
                    add(id, *local);
                }
            }
            sections.sort_unstable();
            sections
        });
    }

    fn row_at(&self, anchor: &ReadingAnchor) -> Option<usize> {
        if let Some(sections) = self.sections.get() {
            let position = (anchor.block_index, anchor.byte_offset);
            let end = sections.partition_point(|&(start, _)| start <= position);
            if let Some(&(_, row)) = sections[..end].last() {
                return Some(row);
            }
        }
        self.start
    }
}

impl SepiaApp {
    pub(super) fn current_toc_row(&self) -> Option<usize> {
        let entry = self.active_entry();
        let spine = self.session.spine_index;
        let chapter = entry.toc_by_spine.get(spine)?;
        // A fragment jump has a destination id before the worker resolves it
        // to source coordinates. The previous anchor may be in another file.
        if let PageTarget::Anchor {
            anchor,
            preserve_exact: false,
        } = &self.session.pending_target
            && let Some(id) = &anchor.element_id
            && let Some(&row) = chapter.fragments.get(id)
        {
            return Some(row);
        }
        let anchor = &self.session.current_anchor;
        if anchor.spine_href != entry.book.spine()[spine].href {
            return chapter.start;
        }
        chapter.row_at(anchor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sepia_core::{BlockKind, BlockStyle, MAX_PARAGRAPH_CHUNK_BYTES, TextBlock};

    #[test]
    fn unlisted_continuations_keep_their_chapter_but_front_matter_does_not() {
        let rows = [1, 3].map(|spine| FlatTocRow {
            depth: 0,
            title: String::new(),
            href: format!("{spine}.xhtml"),
            fragment: None,
            spine_index: Some(spine),
        });
        let chapters = index(&rows, 4);
        assert_eq!(chapters[0].start, None);
        assert_eq!(chapters[2].start, Some(0));
        assert_eq!(chapters[3].start, Some(1));
    }

    #[test]
    fn toc_tracks_the_last_section_across_paragraphs_and_split_inline_anchors() {
        let row = |fragment: Option<&str>| FlatTocRow {
            depth: 0,
            title: String::new(),
            href: "chapter".into(),
            fragment: fragment.map(str::to_owned),
            spine_index: Some(0),
        };
        // Navigation order is not guaranteed to match source order.
        let chapters = index(&[row(Some("inline")), row(None), row(Some("heading"))], 1);
        let toc = &chapters[0];
        let mut blocks = ChapterDoc::from_plain_text("chapter", "", "Intro\n\nTitle").blocks;
        blocks[1].element_id = Some("heading".into());
        let offset = MAX_PARAGRAPH_CHUNK_BYTES as u32 + 10;
        let mut body = TextBlock::plain(
            2,
            BlockKind::Paragraph,
            "a".repeat(offset as usize + 30),
            BlockStyle::default(),
        );
        body.anchor_ids.push(("inline".into(), offset));
        blocks.push(body);
        let doc = ChapterDoc::new("chapter", "", blocks);
        toc.resolve_sections(&doc);

        assert_eq!(toc.row_at(&ReadingAnchor::start_of("chapter")), Some(1));
        assert_eq!(toc.row_at(&doc.anchor_at(1, 0)), Some(2));
        assert_eq!(toc.row_at(&doc.anchor_at(2, offset - 1)), Some(2));
        assert_eq!(toc.row_at(&doc.anchor_at(2, offset)), Some(0));
        assert_eq!(toc.row_at(&doc.anchor_at(2, offset + 1)), Some(0));
    }
}
