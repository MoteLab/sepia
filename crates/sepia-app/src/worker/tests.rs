use std::cell::Cell;

use crossbeam_channel::unbounded;
use sepia_core::{PlainTextBook, ThemeKind};

use super::*;
use crate::scheduler::Scheduler;
use crate::search::Selection;

pub(super) fn fixture() -> (RenderWorker, RenderRequest) {
    let book = PlainTextBook::single_chapter(
        "Worker",
        "chapter.txt",
        &"Inside a quiet room, one reader turns the page. ".repeat(64),
    );
    let request = RenderRequest {
        request_id: 1,
        trace: None,
        book_id: BookId(1),
        book: Arc::new(book),
        toc_by_spine: Arc::new([]),
        spine_index: 0,
        layout_generation: 1,
        paint_generation: 1,
        params: LayoutParams {
            viewport_width_px: 380,
            viewport_height_px: 300,
            scale_factor: 1.0,
            typography: TypographyConfig::system(),
        },
        palette: ThemeKind::Day.palette(),
        subpixel_mode: SubpixelMode::Grayscale,
        mode: ReadingMode::Single,
        scroll: None,
        scroll_anchor_delta: 0,
        spread_left_odd: false,
        target: PageTarget::START,
        selection: None,
        prefetch_dir: 0,
    };
    (
        RenderWorker::new(Scheduler::default().shared, false),
        request,
    )
}

fn selection(spine: usize) -> Selection {
    Selection {
        spine,
        block: 0,
        bytes: 0..6,
    }
}

#[test]
fn scroll_and_selection_charge_only_their_retained_bytes() {
    let (mut worker, mut request) = fixture();
    let (single, _) = worker.render(&mut request, &|| false).unwrap();
    let initial = worker.layouts.entries[0].layout.approx_bytes();
    assert!(single.page_count > 2);

    request.mode = ReadingMode::Scroll;
    request.selection = Some(selection(1));
    let (scroll, _) = worker.render(&mut request, &|| false).unwrap();
    let map_bytes = worker.layouts.entries[0]
        .scroll_map
        .as_ref()
        .unwrap()
        .approx_bytes();
    assert!(scroll.layout_reused);
    assert!(scroll.regions.highlights.is_empty());
    assert_eq!(
        scroll.layout_cache_bytes,
        single.layout_cache_bytes + map_bytes
    );

    request.selection = Some(selection(0));
    let (selected, _) = worker.render(&mut request, &|| false).unwrap();
    assert_eq!(selected.regions.highlights.len(), 1);
    let clusters = worker.layouts.entries[0].layout.approx_bytes() - initial;
    assert!(clusters > 0);
    assert_eq!(
        selected.layout_cache_bytes,
        scroll.layout_cache_bytes + clusters
    );
    // Selection is drawn by the UI. The underlying raster should still be shared.
    assert!(selected.from_cache);
    assert_eq!(selected.stats.page_misses, scroll.stats.page_misses);
    for mode in [
        ReadingMode::Scroll,
        ReadingMode::Single,
        ReadingMode::Scroll,
        ReadingMode::Single,
    ] {
        request.mode = mode;
        let (result, _) = worker.render(&mut request, &|| false).unwrap();
        assert_eq!(worker.layouts.entries.len(), 1);
        assert_eq!(result.regions.highlights.len(), 1);
        let extra = if mode == ReadingMode::Scroll {
            map_bytes
        } else {
            0
        };
        assert_eq!(
            result.layout_cache_bytes,
            single.layout_cache_bytes + clusters + extra
        );
    }
}

#[test]
fn interrupted_selection_publishes_no_partial_clusters_or_byte_charges() {
    let (mut worker, mut request) = fixture();
    let (original, _) = worker.render(&mut request, &|| false).unwrap();
    let column = Column {
        slot: PageSlot {
            spine_index: 0,
            chunk_index: 0,
            page_index: 0,
        },
        doc: worker
            .shared
            .load(request.book_id, request.book.as_ref(), 0)
            .unwrap(),
        layout_index: 0,
    };
    request.selection = Some(selection(0));
    let started = Cell::new(false);
    let frame = Frame {
        request: &request,
        params: request.params.clone(),
        decoder: ImageDecoder::for_book(request.book.as_ref()),
        first_image: Default::default(),
        cancelled: &|| started.replace(true),
        layout_elapsed_us: 0,
        layout_reused: true,
    };
    assert!(worker.layouts.prepare_selection(&frame, &column).is_none());
    assert!(
        worker.layouts.entries[0]
            .layout
            .pages
            .iter()
            .flat_map(|p| &p.lines)
            .all(|line| line.clusters.is_empty())
    );
    assert_eq!(
        worker.layouts.total_bytes(&worker.shared),
        original.layout_cache_bytes
    );

    let (retried, _) = worker.render(&mut request, &|| false).unwrap();
    assert!(retried.layout_reused && retried.from_cache);
    assert_eq!(retried.regions.highlights.len(), 1);
    assert!(retried.layout_cache_bytes > original.layout_cache_bytes);
}

#[test]
fn superseded_requests_and_prefetch_do_no_work_and_shelf_releases_the_book() {
    let (mut worker, mut request) = fixture();
    request.prefetch_dir = 1;
    request.mode = ReadingMode::Spread;
    request.params.viewport_width_px *= 2;
    assert!(worker.render(&mut request, &|| true).is_none());
    assert_eq!(worker.shared.doc_cache_bytes(), 0);
    let (current, prefetch) = worker.render(&mut request, &|| false).unwrap();
    let page = current.page.unwrap();
    assert_eq!(current.stats.page_entries, 2);
    assert_eq!(current.stats.page_bytes, 760 * 300 * 4);
    worker.prefetch(&request, prefetch.unwrap(), &|| true);
    assert_eq!(
        worker.renderer.stats().page_misses,
        current.stats.page_misses
    );
    let (_, prefetch) = worker.render(&mut request, &|| false).unwrap();
    worker.prefetch(&request, prefetch.unwrap(), &|| false);
    assert_eq!(worker.renderer.stats().page_prefetch_entries, 2);

    let doc = worker
        .shared
        .load(request.book_id, request.book.as_ref(), 0)
        .unwrap();
    let weak = Arc::downgrade(&doc);
    drop(doc);
    let (commands, rx) = unbounded();
    let (results, received) = unbounded();
    commands
        .send(WorkerCommand::Render(Box::new(request)))
        .unwrap();
    commands.send(WorkerCommand::ReleaseForShelf).unwrap();
    drop(commands);
    worker.run(
        rx,
        results,
        &AtomicU64::new(1),
        Waker::new(|| panic!("stale frame")),
    );
    assert!(received.try_recv().is_err());
    assert!(weak.upgrade().is_none());
    assert!(worker.layouts.entries.is_empty());
    assert_eq!(worker.renderer.stats().page_bytes, 0);
    assert_eq!(worker.renderer.stats().glyph_bytes, 0);
    // An already displayed view remains valid until the UI releases it.
    assert_eq!(page.rgba().len(), 760 * 300 * 4);
}

#[test]
fn a_visible_image_is_inflated_once_for_dimensions_and_drawing() {
    let (mut worker, mut request) = fixture();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("art.epub");
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, 24, 32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&[11, 23, 57, 255].repeat(24 * 32))
            .unwrap();
    }
    let body = br#"<html><body><img src="art.png" alt="ink"/></body></html>"#;
    let opf = br#"<package version="3.0"><metadata/><manifest>
        <item id="page" href="p.xhtml" media-type="application/xhtml+xml"/>
        <item id="art" href="art.png" media-type="image/png"/>
        </manifest><spine><itemref idref="page"/></spine></package>"#;
    crate::epub::write_archive(
        std::fs::File::create(&path).unwrap(),
        &[
            ("META-INF/container.xml", crate::epub::CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf),
            ("OEBPS/p.xhtml", body),
            ("OEBPS/art.png", &png),
        ],
    )
    .unwrap();
    let book = Arc::new(sepia_epub::EpubBook::open(&path).unwrap());
    request.book = book.clone();
    let before = book.total_decompressed_bytes();
    let (page, _) = worker.render(&mut request, &|| false).unwrap();
    assert!(
        page.page
            .unwrap()
            .rgba()
            .as_chunks::<4>()
            .0
            .contains(&[11, 23, 57, 255])
    );
    assert_eq!(
        book.total_decompressed_bytes() - before,
        (body.len() + png.len()) as u64
    );
}
