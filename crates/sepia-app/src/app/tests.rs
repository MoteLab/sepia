use super::view::{STATUSBAR_H, initial_client_size};
use crate::epub;
use cpui::{Key, Theme};
use std::time::Duration;

use super::*;

#[path = "../../../../fixtures/images.rs"]
mod images;

const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn initial_window_fits_scaled_work_area() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let work_width = 2240.0 / scale;
        let work_height = 1400.0 / scale - 48.0;
        let size = initial_client_size(work_width, work_height);
        assert!(size.0 + 32.0 <= work_width);
        assert!(size.1 + 64.0 <= work_height);
        if scale <= 1.5 {
            assert_eq!(size, DEFAULT_SIZE);
        }
    }
}

#[test]
fn space_turns_a_page_after_clicking_previous_at_start() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.session.page_count = 3;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(960.0, 740.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    ctx.input.pointer = Some((30.0, 740.0 - STATUSBAR_H / 2.0));
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.page_index, 0);
    ctx.input.keys.push(Key::Space);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.page_index, 1);
}

#[test]
fn home_returns_keyboard_focus_to_reader() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    let mut ctx = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(960.0, 740.0, 1.25).unwrap();
    ctx.frame(&mut target, &mut app);
    for key in [Key::Tab, Key::Enter, Key::Home, Key::Space] {
        ctx.input.keys.push(key);
        ctx.frame(&mut target, &mut app);
    }
    // Opening the drawer changes the viewport. Space waits for Home to land.
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    render(&mut app);
    assert_eq!(app.session.page_index, 1);
}

pub(crate) fn click_button(ctx: &mut cpui::Context, label: &str) {
    use cpui::accesskit::{Action, ActionRequest, Role, TreeId};

    let tree = ctx.accessibility();
    let (id, _) = tree
        .nodes
        .iter()
        .find(|(_, node)| node.role() == Role::Button && node.label() == Some(label))
        .unwrap();
    assert!(ctx.accessibility_action(ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node: *id,
        data: None,
    }));
}

pub(crate) fn attach_worker(app: &mut SepiaApp) -> Receiver<()> {
    let (wake_tx, wakes) = unbounded();
    app.start_worker(Waker::new(move || {
        let _ = wake_tx.send(());
    }));
    wakes
}

fn reader(size: (u32, u32)) -> (SepiaApp, Receiver<()>) {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    let wakes = attach_worker(&mut app);
    app.switch_sample(3);
    app.set_viewport(size, 1.0);
    (app, wakes)
}

pub(crate) fn request(app: &mut SepiaApp) -> RenderResult {
    assert!(app.session.dirty);
    app.dispatch_render();
    app.worker_rx
        .as_ref()
        .unwrap()
        .recv_timeout(TIMEOUT)
        .unwrap()
}

fn render(app: &mut SepiaApp) {
    let result = request(app);
    app.apply_result(result);
    assert_eq!(app.stale_drops, 0);
}

#[test]
fn worker_wakes_ui_and_reuses_layout_on_theme_change() {
    let (mut app, wakes) = reader((900, 660));
    render(&mut app);
    wakes.recv_timeout(TIMEOUT).unwrap();
    assert!(app.page_bitmap.is_some());
    assert!(!app.last_layout_reused);
    let anchor = app.session.current_anchor.clone();
    for theme in [
        ThemeKind::Day,
        ThemeKind::Sage,
        ThemeKind::Night,
        ThemeKind::Sepia,
    ] {
        let previous = app.session.gens;
        app.set_theme(theme);
        let result = request(&mut app);
        assert_eq!(result.rgba[..4], theme.palette().bg);
        app.apply_result(result);
        wakes.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(app.session.current_anchor, anchor);
        assert_eq!(app.session.gens.layout, previous.layout);
        assert_eq!(app.session.gens.paint, previous.paint + 1);
        assert!(app.last_layout_reused);
        assert_eq!(app.last_layout_us, 0);
        assert!(!app.last_from_cache);
    }
}

#[test]
fn late_results_cannot_undo_rapid_page_turns_or_resize() {
    let (mut app, _wakes) = reader((520, 346));
    render(&mut app);
    assert!(app.session.page_count > 3);
    app.turn_page(1);
    let late_page = request(&mut app);
    app.turn_page(1);
    let current = request(&mut app);
    assert_eq!(late_page.layout_generation, current.layout_generation);
    assert_eq!(late_page.paint_generation, current.paint_generation);
    app.apply_result(current);
    let anchor = app.session.current_anchor.clone();
    app.apply_result(late_page);
    assert_eq!(app.session.page_index, 2);
    assert_eq!(app.session.current_anchor, anchor);
    app.turn_page(1);
    assert_eq!(app.session.page_index, 3);

    let older = request(&mut app);
    app.turn_page(-1);
    let before_resize = request(&mut app);
    app.turn_page(1);
    let newer = request(&mut app);
    app.apply_result(newer);
    app.apply_result(older);
    assert_eq!(app.stale_drops, 2);

    let before = app.session.current_anchor.clone();
    let old_count = app.session.page_count;
    app.set_viewport((960, 666), 1.0);
    let resized = request(&mut app);
    app.apply_result(resized);
    app.apply_result(before_resize);
    assert_eq!(app.stale_drops, 3);
    assert_eq!(app.session.current_anchor, before);
    assert!(app.session.page_count < old_count);
}

#[test]
fn original_anchor_survives_repeated_reflow_and_theme_changes() {
    let (mut app, _wakes) = reader((960, 666));
    render(&mut app);
    app.turn_page(1);
    render(&mut app);
    let anchor = app.session.current_anchor.clone();
    assert!(anchor.byte_offset > 0);
    for theme in [ThemeKind::Night, ThemeKind::Day] {
        app.adjust_font_size(2.0);
        render(&mut app);
        assert_eq!(app.session.current_anchor, anchor);
        app.adjust_line_height(1.9);
        render(&mut app);
        assert_eq!(app.session.current_anchor, anchor);
        app.adjust_margin_x(96.0);
        render(&mut app);
        assert_eq!(app.session.current_anchor, anchor);
        app.adjust_font_size(-2.0);
        app.adjust_line_height(1.65);
        app.adjust_margin_x(56.0);
        render(&mut app);
        assert_eq!(app.session.page_index, 1);
        app.set_viewport((520, 346), 1.0);
        render(&mut app);
        assert!(app.session.page_index > 1);
        assert_eq!(app.session.current_anchor, anchor);
        app.set_theme(theme);
        render(&mut app);
        assert_eq!(app.session.current_anchor, anchor);
        app.set_viewport((960, 666), 1.0);
        render(&mut app);
        assert_eq!(app.session.page_index, 1);
        assert_eq!(app.session.current_anchor, anchor);
    }
    app.turn_page(-1);
    render(&mut app);
    assert_eq!(app.session.current_anchor.byte_offset, 0);
}

#[test]
fn unreadable_progress_warns_without_interrupting_reading_or_overwriting_on_drop() {
    let path = std::env::temp_dir().join(format!("sepia_store_error_{}.json", std::process::id()));
    let damaged = r#"{"schema_version":1,"books":{"other":"#;
    std::fs::write(&path, damaged).unwrap();
    let mut samples = load_samples();
    samples[0].book_key = Some("first".into());
    let mut app = SepiaApp::from_samples(samples, Some(JsonProgressStore::new(&path)));
    app.restore_saved_progress_for_active();
    assert!(app.progress_error());
    let _wakes = attach_worker(&mut app);
    app.set_viewport((620, 560), 1.0);
    render(&mut app);
    assert!(app.page_bitmap.is_some());
    assert!(app.progress_error());
    drop(app);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn worker_paginates_only_requested_chunk_and_crosses_both_edges() {
    // One semantic block across 10+ chunks. Block index alone cannot locate a page.
    let raw = "超长段落没有标点".repeat(90_000);
    assert!(raw.len() > 2 * 1024 * 1024);
    let book = Arc::new(PlainTextBook::single_chapter("Huge", "huge", &raw));
    let doc = book.load_chapter(0).unwrap();
    let count = doc.virtual_chunks.len();
    let boundary = |i: usize| doc.blocks[doc.virtual_chunks[i].block_slice.start].base_byte_offset;
    let entry = BookEntry::from_source(BookId(1), "Huge", None, book);
    let mut app = SepiaApp::from_samples(vec![entry], None);
    let _wakes = attach_worker(&mut app);
    app.set_viewport((800, 600), 1.0);
    render(&mut app);
    assert_eq!(app.session.chunk_count, count);
    assert_eq!(app.session.chunk_index, 0);
    assert!(app.session.page_count > 1);

    app.session.set_page(app.session.page_count - 1, 1);
    app.schedule(Action::Jump);
    render(&mut app);
    let first_chunk_end = app.session.current_anchor.clone();
    assert!(first_chunk_end.byte_offset < boundary(1));
    app.turn_page(1);
    render(&mut app);
    assert_eq!((app.session.chunk_index, app.session.page_index), (1, 0));
    assert_eq!(app.session.current_anchor.byte_offset, boundary(1));
    assert!(!app.last_from_cache);
    app.turn_page(-1);
    render(&mut app);
    assert_eq!(app.session.chunk_index, 0);
    assert_eq!(app.session.current_anchor, first_chunk_end);

    let anchor = doc.anchor_at(0, boundary(count - 2));
    app.jump_to_chapter(
        0,
        None,
        PageTarget::Anchor {
            anchor: anchor.clone(),
            preserve_exact: false,
        },
    );
    app.set_viewport((620, 560), 1.0);
    render(&mut app);
    assert_eq!(app.session.chunk_index, count - 2);
    assert_eq!(app.session.page_index, 0);
    assert_eq!(app.session.current_anchor, anchor);

    app.jump_to_chapter(0, None, PageTarget::LastPage);
    render(&mut app);
    assert_eq!(app.session.chunk_index, count - 1);
    assert_eq!(app.session.page_index + 1, app.session.page_count);
    assert!(app.session.current_anchor.byte_offset >= boundary(count - 1));
}

#[test]
fn toc_drawer_and_settings_panel_render_cleanly_in_cpui() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.show_toc = true;
    app.show_settings = true;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(1040.0, 760.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    // Pressing Escape closes both panels cleanly.
    ctx.input.keys.push(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(!app.show_toc);
    assert!(!app.show_settings);
}

#[test]
fn consecutive_images_restore_the_second_page_after_reflow_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("images.epub");
    let opf = br#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
        <manifest>
          <item id="c" href="chapter.xhtml" media-type="application/xhtml+xml"/>
          <item id="a" href="a.svg" media-type="image/svg+xml"/>
          <item id="b" href="b.png" media-type="image/png"/>
        </manifest>
        <spine><itemref idref="c"/></spine>
    </package>"#;
    let chapter = br#"<p><img src="a.svg"><img src="b.png"></p>"#;
    let png = images::make_png(300, 400, [10, 20, 30, 255]).unwrap();
    epub::write_archive(
        std::fs::File::create(&path).unwrap(),
        &[
            ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf),
            ("OEBPS/chapter.xhtml", chapter),
            ("OEBPS/a.svg", images::VECTOR_SVG.as_bytes()),
            ("OEBPS/b.png", &png),
        ],
    )
    .unwrap();
    let open = || {
        let store = JsonProgressStore::new(dir.path().join("progress.json"));
        let mut app = SepiaApp::from_epub_path(&path, Some(store)).unwrap();
        let wakes = attach_worker(&mut app);
        app.set_viewport((360, 360), 1.0);
        render(&mut app);
        (app, wakes)
    };
    let (mut app, _wakes) = open();
    assert_eq!(app.session.page_count, 2);
    app.turn_page(1);
    render(&mut app);
    app.set_theme(ThemeKind::Night);
    render(&mut app);
    assert_eq!(app.session.page_index, 1);
    app.set_viewport((380, 360), 1.0);
    render(&mut app);
    assert_eq!(app.session.page_index, 1);
    drop(app);

    let (reopened, _wakes) = open();
    assert_eq!(reopened.session.page_index, 1);
}

#[test]
fn e2e_epub_toc_cross_chapter_and_json_progress_reopen() {
    let tmp_dir = tempfile::tempdir().unwrap();
    let epub_path = tmp_dir.path().join("story.epub");
    let progress_path = tmp_dir.path().join("progress.json");

    let opf = r#"<?xml version="1.0"?><package version="3.0" xmlns="http://www.idpf.org/2007/opf">
      <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>端到端测试书</dc:title></metadata>
      <manifest>
        <item id="cover" href="broken.png" media-type="image/png" properties="cover-image"/>
        <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
        <item id="c1" href="Text/ch1.xhtml" media-type="application/xhtml+xml"/>
        <item id="c2" href="Text/ch2.xhtml" media-type="application/xhtml+xml"/>
        <item id="c3" href="Text/ch3.xhtml" media-type="application/xhtml+xml"/>
      </manifest>
      <spine><itemref idref="c1"/><itemref idref="c2"/><itemref idref="c3"/></spine>
    </package>"#;
    let nav = r##"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body>
      <nav epub:type="toc"><ol>
        <li><span>上篇</span><ol><li><a href="Text/ch1.xhtml">第一章</a></li></ol></li>
        <li><a href="Text/ch2.xhtml">第二章</a><ol>
          <li><a href="Text/ch2.xhtml#emoji-sec">组合字符与表情</a></li>
        </ol></li>
      </ol></nav>
    </body></html>"##;
    let ch1 = format!(
        "<html><body><h1>第一章</h1><p>{}</p></body></html>",
        "第一章的测试正文句子。".repeat(35)
    );
    // Chapter 2 includes a long paragraph that crosses chunk boundaries plus combining marks & Emoji.
    let long_tail = "长段落跨分片测试文本，包含 café\u{0301} 与 👨‍👩‍👧‍👦 家庭表情。".repeat(120);
    let ch2 = format!(
        "<html><body><h1>第二章</h1><p>{}</p><p id=\"emoji-sec\">锚点段落 café\u{0301} 👨‍👩‍👧‍👦：{long_tail}</p></body></html>",
        "前导段落。".repeat(40)
    );

    epub::write_archive(
        std::fs::File::create(&epub_path).unwrap(),
        &[
            ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/nav.xhtml", nav.as_bytes()),
            ("OEBPS/broken.png", b"invalid image"),
            ("OEBPS/Text/ch1.xhtml", ch1.as_bytes()),
            ("OEBPS/Text/ch2.xhtml", ch2.as_bytes()),
            ("OEBPS/Text/ch3.xhtml", b"<p>Third chapter</p>"),
        ],
    )
    .unwrap();

    // Session 1: open, flip across chapter boundary, jump via TOC fragment, flip into chunked paragraph, exit.
    let saved_anchor = {
        let store = JsonProgressStore::new(&progress_path);
        let mut app = SepiaApp::from_epub_path(&epub_path, Some(store)).unwrap();
        let _wakes = attach_worker(&mut app);
        app.set_viewport((760, 560), 1.0);
        render(&mut app);
        assert_eq!(app.session.spine_index, 0);
        assert!(app.page_bitmap.is_some());

        // A broken thumbnail must not prevent navigation.
        let (wake, wakes) = unbounded();
        let waker = Waker::new(move || {
            let _ = wake.send(());
        });
        assert!(
            app.cover
                .thumbnail(&app.books[0].book, &app.scheduler, waker.clone())
                .is_none()
        );
        wakes.recv_timeout(TIMEOUT).unwrap();
        assert!(
            app.cover
                .thumbnail(&app.books[0].book, &app.scheduler, waker)
                .is_none()
        );

        // Flip forward across the end of chapter 1 into chapter 2 page 0.
        let ch1_pages = app.session.page_count;
        for _ in 1..ch1_pages {
            app.turn_page(1);
            render(&mut app);
        }
        // Second key arrives while the worker is still loading the next chapter.
        app.turn_page(1);
        let landing = request(&mut app);
        app.turn_page(1);
        assert_eq!(app.session.spine_index, 1);
        app.apply_result(landing);
        render(&mut app);
        assert_eq!((app.session.spine_index, app.session.page_index), (1, 1));
        assert!(app.active_entry().flat_toc[0].is_group());
        app.navigate_toc_row(0);
        assert!(!app.session.dirty);
        assert_eq!(app.session.page_index, 1);

        // A resize before the previous chapter arrives must preserve LastPage.
        app.turn_page(-1);
        app.turn_page(-1);
        app.set_viewport((580, 480), 1.0);
        render(&mut app);
        assert_eq!(app.session.spine_index, 0);
        assert!(app.session.page_count > 1);
        assert_eq!(app.session.page_index, app.session.page_count - 1);

        // Jump via TOC `#emoji-sec` fragment in chapter 2!
        let frag_row = app
            .active_entry()
            .flat_toc
            .iter()
            .position(|r| r.fragment.as_deref() == Some("emoji-sec"))
            .expect("toc fragment entry");
        app.navigate_toc_row(frag_row);
        app.set_viewport((760, 560), 1.0);
        render(&mut app);
        assert_eq!(app.session.spine_index, 1);
        assert_eq!(
            app.session.current_anchor.element_id.as_deref(),
            Some("emoji-sec")
        );

        // Turn forward two pages deep into the split paragraph (crossing chunk boundaries).
        app.turn_page(1);
        render(&mut app);
        app.turn_page(1);
        render(&mut app);
        assert!(app.session.current_anchor.byte_offset > 0);
        assert!(app.session.current_anchor.context.is_some());
        app.session.current_anchor.clone()
    }; // Drop flushes JSON progress.

    // Session 2: reopen with a DIFFERENT window width -> must land on chapter 2 & exact anchor!
    let store2 = JsonProgressStore::new(&progress_path);
    let mut app2 = SepiaApp::from_epub_path(&epub_path, Some(store2)).unwrap();
    let _wakes2 = attach_worker(&mut app2);
    app2.set_viewport((540, 480), 1.25);
    render(&mut app2);

    assert_eq!(app2.session.spine_index, 1);
    assert_eq!(
        app2.session.current_anchor.spine_href,
        saved_anchor.spine_href
    );
    assert_eq!(
        app2.session.current_anchor.block_index,
        saved_anchor.block_index
    );
    assert_eq!(
        app2.session.current_anchor.byte_offset,
        saved_anchor.byte_offset
    );
    assert_eq!(app2.session.current_anchor.context, saved_anchor.context);
    assert!(app2.session.page_index > 0);
    app2.set_mode(ReadingMode::Scroll);
    render(&mut app2);
    assert_eq!(app2.session.current_anchor, saved_anchor);
    app2.scroll_by(100_000.0);
    render(&mut app2);
    let bottom = app2.session.scroll.unwrap();
    assert_eq!(bottom.offset, bottom.limit);
    let end = app2.session.current_anchor.clone();
    app2.scroll_by(48.0);
    render(&mut app2);
    assert_eq!(app2.session.spine_index, 2);
    app2.scroll_by(-48.0);
    render(&mut app2);
    assert_eq!(app2.session.spine_index, 1);
    assert_eq!(app2.session.current_anchor, end);
    assert_eq!(app2.session.scroll, Some(bottom));
}

#[test]
#[ignore = "requires cargo xtask samples"]
fn virtual_toc_scrolls_to_the_last_fragment_without_loading_a_cover_up_front() {
    use cpui::accesskit::Role;

    let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/samples");
    let book = Arc::new(EpubBook::open(samples.join("toc-1000.epub")).unwrap());
    let opened_bytes = book.total_decompressed_bytes();
    let entry = BookEntry::from_source(BookId(1), "toc", None, book.clone());
    assert_eq!(entry.flat_toc.len(), 1000);
    assert_eq!(entry.flat_toc[0].depth, 0);
    assert_eq!(entry.flat_toc[999].depth, 1);
    let mut app = SepiaApp::from_samples(vec![entry], None);
    let mut ctx = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(1040.0, 760.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    assert_eq!(book.total_decompressed_bytes(), opened_bytes);

    let (wake, wakes) = unbounded();
    ctx.set_waker(Waker::new(move || {
        let _ = wake.send(());
    }));
    app.show_toc = true;
    ctx.frame(&mut target, &mut app);
    wakes.recv_timeout(TIMEOUT).unwrap();
    ctx.frame(&mut target, &mut app);
    let buttons = |ctx: &cpui::Context| {
        ctx.accessibility()
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Button)
            .filter_map(|(_, n)| n.label().map(str::to_owned))
            .collect::<Vec<_>>()
    };
    let first = buttons(&ctx);
    assert!(first.len() < 60);
    assert!(first.iter().any(|s| s == "第 1 章"));
    assert!(!first.iter().any(|s| s == "第 49 节"));
    ctx.input.pointer = Some((128.0, 448.0));
    ctx.input.scroll = 40_000.0;
    ctx.input.touch_scroll = true;
    ctx.frame(&mut target, &mut app);
    let last = buttons(&ctx);
    assert!(last.len() < 60);
    assert!(!last.iter().any(|s| s == "第 1 章"));
    assert!(last.iter().any(|s| s == "第 49 节"));
    click_button(&mut ctx, "第 49 节");
    ctx.frame(&mut target, &mut app);
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    assert_eq!(app.session.spine_index, 19);
    assert_eq!(
        app.session.current_anchor.element_id.as_deref(),
        Some("s49")
    );
    assert!(app.active_entry().flat_toc[999].selected(&app.session));
    assert!(!app.active_entry().flat_toc[998].selected(&app.session));
    ctx.frame(&mut target, &mut app);
    assert!(
        app.cover
            .thumbnail(&app.books[0].book, &app.scheduler, Waker::new(|| {}))
            .is_some()
    );

    app.open_epub_file(&samples.join("mixed.epub"));
    assert!(
        app.cover
            .thumbnail(&app.books[0].book, &app.scheduler, Waker::new(|| {}))
            .is_none()
    );
    app.navigate_toc_row(2);
    render(&mut app);
    assert_eq!(app.session.spine_index, 2);
}

#[test]
fn failed_restore_does_not_replace_existing_progress_with_the_first_page() {
    let dir = tempfile::tempdir().unwrap();
    let store = JsonProgressStore::new(dir.path().join("progress.json"));
    let mut samples = load_samples();
    let mut book = samples.swap_remove(3);
    book.book_key = Some("first".to_owned());
    let mut app = SepiaApp::from_samples(vec![book], Some(store.clone()));
    let _wakes = attach_worker(&mut app);
    app.set_viewport((520, 346), 1.0);
    render(&mut app);
    app.turn_page(1);
    render(&mut app);
    let expected = app.session.current_anchor.clone();
    assert!(app.close_requested(Window::MAIN));
    let original = dir.path().join("original.json");
    std::fs::rename(store.path(), &original).unwrap();
    std::fs::write(store.path(), "damaged").unwrap();

    app.activate_book();
    app.retry_progress();
    assert!(app.progress_error());
    std::fs::rename(original, store.path()).unwrap();
    render(&mut app);
    assert_eq!(app.session.page_index, 0);
    app.retry_progress();
    render(&mut app);
    assert!(!app.progress_error());
    assert_eq!(app.session.current_anchor, expected);
    assert_eq!(store.get("first").unwrap().unwrap().anchor, expected);
}

#[test]
fn switching_books_flushes_only_adopted_anchors_and_close_offers_retry() {
    let dir = tempfile::tempdir().unwrap();
    let store = JsonProgressStore::new(dir.path().join("progress.json"));
    let mut samples = load_samples();
    samples[0].book_key = Some("a".into());
    samples[3].book_key = Some("b".into());
    let mut app = SepiaApp::from_samples(samples, Some(store.clone()));
    let _wakes = attach_worker(&mut app);
    app.set_viewport((520, 346), 1.0);
    render(&mut app);
    let first = app.session.current_anchor.clone();
    app.turn_page(1);
    let late = request(&mut app);
    app.switch_sample(3);
    app.apply_result(late);
    assert_eq!(app.stale_drops, 1);
    assert_eq!(store.get("a").unwrap().unwrap().anchor, first);
    app.stale_drops = 0;
    render(&mut app);
    for _ in 0..3 {
        app.turn_page(1);
        render(&mut app);
    }
    let second = app.session.current_anchor.clone();
    app.switch_sample(0);
    render(&mut app);
    assert_eq!(app.session.current_anchor, first);
    app.switch_sample(3);
    render(&mut app);
    assert_eq!(app.session.current_anchor, second);

    let original = dir.path().join("previous.json");
    std::fs::rename(store.path(), &original).unwrap();
    std::fs::write(store.path(), "damaged").unwrap();
    app.turn_page(-1);
    render(&mut app);
    let latest = app.session.current_anchor.clone();
    assert!(!app.close_requested(Window::MAIN));
    assert!(app.progress_error());
    assert_eq!(std::fs::read_to_string(store.path()).unwrap(), "damaged");
    std::fs::rename(original, store.path()).unwrap();
    assert!(app.close_requested(Window::MAIN));
    assert_eq!(store.get("b").unwrap().unwrap().anchor, latest);
    assert_eq!(store.get("a").unwrap().unwrap().anchor, first);
}

#[test]
fn spread_pairs_columns_at_native_scale_and_preserves_right_page_anchor() {
    let (mut app, _wakes) = reader((400, 430));
    let left = request(&mut app);
    let first = left.rgba.clone();
    let count = left.page_count;
    app.apply_result(left);
    app.turn_page(1);
    let right = request(&mut app);
    let second = right.rgba.clone();
    let anchor = right.anchor.clone();
    app.apply_result(right);

    app.set_viewport((801, 430), 1.0);
    app.set_mode(ReadingMode::Spread);
    let spread = request(&mut app);
    assert_eq!(spread.width, 801);
    assert_eq!(spread.page_count, count.div_ceil(2));
    assert_eq!(spread.page_index, 0);
    assert_eq!(spread.anchor, anchor);
    for (y, row) in spread.rgba.as_chunks::<{ 801 * 4 }>().0.iter().enumerate() {
        let range = y * 1600..(y + 1) * 1600;
        assert_eq!(&row[..1600], &first[range.clone()], "left row {y}");
        assert_eq!(&row[1604..], &second[range], "right row {y}");
    }
    app.apply_result(spread);
    app.set_mode(ReadingMode::Scroll);
    render(&mut app);
    assert_eq!(app.session.current_anchor, anchor);
    app.set_viewport((400, 430), 1.0);
    app.set_mode(ReadingMode::Single);
    let back = request(&mut app);
    assert_eq!(back.anchor, anchor);
    assert_eq!(back.page_index, 1);
    assert_eq!(back.rgba, second);
}

#[test]
fn scroll_moves_by_pixels_across_pages_and_preserves_anchor_on_mode_changes() {
    let (mut app, _wakes) = reader((820, 360));
    render(&mut app);
    app.set_mode(ReadingMode::Scroll);
    let start = request(&mut app);
    assert!(start.layout_reused);
    let pixels = start.rgba.clone();
    app.apply_result(start);
    app.scroll_by(75.0);
    let moved = request(&mut app);
    assert_eq!(moved.scroll.unwrap().offset, 75);
    assert!(moved.layout_reused);
    let stride = 820 * 4;
    // The first visible column is now 75px farther into the same text.
    assert_eq!(
        &pixels[119 * stride..274 * stride],
        &moved.rgba[44 * stride..199 * stride]
    );
    app.apply_result(moved);
    let original = app.session.current_anchor.clone();
    app.set_theme(ThemeKind::Night);
    let night = request(&mut app);
    assert_eq!(
        night.rgba[100 * stride..100 * stride + 4],
        ThemeKind::Night.palette().bg
    );
    app.apply_result(night);
    assert_eq!(app.session.scroll.unwrap().offset, 75);
    assert_eq!(app.session.current_anchor, original);

    app.scroll_by(230.0);
    let stale = request(&mut app);
    app.scroll_by(48.0);
    let latest = request(&mut app);
    assert_eq!(latest.scroll.unwrap().offset, 353);
    assert!(latest.page_index > 0);
    assert_ne!(latest.anchor, original);
    let anchor = latest.anchor.clone();
    app.apply_result(latest);
    app.apply_result(stale);
    assert_eq!(app.stale_drops, 1);
    for mode in [
        ReadingMode::Spread,
        ReadingMode::Single,
        ReadingMode::Scroll,
    ] {
        app.set_mode(mode);
        let result = request(&mut app);
        assert_eq!(result.anchor, anchor);
        app.apply_result(result);
    }
    app.scroll_by(40.0);
    app.adjust_font_size(2.0);
    let resized = request(&mut app);
    assert_eq!(resized.anchor, anchor);
    assert!(resized.scroll.is_some());
}

#[test]
fn hidpi_scroll_reuses_rows_when_only_one_page_fits_in_cache() {
    // At 2x, two 20.25 MiB pages cannot both fit in the 32 MiB page cache.
    let (mut app, _wakes) = reader((3072, 1728));
    app.set_viewport((3072, 1728), 2.0);
    app.set_mode(ReadingMode::Scroll);
    render(&mut app);
    app.scroll_by(40.0);
    let start = request(&mut app);
    assert_eq!(start.scroll.unwrap().offset, 80);
    let original = start.rgba.clone();
    let misses = start.stats.page_misses;
    app.apply_result(start);

    for offset in [82, 84] {
        app.scroll_by(1.0);
        let next = request(&mut app);
        assert_eq!(next.scroll.unwrap().offset, offset);
        assert_eq!(next.stats.page_misses, misses);
        assert!(next.from_cache);
        app.apply_result(next);
    }
    app.scroll_by(-2.0);
    let back = request(&mut app);
    assert_eq!(back.scroll.unwrap().offset, 80);
    assert!(back.rgba == original);
}

#[test]
fn mode_controls_and_wheel_are_scoped_to_the_reader() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.switch_sample(3);
    app.show_settings = true;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(1040.0, 720.0, 1.25).unwrap();
    ctx.frame(&mut target, &mut app);
    click_button(&mut ctx, "双页");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.mode, ReadingMode::Spread);
    click_button(&mut ctx, "连续滚动");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.mode, ReadingMode::Scroll);
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    ctx.input.pointer = Some((940.0, 310.0));
    ctx.input.scroll = 64.0;
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.scroll.unwrap().offset, 0);
    ctx.input.pointer = Some((300.0, 310.0));
    ctx.input.scroll = 64.0;
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.scroll.unwrap().offset, 80);
    let moved = app
        .worker_rx
        .as_ref()
        .unwrap()
        .recv_timeout(TIMEOUT)
        .unwrap();
    app.apply_result(moved);
    ctx.input.keys.push(Key::Up);
    ctx.frame(&mut target, &mut app);
    assert!(app.session.scroll.unwrap().offset < 80);
}

#[test]
#[ignore = "requires cargo xtask samples"]
fn thousand_chapters_calibrate_only_after_the_first_page_is_presented() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/samples/spine-1000.epub");
    let book = Arc::new(EpubBook::open(path).unwrap());
    let opened = book.total_decompressed_bytes();
    assert_eq!(book.spine().len(), 1000);
    let entry = BookEntry::from_source(BookId(1), "千章", None, book.clone());
    let estimated = entry.progress(500, 0.0);
    assert!(estimated > 60.);
    let mut app = SepiaApp::from_samples(vec![entry], None);
    let mut ctx = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(960., 740., 1.).unwrap();
    ctx.frame(&mut target, &mut app);
    assert_eq!(book.total_decompressed_bytes(), opened);
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    assert!(app.page_bitmap.is_some());
    assert_eq!(
        book.total_decompressed_bytes(),
        opened + book.spine()[0].uncompressed_bytes
    );
    assert_eq!(app.active_entry().accuracy, Accuracy::Estimated);
    let anchor = app.session.current_anchor.clone();
    let request = app
        .session
        .latest_request
        .load(std::sync::atomic::Ordering::Relaxed);
    let (wake, wakes) = unbounded();
    ctx.set_waker(Waker::new(move || {
        let _ = wake.send(());
    }));
    let first_frame = ctx.frame(&mut target, &mut app);
    assert!(first_frame.drawn);
    wakes.recv_timeout(TIMEOUT).unwrap();
    assert!(app.after_paint.is_some());
    assert_eq!(
        book.total_decompressed_bytes(),
        opened + book.spine()[0].uncompressed_bytes
    );
    // Offscreen frames do not invoke the native event loop's App::update.
    app.start_after_paint();
    wakes.recv_timeout(Duration::from_secs(15)).unwrap();
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.active_entry().accuracy, Accuracy::Calculated);
    assert_eq!(app.active_entry().progress(500, 0.), 50.);
    assert_eq!(app.session.current_anchor, anchor);
    assert_eq!(
        app.session
            .latest_request
            .load(std::sync::atomic::Ordering::Relaxed),
        request
    );
    assert_eq!(
        book.total_decompressed_bytes(),
        opened
            + book
                .spine()
                .iter()
                .map(|s| s.uncompressed_bytes)
                .sum::<u64>()
    );
    eprintln!(
        "first chapter {} bytes, midpoint {estimated:.2}% -> 50.00%",
        book.spine()[0].uncompressed_bytes
    );
}

#[test]
fn scroll_starts_at_the_figure_above_its_caption() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plate.epub");
    let opf = br#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
        <manifest>
          <item id="c" href="chapter.xhtml" media-type="application/xhtml+xml"/>
          <item id="b" href="b.png" media-type="image/png"/>
        </manifest>
        <spine><itemref idref="c"/></spine>
    </package>"#;
    let chapter = format!(
        r#"<html><body><figure><img src="b.png"><figcaption>Caption</figcaption></figure><p>{}</p></body></html>"#,
        "Reading is good. ".repeat(90)
    );
    let png = images::make_png(300, 400, [10, 20, 30, 255]).unwrap();
    epub::write_archive(
        std::fs::File::create(&path).unwrap(),
        &[
            ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf),
            ("OEBPS/chapter.xhtml", chapter.as_bytes()),
            ("OEBPS/b.png", &png),
        ],
    )
    .unwrap();
    let mut app = SepiaApp::from_epub_path(&path, None).unwrap();
    let _wakes = attach_worker(&mut app);
    app.set_viewport((640, 480), 1.0);
    app.set_mode(ReadingMode::Scroll);
    let first = request(&mut app);
    assert_eq!(first.scroll.unwrap().offset, 0);
    assert!(first.scroll.unwrap().limit > 0);
    assert!(first.rgba.as_chunks::<4>().0.contains(&[10, 20, 30, 255]));
    app.apply_result(first);

    app.set_mode(ReadingMode::Single);
    render(&mut app);
    app.set_mode(ReadingMode::Scroll);
    render(&mut app);
    assert_eq!(app.session.scroll.unwrap().offset, 0);
}
