use std::sync::atomic::AtomicU64;

use super::*;
use crate::scheduler::{Plan, Scheduler};
use sepia_core::{BlockKind, BlockStyle, ChapterDoc, InlineSpan, InlineStyle, TextBlock};

const TIMEOUT: Duration = Duration::from_secs(5);

fn scan(
    doc: &ChapterDoc,
    spine: usize,
    keyword: &str,
    remaining: usize,
    remaining_bytes: usize,
    cancelled: impl Fn() -> bool,
) -> Vec<Match> {
    Query::new(keyword, remaining, remaining_bytes)
        .scan(&Source::Parsed(Arc::new(doc.clone())), spine, cancelled)
        .matches
}

#[test]
fn expanded_lowercase_and_style_boundaries_map_back_to_source_bytes() {
    let mut block = TextBlock::plain(
        7,
        BlockKind::Paragraph,
        "İ海ABC风K后".into(),
        BlockStyle::default(),
    );
    block.spans.push(InlineSpan::Text {
        byte_range: 5..8,
        style: InlineStyle {
            bold: true,
            ..Default::default()
        },
    });
    let doc = ChapterDoc::new("a", "章", vec![block]);
    for (q, original) in [
        ("i", "İ"),
        ("\u{307}海", "İ海"),
        ("海abc风", "海ABC风"),
        ("k后", "K后"),
        ("后", "后"),
    ] {
        let hits = scan(&doc, 0, q, 5, DEFAULT_SEARCH_CACHE_BYTES, || false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].excerpt_parts().1, original);
        let range = &hits[0].selection.bytes;
        assert_eq!(
            &doc.blocks[0].text[range.start as usize..range.end as usize],
            original
        );
    }
}

#[test]
fn split_paragraphs_match_once_and_cancel_before_next_block() {
    let block = TextBlock::plain(
        1,
        BlockKind::Paragraph,
        format!("{}aBc尾", "x".repeat(4095)),
        BlockStyle::default(),
    );
    let doc = ChapterDoc::new("a", "章", vec![block]);
    assert!(doc.blocks.len() > 1);
    let hits = scan(&doc, 0, "abc", 10, DEFAULT_SEARCH_CACHE_BYTES, || false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].selection.bytes, 4095..4098);
    assert!(scan(&doc, 0, "x", 10, DEFAULT_SEARCH_CACHE_BYTES, || true).is_empty());
}

#[test]
fn split_runs_have_the_same_non_overlapping_hits_as_the_unsplit_text() {
    for (text, keyword) in [
        ("a".repeat(4095), "aa"),
        ("a".repeat(4096), "aa"),
        ("a".repeat(4097), "aa"),
        ("a".repeat(4098), "aa"),
        ("a".repeat(8193), "aa"),
        ("abc".repeat(4100), "abcabc"),
        ("今".repeat(3719), "今今"),
    ] {
        let doc = ChapterDoc::from_plain_text("a", "章", &text);
        let hits = scan(&doc, 0, keyword, LIMIT, DEFAULT_SEARCH_CACHE_BYTES, || {
            false
        });
        let expected: Vec<_> = text
            .match_indices(keyword)
            .map(|(at, m)| at as u32..(at + m.len()) as u32)
            .collect();
        assert_eq!(hits.len(), expected.len(), "input bytes {}", text.len());
        for (hit, range) in hits.iter().zip(expected) {
            assert_eq!(hit.selection.bytes, range);
        }
    }
}

#[test]
fn search_respects_byte_budget_and_reclaims_memory_on_clear() {
    let repeated = "测试关键词出现很多次。".repeat(300);
    let doc = ChapterDoc::from_plain_text("a", "章", &repeated);
    let hits = scan(&doc, 0, "关键词", 5000, 1024, || false);
    let bytes: usize = hits.iter().map(Match::approx_bytes).sum();
    assert!(!hits.is_empty());
    assert!(bytes <= 1024, "expected search scan <= 1024 B, got {bytes}");

    let mut search = Search {
        query: "关键词".into(),
        matches: hits,
        match_bytes: bytes,
        ..Default::default()
    };
    assert!(search.approx_bytes() > 0 && search.approx_bytes() <= DEFAULT_SEARCH_CACHE_BYTES);
    search.query.clear();
    let book: Arc<dyn BookSource> =
        Arc::new(sepia_core::PlainTextBook::single_chapter("书", "a", "x"));
    search.start(
        crate::scheduler::Scheduler::default().shared,
        BookId(1),
        &book,
        Waker::new(|| {}),
    );
    assert!(search.matches.is_empty());
    assert_eq!(search.matches.capacity(), 0);
}
fn fixture(missing_second: bool) -> Arc<sepia_epub::EpubBook> {
    use crate::epub;

    let opf = br#"<package xmlns="http://www.idpf.org/2007/opf">
      <manifest>
        <item id="a" href="a.xhtml" media-type="application/xhtml+xml"/>
        <item id="b" href="b.xhtml" media-type="application/xhtml+xml"/>
      </manifest>
      <spine><itemref idref="a"/><itemref idref="b"/></spine>
    </package>"#;
    let mut files = vec![
        ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
        ("OEBPS/content.opf", &opf[..]),
        ("OEBPS/a.xhtml", "<p>海K</p><p>江河</p>".as_bytes()),
    ];
    if !missing_second {
        files.push(("OEBPS/b.xhtml", "<p>İ海ABC</p>".as_bytes()));
    }
    let bytes = epub::write_archive(std::io::Cursor::new(Vec::new()), &files)
        .unwrap()
        .into_inner();
    Arc::new(sepia_epub::EpubBook::from_bytes(bytes, Default::default()).unwrap())
}

fn search_book(
    panel: &mut Search,
    scheduler: &Scheduler,
    book: &Arc<dyn BookSource>,
    query: &str,
) -> usize {
    let (send, wake) = crossbeam_channel::unbounded();
    panel.query = query.to_owned();
    panel.start(
        scheduler.shared.clone(),
        BookId(1),
        book,
        Waker::new(move || {
            let _ = send.send(());
        }),
    );
    let mut notifications = 0;
    while panel.batches.is_some() {
        wake.recv_timeout(TIMEOUT).unwrap();
        notifications += 1;
        assert!(panel.approx_bytes() <= DEFAULT_SEARCH_CACHE_BYTES);
        panel.poll();
    }
    assert!(panel.approx_bytes() <= DEFAULT_SEARCH_CACHE_BYTES);
    notifications
}

#[test]
fn search_reuses_only_this_book_and_releases_text_with_the_panel() {
    let epub = fixture(false);
    let book: Arc<dyn BookSource> = epub.clone();
    let scheduler = Scheduler::default();
    let mut panel = Search::default();
    assert_eq!(search_book(&mut panel, &scheduler, &book, "absent"), 1);
    let read = epub.total_decompressed_bytes();
    let first = Arc::downgrade(panel.text.as_ref().unwrap());
    search_book(&mut panel, &scheduler, &book, "海");
    assert_eq!(panel.matches.len(), 2);
    assert_eq!(panel.matches[0].selection.spine, 0);
    assert_eq!(panel.matches[1].selection.spine, 1);
    search_book(&mut panel, &scheduler, &book, "");
    search_book(&mut panel, &scheduler, &book, "k");
    assert_eq!(panel.matches[0].selection.bytes, 3..6);
    search_book(&mut panel, &scheduler, &book, "i海");
    assert!(panel.matches.is_empty());
    search_book(&mut panel, &scheduler, &book, "i");
    assert_eq!(panel.matches[0].selection.bytes, 0..2);
    // Compact storage must not join separate paragraphs or chapters.
    for term in ["K江", "河İ"] {
        search_book(&mut panel, &scheduler, &book, term);
        assert!(panel.matches.is_empty());
    }
    assert_eq!(epub.total_decompressed_bytes(), read);
    // A different source with the same book ID must not reuse this text.
    let other: Arc<dyn BookSource> =
        Arc::new(sepia_core::PlainTextBook::single_chapter("B", "b", "河"));
    search_book(&mut panel, &scheduler, &other, "海");
    assert!(panel.matches.is_empty());
    assert!(first.upgrade().is_none());
    let session = Arc::downgrade(panel.text.as_ref().unwrap());
    drop(panel);
    let (tx, rx) = crossbeam_channel::bounded(1);
    scheduler.interactive(move || tx.send(()).unwrap());
    rx.recv_timeout(TIMEOUT).unwrap();
    assert!(session.upgrade().is_none());
}

#[test]
fn search_and_calibration_share_text_without_another_decompression() {
    let epub = fixture(false);
    let book: Arc<dyn BookSource> = epub.clone();
    let scheduler = Scheduler::default();
    let mut panel = Search::default();
    search_book(&mut panel, &scheduler, &book, "海");
    let before = epub.total_decompressed_bytes();
    let latest = Arc::new(AtomicU64::new(1));
    scheduler.presented(Plan {
        id: BookId(1),
        book: Arc::downgrade(&book),
        request: 1,
        latest: Arc::downgrade(&latest),
        neighbor: None,
        calculate: true,
        waker: Waker::new(|| {}),
    });
    scheduler.shared.finished_prefetch(1);
    let (id, weights) = scheduler.calculated.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(id, BookId(1));
    assert_eq!(weights, [4, 5]);
    assert_eq!(epub.total_decompressed_bytes(), before);
}

#[test]
fn cancelling_before_a_blocked_lookup_has_no_side_effects() {
    let epub = fixture(false);
    let book: Arc<dyn BookSource> = epub.clone();
    let initial = epub.total_decompressed_bytes();
    let scheduler = Scheduler::default();
    let (resume, blocked) = crossbeam_channel::bounded(1);
    scheduler.interactive(move || blocked.recv_timeout(TIMEOUT).unwrap());
    let mut panel = Search::default();
    let (tx, rx) = crossbeam_channel::unbounded();
    for word in ["海", "K", "abc"] {
        panel.query = word.into();
        let tx = tx.clone();
        panel.start(
            scheduler.shared.clone(),
            BookId(1),
            &book,
            Waker::new(move || tx.send(()).unwrap()),
        );
    }
    let text = Arc::downgrade(panel.text.as_ref().unwrap());
    drop(panel);
    assert!(text.upgrade().is_none());
    let (done, flushed) = crossbeam_channel::bounded(1);
    scheduler.interactive(move || done.send(()).unwrap());
    resume.send(()).unwrap();
    flushed.recv_timeout(TIMEOUT).unwrap();
    assert!(rx.is_empty());
    assert_eq!(epub.total_decompressed_bytes(), initial);
}

#[test]
fn failure_count_survives_batching_and_a_repeat_lookup() {
    let book: Arc<dyn BookSource> = fixture(true);
    let scheduler = Scheduler::default();
    let mut panel = Search::default();
    for _ in 0..2 {
        search_book(&mut panel, &scheduler, &book, "海");
        assert_eq!(panel.matches.len(), 1);
        assert_eq!(panel.skipped, 1);
        assert_eq!(panel.status(), "1 处 · 跳过 1 章");
    }
}

#[test]
fn result_cap_and_split_offsets_hold_on_repeated_queries() {
    let book: Arc<dyn BookSource> = Arc::new(sepia_core::PlainTextBook::single_chapter(
        "书",
        "a",
        &"a".repeat(10_500),
    ));
    let scheduler = Scheduler::default();
    let mut panel = Search::default();
    for _ in 0..2 {
        search_book(&mut panel, &scheduler, &book, "aa");
        assert_eq!(panel.matches.len(), LIMIT);
        assert_eq!(panel.status(), "仅显示前 5000 处");
        for (i, hit) in panel.matches.iter().enumerate() {
            let start = (i * 2) as u32;
            assert_eq!(hit.selection.bytes, start..start + 2);
        }
    }
}

#[test]
fn folded_tail_resumes_at_the_exact_normalized_position() {
    let text = "İ".repeat(4100);
    let doc = ChapterDoc::from_plain_text("a", "章", &text);
    let hits = scan(
        &doc,
        0,
        "\u{307}i",
        LIMIT,
        DEFAULT_SEARCH_CACHE_BYTES,
        || false,
    );
    assert_eq!(hits.len(), 4099);
    for (i, m) in hits.iter().enumerate() {
        let from = (i * 2) as u32;
        assert_eq!(m.selection.bytes, from..from + 4);
    }
    let text = format!("{}Kabc海", "a".repeat(4093));
    let doc = ChapterDoc::from_plain_text("a", "章", &text);
    let hits = scan(
        &doc,
        0,
        "kabc海",
        LIMIT,
        DEFAULT_SEARCH_CACHE_BYTES,
        || false,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].selection.bytes, 4093..text.len() as u32);
}

#[test]
fn a_changing_utf8_width_in_the_tail_keeps_the_following_match_searchable() {
    // The first fragment contains K, while only the Ⱥ characters (which
    // expand by a byte when lowercased) are retained in the second fragment.
    let text = format!("K{}{}xyz", "a".repeat(4093 - 2 * 20), "Ⱥ".repeat(20));
    let doc = ChapterDoc::from_plain_text("a", "章", &text);
    assert_eq!(doc.blocks[1].base_byte_offset, 4096);
    let hits = scan(&doc, 0, "xyz", LIMIT, DEFAULT_SEARCH_CACHE_BYTES, || false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].selection.bytes, 4096..4099);
}

#[test]
fn oversized_chapters_still_scan_through_the_end_without_retaining_a_copy() {
    let mut raw = "中文".repeat(TEXT_BUDGET / 6 + 1);
    raw.push_str("终章");
    let book: Arc<dyn BookSource> =
        Arc::new(sepia_core::PlainTextBook::single_chapter("长章", "a", &raw));
    let scheduler = Scheduler::default();
    let mut panel = Search::default();
    for _ in 0..2 {
        search_book(&mut panel, &scheduler, &book, "终章");
        assert_eq!(panel.matches.len(), 1);
        assert_eq!(panel.matches[0].selection.bytes.end as usize, raw.len());
        assert!(panel.text.as_ref().unwrap().bytes() < 1024);
    }
}

#[test]
fn ascii_fast_path_covers_every_non_ascii_scalar_that_lowercases_to_ascii() {
    // Protect the negative filter and ASCII-only folding against Unicode
    // changes when the pinned Rust toolchain is upgraded.
    for c in '\u{80}'..=char::MAX {
        for folded in c.to_lowercase().filter(char::is_ascii) {
            assert!(
                matches!((c, folded), ('İ', 'i') | ('K', 'k')),
                "{c} → {folded}"
            );
        }
    }
}

#[test]
fn the_widest_valid_results_still_fit_the_full_limit_alongside_cached_text() {
    let keyword = "📚".repeat(128);
    let text = format!("{}{}{}", "🌱".repeat(12), keyword, "📖".repeat(26));
    let doc = ChapterDoc::from_plain_text("a", "🌲".repeat(96), &text);
    let source = Source::Parsed(Arc::new(doc));
    let budget = DEFAULT_SEARCH_CACHE_BYTES - TEXT_BUDGET - 2 * keyword.len();
    let mut query = Query::new(&keyword, LIMIT, budget);
    for index in 0..LIMIT {
        let batch = query.scan(&source, index, || false);
        assert_eq!(batch.matches.len(), 1, "missing result {index}");
        assert_eq!(batch.matches[0].excerpt_parts().1, keyword);
        assert_eq!(batch.capped, index == LIMIT - 1);
    }
}
