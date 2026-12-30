use super::settings::TocLayout;
use super::view::{STATUSBAR_H, initial_client_size};
use crate::epub;
use cpui::{Key, Theme};
use std::time::Duration;

use super::*;
use sepia_core::book_key_for_path;
use sepia_epub::EpubBook;

#[path = "../../tests/support/images.rs"]
mod images;

const TIMEOUT: Duration = Duration::from_secs(5);

impl RenderResult {
    fn rgba(&self) -> Arc<[u8]> {
        self.page.as_ref().expect("rendered page").rgba()
    }
}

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
    // No worker has rendered the chapter yet, so Space waits for Home to land.
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    render(&mut app);
    assert_eq!(app.session.page_index, 1);
}

pub(crate) fn click_control(ctx: &mut cpui::Context, label: &str) {
    use cpui::accesskit::{Action, ActionRequest, TreeId};

    let tree = ctx.accessibility();
    let (id, _) = tree
        .nodes
        .iter()
        .find(|(_, node)| node.supports_action(Action::Click) && node.label() == Some(label))
        .unwrap_or_else(|| panic!("missing control {label}"));
    assert!(ctx.accessibility_action(ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node: *id,
        data: None,
    }));
}

fn bounds(ctx: &cpui::Context, label: &str) -> Option<cpui::accesskit::Rect> {
    ctx.accessibility()
        .nodes
        .iter()
        .find(|(_, node)| node.label() == Some(label))
        .and_then(|(_, node)| node.bounds())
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
    receive_page(app)
}

fn receive_page(app: &SepiaApp) -> RenderResult {
    app.worker_rx
        .as_ref()
        .unwrap()
        .recv_timeout(TIMEOUT)
        .unwrap()
}

fn finish_close(app: &mut SepiaApp) -> bool {
    assert!(!app.close_requested(Window::MAIN));
    let deadline = Instant::now() + TIMEOUT;
    while app.closing.is_some() {
        if app.poll_close() {
            return true;
        }
        assert!(Instant::now() < deadline, "close barrier timed out");
        std::thread::yield_now();
    }
    false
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
        assert_eq!(result.rgba()[..4], theme.palette().bg);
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
fn resize_presents_a_ready_page_even_if_the_worker_wake_is_still_queued() {
    let (mut app, wakes) = reader((900, 600));
    render(&mut app);
    wakes.recv_timeout(TIMEOUT).unwrap();
    let anchor = app.session.current_anchor.clone();
    app.set_viewport((720, 540), 1.0);
    app.dispatch_render();
    wakes.recv_timeout(TIMEOUT).unwrap();

    // Windows delivers the next resize before processing the wake.
    app.set_viewport((630, 500), 1.0);
    assert_eq!(app.page_bitmap.as_ref().unwrap().size(), (720, 540));
    let displayed = app.session.displayed_pagination(ReadingMode::Single);
    assert!(displayed.page_count > 0);
    assert_eq!(app.session.page_count, 0);
    render(&mut app);
    assert_eq!(app.page_bitmap.as_ref().unwrap().size(), (630, 500));
    assert_eq!(app.session.current_anchor, anchor);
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
fn opening_and_closing_the_drawer_keeps_the_rendered_page_in_all_modes() {
    use std::sync::atomic::Ordering;

    for (mode, _) in ReadingMode::CHOICES {
        let mut app = SepiaApp::from_samples(load_samples(), None);
        app.switch_sample(3);
        app.set_mode(mode);
        // Subtracting a drawer from this width would force a spread to single.
        let mut ctx = cpui::Context::new(Theme::light());
        let mut target = cpui::Offscreen::new(760.0, 540.0, 1.25).unwrap();
        let mut now = Instant::now();
        ctx.input.time = Some(now);
        ctx.frame(&mut target, &mut app);
        let _wakes = attach_worker(&mut app);
        render(&mut app);
        app.turn_page(1);
        render(&mut app);
        ctx.frame(&mut target, &mut app);
        let size = app.viewport_phys;
        let generations = app.session.gens;
        let anchor = app.session.current_anchor.clone();
        let page = (
            app.session.page_index,
            app.session.page_count,
            app.session.scroll,
        );
        let request = app.session.latest_request.load(Ordering::Relaxed);
        let bitmap = app.page_bitmap.clone().unwrap();
        let original = bounds(&ctx, "Sepia reading page").unwrap();
        let stride = target.snapshot().width as usize;
        let top = (original.y0 * f64::from(app.scale_factor)).round() as usize;
        let rows = top * stride..(top + size.1 as usize) * stride;
        let pixels = target.snapshot().pixels[rows.clone()].to_vec();

        for open in [true, false] {
            click_control(&mut ctx, "目录");
            let mut positions = Vec::new();
            for frame in 0..14 {
                now += Duration::from_millis(16);
                ctx.input.time = Some(now);
                let output = ctx.frame(&mut target, &mut app);
                if frame == 0 {
                    assert!(
                        output.repaint,
                        "drawer should transition in both directions"
                    );
                }
                if let Some(locate) = bounds(&ctx, "定位到当前章节") {
                    positions.push(locate.x0);
                }
                assert_eq!(app.show_toc, open);
                assert_eq!(bounds(&ctx, "Sepia reading page"), Some(original));
                assert_eq!(app.viewport_phys, size);
                assert_eq!(app.session.gens, generations);
                assert_eq!(app.session.current_anchor, anchor);
                assert_eq!(
                    (
                        app.session.page_index,
                        app.session.page_count,
                        app.session.scroll
                    ),
                    page
                );
            }
            assert!(positions.len() > 1);
            let distance = positions.last().unwrap() - positions[0];
            assert!(if open { distance > 0.0 } else { distance < 0.0 });
        }
        // The strip previously covered by the drawer must also be restored.
        assert!(target.snapshot().pixels[rows] == pixels);
        assert_eq!(app.session.latest_request.load(Ordering::Relaxed), request);
        assert!(Arc::ptr_eq(app.page_bitmap.as_ref().unwrap(), &bitmap));
    }
}

#[test]
fn opening_a_file_is_available_only_in_the_drawer_and_keeps_it_open() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.motion = false;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(920.0, 650.0, 1.25).unwrap();
    let has_open = |ctx: &cpui::Context| {
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some("打开"))
    };
    ctx.frame(&mut surface, &mut app);
    assert!(!has_open(&ctx));
    click_control(&mut ctx, "目录");
    ctx.frame(&mut surface, &mut app);
    assert!(has_open(&ctx));
    click_control(&mut ctx, "打开");
    let (id, _) = ctx.frame(&mut surface, &mut app).file_dialog.unwrap();
    assert!(app.show_toc);
    ctx.input.file_dialog = Some((id, Vec::new()));
    ctx.frame(&mut surface, &mut app);
    assert!(app.show_toc && has_open(&ctx));
    ctx.input.keys.push(Key::Escape);
    ctx.frame(&mut surface, &mut app);
    assert!(!has_open(&ctx));
}

#[test]
fn tab_from_the_contents_toggle_reaches_open_before_the_window_controls() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.motion = false;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(1040.0, 760.0, 1.25).unwrap();
    ctx.frame(&mut target, &mut app);
    for key in [Key::Tab, Key::Enter, Key::Tab] {
        ctx.input.keys.push(key);
        ctx.frame(&mut target, &mut app);
    }
    assert!(app.show_toc);
    ctx.input.keys.push(Key::Enter);
    let output = ctx.frame(&mut target, &mut app);
    assert!(output.file_dialog.is_some());
}

#[test]
fn reader_shortcuts_match_the_hints_and_escape_works_over_the_drawer_button() {
    use cpui::Shortcut;

    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.motion = false;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(900.0, 600.0, 1.25).unwrap();
    let now = Instant::now();
    ctx.input.time = Some(now);
    ctx.frame(&mut surface, &mut app);
    let hint = |ctx: &cpui::Context, label| {
        let tree = ctx.accessibility();
        tree.nodes
            .iter()
            .find(|(_, n)| n.label() == Some(label))
            .and_then(|(_, n)| n.description())
            .unwrap()
            .to_owned()
    };
    let toggle = Shortcut::command('b');
    let settings = Shortcut::command(',');
    assert!(hint(&ctx, "目录").contains(&toggle.to_string()));
    assert!(hint(&ctx, "设置").contains(&settings.to_string()));
    ctx.input.shortcuts.push(toggle);
    ctx.input.pointer = Some((24.0, 22.0));
    ctx.frame(&mut surface, &mut app);
    ctx.input.time = Some(now + Duration::from_secs(1));
    ctx.frame(&mut surface, &mut app);
    assert!(app.show_toc);
    assert!(hint(&ctx, "目录").contains(&Shortcut::new(Key::Escape).to_string()));
    ctx.input.keys.push(Key::Escape);
    ctx.frame(&mut surface, &mut app);
    assert!(!app.show_toc);
    ctx.input.shortcuts.push(settings);
    let output = ctx.frame(&mut surface, &mut app);
    assert!(output.open_windows.is_empty());
    assert!(bounds(&ctx, "关闭设置").is_some());
}

#[test]
fn side_by_side_contents_reflow_once_and_keep_page_numbers_until_the_new_page_arrives() {
    use std::sync::atomic::Ordering;

    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.switch_sample(3);
    app.set_mode(ReadingMode::Spread);
    app.settings.toc_layout = TocLayout::Reflow;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(760.0, 540.0, 1.25).unwrap();
    let mut now = Instant::now();
    ctx.input.time = Some(now);
    ctx.frame(&mut surface, &mut app);
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    app.turn_page(1);
    render(&mut app);
    ctx.frame(&mut surface, &mut app);
    let full = app.viewport_phys;
    let anchor = app.session.current_anchor.clone();
    let has_text = |ctx: &cpui::Context, prefix: &str| {
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.value().is_some_and(|s| s.starts_with(prefix)))
    };

    for (open, previous, next) in [(true, "双页 ", "第 "), (false, "第 ", "双页 ")] {
        let request = app.session.latest_request.load(Ordering::Relaxed);
        let generation = app.session.gens.layout;
        let old_page = bounds(&ctx, "Sepia reading page").unwrap();
        click_control(&mut ctx, "目录");
        // A slow worker must not leave the old page hidden behind the drawer.
        let old_revision = app.page_revision;
        for _ in 0..16 {
            now += Duration::from_millis(16);
            ctx.input.time = Some(now);
            ctx.frame(&mut surface, &mut app);
            assert_eq!(app.viewport_phys.0 < full.0, open);
            assert_eq!(app.viewport_phys.1, full.1);
            let page = bounds(&ctx, "Sepia reading page").unwrap();
            assert!((page.x0 as f32 - app.page_clip_left).abs() < 1.0);
            assert_eq!(page.y0, old_page.y0);
            assert_eq!(app.page_revision, old_revision);
            assert_eq!(app.session.gens.layout, generation + 1);
            assert_eq!(
                app.session.latest_request.load(Ordering::Relaxed),
                request + 1
            );
            assert!(has_text(&ctx, previous));
            assert!(!has_text(&ctx, "排版中"));
        }
        let result = receive_page(&app);
        app.apply_result(result);
        ctx.frame(&mut surface, &mut app);
        assert_eq!(app.session.current_anchor, anchor);
        assert_eq!(app.page_bitmap.as_ref().unwrap().size(), app.viewport_phys);
        assert_eq!(
            bounds(&ctx, "Sepia reading page").unwrap().x0 > old_page.x0,
            open
        );
        assert!(has_text(&ctx, next));
    }
    assert_eq!(app.viewport_phys, full);
}

#[test]
fn reversing_the_drawer_keeps_the_title_and_lines_attached_to_its_edge() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.toc_layout = TocLayout::Reflow;
    app.show_toc = true;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(920.0, 600.0, 1.25).unwrap();
    let mut now = Instant::now();
    ctx.input.time = Some(now);
    ctx.frame(&mut surface, &mut app);
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    ctx.frame(&mut surface, &mut app);
    let original = surface.snapshot().pixels.to_vec();
    let start = (app.page_clip_left * app.scale_factor).round() as usize;
    let anchor = app.session.current_anchor.clone();
    let revision = app.page_revision;
    let mut previous = start;
    let mut late = None;

    // Four clicks 50 ms apart, with both early and late responses.
    for frame in 0..26 {
        let toggle = matches!(frame, 0 | 3 | 6 | 9);
        if toggle {
            click_control(&mut ctx, "目录");
        }
        now += Duration::from_nanos(16_666_667);
        ctx.input.time = Some(now);
        ctx.frame(&mut surface, &mut app);
        if toggle {
            let page = receive_page(&app);
            if frame == 6 {
                late = Some(page);
            } else {
                app.apply_result(page);
            }
        }
        if frame == 10 {
            app.apply_result(late.take().unwrap());
        }
        let edge = (app.page_clip_left * app.scale_factor).round() as usize;
        assert!(edge.abs_diff(previous) < 80);
        if frame == 2 {
            assert!(edge < start);
            assert_eq!(app.page_revision, revision);
        }
        previous = edge;
        let image = surface.snapshot();
        let stride = image.width as usize;
        for y in 85..240 {
            let row = y * stride;
            assert!(
                image.pixels[row + edge..row + edge + 600]
                    == original[row + start..row + start + 600],
                "title or wrapping changed in frame {frame}, row {y}"
            );
        }
    }
    assert!(app.show_toc);
    assert_eq!(previous, start);
    assert_eq!(app.session.current_anchor, anchor);
    assert_eq!(app.page_bitmap.as_ref().unwrap().size(), app.viewport_phys);
    assert_eq!(app.stale_drops, 1);
}

#[test]
fn a_one_frame_reversal_discards_the_queued_layout_before_paint() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.toc_layout = TocLayout::Reflow;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(920.0, 600.0, 1.25).unwrap();
    let mut now = Instant::now();
    ctx.input.time = Some(now);
    ctx.frame(&mut surface, &mut app);
    let wakes = attach_worker(&mut app);
    render(&mut app);
    wakes.recv_timeout(TIMEOUT).unwrap();
    ctx.frame(&mut surface, &mut app);
    let first = app.page_revision;
    for _ in 0..2 {
        click_control(&mut ctx, "目录");
        now += Duration::from_millis(16);
        ctx.input.time = Some(now);
        ctx.frame(&mut surface, &mut app);
        wakes.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(app.page_revision, first);
    }
    assert!(!app.show_toc && !app.toc_sliding);
    app.poll_render_results();
    assert_eq!(app.page_bitmap.as_ref().unwrap().size(), app.viewport_phys);
}

#[test]
fn narrow_drawer_adjusts_the_text_insets_during_the_slide() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.toc_layout = TocLayout::Reflow;
    app.adjust_margin_x(120.0);
    app.adjust_margin_y(100.0);
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(520., 420., 1.0).unwrap();
    let mut now = Instant::now();
    ctx.input.time = Some(now);
    ctx.frame(&mut surface, &mut app);
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    ctx.frame(&mut surface, &mut app);
    let first_ink = |surface: &cpui::Offscreen, edge: f32| {
        let image = surface.snapshot();
        let mut x = usize::MAX;
        let mut y = usize::MAX;
        for (i, row) in image
            .pixels
            .chunks_exact(image.width as usize)
            .enumerate()
            .take(186)
            .skip(120)
        {
            if let Some(j) = row
                .iter()
                .enumerate()
                .skip(edge.round() as usize)
                .find_map(|(j, p)| ((p & 255) < 140).then_some(j))
            {
                x = x.min(j);
                y = y.min(i);
            }
        }
        assert!(x != usize::MAX);
        (x, y)
    };
    let mut last = first_ink(&surface, app.page_clip_left);
    for open in [true, false] {
        click_control(&mut ctx, "目录");
        for frame in 0..16 {
            now += Duration::from_millis(16);
            ctx.input.time = Some(now);
            ctx.frame(&mut surface, &mut app);
            if frame == 0 {
                app.apply_result(receive_page(&app));
            }
            let origin = first_ink(&surface, app.page_clip_left);
            assert!(
                origin.0.abs_diff(last.0) < 36 && origin.1.abs_diff(last.1) <= 2,
                "open={open}, frame={frame}, {last:?} -> {origin:?}"
            );
            last = origin;
        }
    }
}

#[test]
fn page_bitmap_matches_both_physical_edges_at_fractional_zoom_and_dpi() {
    for (dpi, zoom) in [(1.5, 100), (1.0, 110), (1.25, 125), (1.0, 150)] {
        let mut app = SepiaApp::from_samples(load_samples(), None);
        app.settings.zoom_percent = zoom;
        let mut ctx = cpui::Context::new(Theme::light());
        ctx.set_zoom(app.settings.zoom());
        let mut target = cpui::Offscreen::new(1040.0, 760.0, dpi).unwrap();
        ctx.frame(&mut target, &mut app);
        let _wakes = attach_worker(&mut app);
        render(&mut app);
        // Keep the old bitmap at its full physical size until reflow finishes.
        let pixels = app.page_bitmap.as_ref().unwrap().size();
        for percent in [zoom, 80] {
            app.settings.zoom_percent = percent;
            ctx.set_zoom(app.settings.zoom());
            ctx.frame(&mut target, &mut app);
            let rect = bounds(&ctx, "Sepia reading page").unwrap();
            let px = |n: f64| (n as f32 * dpi * ctx.zoom()).round() as u32;
            let drawn = (px(rect.x1) - px(rect.x0), px(rect.y1) - px(rect.y0));
            assert_eq!(pixels, drawn);
        }
    }
}

#[test]
fn wide_pages_recenter_without_reflow_until_the_reader_chooses_full_width() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.toc_layout = TocLayout::Reflow;
    app.settings.motion = false;
    app.adjust_margin_y(100.0);
    // At exactly the limit, enabling it must update the alignment without
    // needing a new bitmap. Widen only the window in the following frame.
    assert!(app.settings.limit_line_width);
    app.settings.limit_line_width = false;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(964.0, 420.0, 1.25).unwrap();
    ctx.frame(&mut surface, &mut app);
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    let gens = app.session.gens;
    let anchor = app.session.current_anchor.clone();
    let width = 42 * 25 + 2 * 70;
    ctx.frame(&mut surface, &mut app);
    app.settings.limit_line_width = true;
    ctx.frame(&mut surface, &mut app);
    let params = app.settings.page_params(false, app.viewport_phys, 1.25);
    let mut surface = cpui::Offscreen::new(1792.0, 420.0, 1.25).unwrap();
    for open in [false, true, false] {
        if open != app.show_toc {
            click_control(&mut ctx, "目录");
        }
        ctx.frame(&mut surface, &mut app);
        let page = bounds(&ctx, "Sepia reading page").unwrap();
        let center = (f64::from(app.page_clip_left) + 1792.0 - 6.0) * 0.5;
        assert!(((page.x0 + page.x1) * 0.5 - center).abs() < 1.0);
        assert_eq!(app.viewport_phys.0, width);
        assert_eq!(app.session.gens, gens);
        assert_eq!(
            app.settings.page_params(open, app.viewport_phys, 1.25),
            params
        );
    }
    let centered = bounds(&ctx, "Sepia reading page");
    open_settings(&mut ctx, &mut surface, &mut app);
    click_control(&mut ctx, "排版");
    ctx.frame(&mut surface, &mut app);
    // The panel is drawn after the page. A font edit must send just one
    // render request, using the new column width even on the first pass.
    for increase in [true, false] {
        let previous = app.page_revision;
        step_font(&mut ctx, increase);
        ctx.frame(&mut surface, &mut app);
        let page = receive_page(&app);
        assert_eq!(page.request_id, previous + 1);
        assert_eq!(page.page.as_ref().unwrap().size().0, app.viewport_phys.0);
        app.apply_result(page);
        ctx.frame(&mut surface, &mut app);
    }
    assert_eq!(bounds(&ctx, "Sepia reading page"), centered);
    click_control(&mut ctx, "限制行宽");
    ctx.frame(&mut surface, &mut app);
    assert!(!app.settings.limit_line_width);
    ctx.frame(&mut surface, &mut app);
    assert_eq!(bounds(&ctx, "Sepia reading page"), centered);
    let full = receive_page(&app);
    assert_eq!(full.page.as_ref().unwrap().size().0, 2225);
    app.apply_result(full);
    ctx.frame(&mut surface, &mut app);
    assert!(bounds(&ctx, "Sepia reading page").unwrap().x0 < 7.);
    assert_eq!(app.session.current_anchor, anchor);
}

fn advance_frame(ctx: &mut cpui::Context, surface: &mut cpui::Offscreen, app: &mut SepiaApp) {
    let now = ctx.input.time.unwrap_or_else(Instant::now);
    ctx.input.time = Some(now + Duration::from_millis(50));
    let frame = ctx.frame(surface, app);
    assert!(frame.open_windows.is_empty() && !frame.request_close && !frame.close_window);
}

fn open_settings(ctx: &mut cpui::Context, surface: &mut cpui::Offscreen, app: &mut SepiaApp) {
    click_control(ctx, "设置");
    let frames = if app.settings.motion { 6 } else { 1 };
    for _ in 0..frames {
        advance_frame(ctx, surface, app);
    }
    assert!(bounds(ctx, "关闭设置").is_some());
}

#[test]
fn settings_fade_both_ways_and_block_the_reader_until_dismissed() {
    use cpui::accesskit::Action;

    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.session.page_count = 3;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(1040.0, 760.0, 1.0).unwrap();
    // Sample the paper well clear of the card and its shadow.
    let paper = |target: &cpui::Offscreen| {
        let image = target.snapshot();
        image.pixels[image.width as usize * 250 + 20] & 255
    };
    advance_frame(&mut ctx, &mut target, &mut app);
    let clear = paper(&target);
    let check_panel = |ctx: &cpui::Context, target: &cpui::Offscreen| {
        let image = target.snapshot();
        let blue = |x: usize, y: usize| image.pixels[image.width as usize * y + x] & 255;
        // The empty header and the page behind it are the same paper color.
        // A scrim painted behind the panel would darken it halfway through.
        assert_eq!(blue(530, 125), clear);
        if let Some(tile) = bounds(ctx, "暖纸") {
            // The paper inside a theme preview must never pick up the selection ring’s ink.
            let bar = blue(tile.x1 as usize - 18, tile.y0 as usize + 6);
            assert!(bar + 1 >= u32::from(ThemeKind::Sepia.palette().bar[2]));
        }
    };
    click_control(&mut ctx, "设置");
    for _ in 0..2 {
        advance_frame(&mut ctx, &mut target, &mut app);
        check_panel(&ctx, &target);
    }
    let opening = paper(&target);
    for _ in 0..5 {
        advance_frame(&mut ctx, &mut target, &mut app);
        check_panel(&ctx, &target);
    }
    let dim = paper(&target);
    assert!(dim < opening && opening < clear);
    let tree = ctx.accessibility();
    let clickable = |label| {
        tree.nodes
            .iter()
            .any(|(_, node)| node.label() == Some(label) && node.supports_action(Action::Click))
    };
    assert!(clickable("关闭设置"));
    for label in ["最小化", "最大化", "关闭", "下一页"] {
        assert!(!clickable(label));
    }

    ctx.input.shortcuts.push(cpui::Shortcut::command('b'));
    ctx.input.keys.push(Key::PageDown);
    advance_frame(&mut ctx, &mut target, &mut app);
    assert!(!app.show_toc);
    assert_eq!(app.session.page_index, 0);
    // A click on the scrim would turn the page if it reached the reader.
    ctx.input.pointer = Some((1000.0, 300.0));
    ctx.input.down = true;
    ctx.input.pressed = true;
    advance_frame(&mut ctx, &mut target, &mut app);
    ctx.input.down = false;
    ctx.input.released = true;
    advance_frame(&mut ctx, &mut target, &mut app);
    ctx.input.keys.push(Key::PageDown);
    advance_frame(&mut ctx, &mut target, &mut app);
    check_panel(&ctx, &target);
    let closing = paper(&target);
    assert!(dim < closing && closing < clear);
    for _ in 0..5 {
        advance_frame(&mut ctx, &mut target, &mut app);
        check_panel(&ctx, &target);
    }
    assert_eq!(paper(&target), clear);
    assert!(bounds(&ctx, "关闭设置").is_none());
    assert_eq!(app.session.page_index, 0);
    ctx.input.keys.push(Key::PageDown);
    advance_frame(&mut ctx, &mut target, &mut app);
    assert_eq!(app.session.page_index, 1);
}

pub(crate) fn step_font(ctx: &mut cpui::Context, increase: bool) {
    use cpui::accesskit::{Action, ActionRequest, Role, TreeId};

    let tree = ctx.accessibility();
    let (id, _) = tree
        .nodes
        .iter()
        .find(|(_, node)| node.role() == Role::SpinButton && node.label() == Some("字号"))
        .expect("font size control");
    assert!(ctx.accessibility_action(ActionRequest {
        action: if increase {
            Action::Increment
        } else {
            Action::Decrement
        },
        target_tree: TreeId::ROOT,
        target_node: *id,
        data: None,
    }));
}

#[test]
fn status_bar_slides_both_ways_without_moving_or_repaginating_the_page() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    let mut reader = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(1040.0, 760.0, 1.25).unwrap();
    reader.input.time = Some(Instant::now());
    reader.frame(&mut target, &mut app);
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    reader.frame(&mut target, &mut app);
    let page = bounds(&reader, "Sepia reading page").unwrap();
    let generations = app.session.gens;
    let initial = bounds(&reader, "下一页").unwrap();
    open_settings(&mut reader, &mut target, &mut app);
    let mut now = reader.input.time.unwrap();
    for shown in [false, true] {
        click_control(&mut reader, "状态栏");
        reader.frame(&mut target, &mut app);
        assert_eq!(app.settings.status_bar, shown);
        let mut positions = Vec::new();
        for frame in 0..16 {
            now += Duration::from_millis(16);
            reader.input.time = Some(now);
            let output = reader.frame(&mut target, &mut app);
            if frame == 0 {
                assert!(output.repaint);
            }
            if let Some(next) = bounds(&reader, "下一页") {
                positions.push(next.y0);
            }
            assert_eq!(bounds(&reader, "Sepia reading page"), Some(page));
            assert_eq!(app.session.gens, generations);
        }
        if shown {
            positions.reverse();
        }
        assert!(positions.is_sorted());
        positions.dedup();
        assert!(positions.len() > 2);
        assert_eq!(bounds(&reader, "下一页"), shown.then_some(initial));
    }
}

fn wait_settings(app: &mut SepiaApp) {
    let (ready, done) = unbounded();
    app.scheduler.interactive(move || ready.send(()).unwrap());
    done.recv_timeout(TIMEOUT).unwrap();
    app.poll_settings();
    assert!(app.settings_result.is_none());
}

#[test]
fn settings_remain_reachable_without_the_status_bar_and_survive_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.load_settings(path.clone());
    assert!(app.settings.status_bar && app.settings.motion);
    assert_eq!(app.settings.zoom_percent, 100);
    assert_eq!(app.settings.toc_layout, TocLayout::Overlay);
    assert!(!app.window_options().decorations);
    let mut ctx = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(1040.0, 760.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    let original_size = app.viewport_phys;
    let original_gens = app.session.gens;
    assert!(bounds(&ctx, "字号").is_none() && bounds(&ctx, "暖纸").is_none());
    open_settings(&mut ctx, &mut target, &mut app);
    assert_eq!(app.viewport_phys, original_size);
    assert_eq!(app.session.gens, original_gens);
    click_control(&mut ctx, "夜间");
    advance_frame(&mut ctx, &mut target, &mut app);
    assert_eq!(app.settings.theme, ThemeKind::Night);
    assert_eq!(app.session.gens.layout, original_gens.layout);
    assert_eq!(app.session.gens.paint, original_gens.paint + 1);
    click_control(&mut ctx, "目录遮盖");
    advance_frame(&mut ctx, &mut target, &mut app);
    click_control(&mut ctx, "调整正文区域");
    advance_frame(&mut ctx, &mut target, &mut app);
    assert_eq!(app.settings.toc_layout, TocLayout::Reflow);
    for label in ["动态效果", "状态栏", "关闭设置"] {
        click_control(&mut ctx, label);
        advance_frame(&mut ctx, &mut target, &mut app);
    }
    assert!(!app.settings.motion && !app.settings.status_bar);
    ctx.frame(&mut target, &mut app);
    assert_eq!(ctx.theme().motion, 0.0);
    assert!(bounds(&ctx, "关闭设置").is_none());
    assert!(bounds(&ctx, "下一页").is_none());
    assert_eq!(app.viewport_phys, original_size);
    assert_eq!(app.session.gens.layout, original_gens.layout);
    open_settings(&mut ctx, &mut target, &mut app);
    click_control(&mut ctx, "缩放比例");
    ctx.frame(&mut target, &mut app);
    click_control(&mut ctx, "125%");
    ctx.frame(&mut target, &mut app);
    assert_eq!(ctx.zoom(), 1.25);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.scale_factor, 1.25);
    ctx.input.keys.push(Key::Escape);
    advance_frame(&mut ctx, &mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(bounds(&ctx, "关闭设置").is_none());

    wait_settings(&mut app);
    let mut reopened = SepiaApp::from_samples(load_samples(), None);
    reopened.load_settings(path);
    assert_eq!(reopened.settings, app.settings);
    assert_eq!(reopened.window_options().zoom, 1.25);
}

#[test]
fn changing_reading_font_replaces_the_layout_at_the_same_anchor() {
    let (mut app, _wakes) = reader((520, 346));
    app.switch_sample(1);
    render(&mut app);
    assert!(app.session.page_count > 1);
    app.turn_page(1);
    render(&mut app);
    let anchor = app.session.current_anchor.clone();
    let original = app.page_bitmap.clone().unwrap();
    for family in ["JetBrains Mono", ""] {
        app.settings.typography.latin_font = family.to_owned();
        app.settings.typography.cjk_font = family.to_owned();
        app.request_reflow(Action::Reflow);
        render(&mut app);
        assert_eq!(app.session.current_anchor, anchor);
        assert!(!app.last_layout_reused);
        assert_eq!(
            app.page_bitmap.as_ref().unwrap().rgba() == original.rgba(),
            family.is_empty()
        );
    }
}

#[test]
fn font_menu_reflows_persists_and_resets_only_reading_fonts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.load_settings(path.clone());
    app.settings.motion = false;
    app.adjust_font_size(2.0);
    assert!(app.settings.typography.cjk_font.is_empty());
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(1040.0, 760.0, 1.0).unwrap();
    ctx.frame(&mut surface, &mut app);
    open_settings(&mut ctx, &mut surface, &mut app);
    let before = app.session.gens.layout;
    for label in ["排版", "字体", "其他字体", "JetBrains Mono"] {
        click_control(&mut ctx, label);
        advance_frame(&mut ctx, &mut surface, &mut app);
    }
    assert_eq!(app.settings.typography.latin_font, "JetBrains Mono");
    assert_eq!(app.session.gens.layout, before + 1);
    for label in ["字体", "后备字体", "后备字体 霞鹜文楷", "关闭设置"] {
        click_control(&mut ctx, label);
        advance_frame(&mut ctx, &mut surface, &mut app);
    }
    wait_settings(&mut app);
    let mut reopened = SepiaApp::from_samples(load_samples(), None);
    reopened.load_settings(path);
    assert_eq!(reopened.settings.typography.cjk_font, "JetBrains Mono");
    assert_eq!(
        reopened.settings.typography.fallback_fonts,
        ["LXGW WenKai GB Screen"]
    );
    open_settings(&mut ctx, &mut surface, &mut app);
    for label in ["字体", "系统默认"] {
        click_control(&mut ctx, label);
        advance_frame(&mut ctx, &mut surface, &mut app);
    }
    assert!(
        app.settings
            .typography
            .same_fonts(&Settings::default().typography)
    );
    assert_eq!(app.settings.typography.font_size, 22.0);
}

#[test]
fn legacy_bundled_defaults_migrate_without_losing_other_preferences() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let mut old = Settings {
        typography: sepia_core::TypographyConfig::default(),
        ..Settings::default()
    };
    old.typography.margin_x = 84.0;
    for custom in [false, true] {
        if custom {
            old.typography.cjk_font = "Custom family".into();
        }
        let mut value = serde_json::to_value(&old).unwrap();
        value["typography"]
            .as_object_mut()
            .unwrap()
            .remove("fallback_fonts");
        std::fs::write(&path, value.to_string()).unwrap();
        let mut app = SepiaApp::from_samples(load_samples(), None);
        app.load_settings(dir.path().join("config.toml"));
        if custom {
            assert!(app.settings.typography.same_fonts(&old.typography));
        } else {
            assert!(app.settings.typography.cjk_font.is_empty());
            assert!(app.settings.typography.latin_font.is_empty());
        }
        assert_eq!(app.settings.typography.mono_font, old.typography.mono_font);
        assert_eq!(app.settings.typography.margin_x, 84.0);
    }
}

#[test]
fn settings_search_finds_other_sections_and_resets_only_the_chosen_value() {
    use cpui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.motion = false;
    app.adjust_margin_x(96.0);
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(1040.0, 760.0, 1.25).unwrap();
    ctx.frame(&mut surface, &mut app);
    open_settings(&mut ctx, &mut surface, &mut app);
    let tree = ctx.accessibility();
    let (id, _) = tree
        .nodes
        .iter()
        .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some("搜索设置"))
        .unwrap();
    assert!(ctx.accessibility_action(ActionRequest {
        action: Action::SetValue,
        target_tree: TreeId::ROOT,
        target_node: *id,
        data: Some(ActionData::Value("字号".into())),
    }));
    ctx.frame(&mut surface, &mut app);
    assert_eq!(app.settings_view.query, "字号");
    let mut compact = cpui::Offscreen::new(MIN_SIZE.0, MIN_SIZE.1, 1.25).unwrap();
    ctx.frame(&mut compact, &mut app);
    let search = bounds(&ctx, "搜索设置").unwrap();
    let close = bounds(&ctx, "关闭设置").unwrap();
    assert!(search.x1 <= close.x0 && close.x1 <= f64::from(MIN_SIZE.0));
    step_font(&mut ctx, true);
    ctx.frame(&mut compact, &mut app);
    assert_eq!(app.settings.typography.font_size, 21.0);
    ctx.frame(&mut surface, &mut app);
    click_control(&mut ctx, "恢复默认字号");
    ctx.frame(&mut surface, &mut app);
    assert_eq!(app.settings.typography.font_size, 20.0);
    assert_eq!(app.settings.typography.margin_x, 96.0);
    ctx.input.keys.push(Key::Escape);
    assert!(!ctx.frame(&mut surface, &mut app).request_close);
    assert!(app.settings_view.query.is_empty());
    click_control(&mut ctx, "排版");
    ctx.frame(&mut surface, &mut app);
    click_control(&mut ctx, "恢复默认左右页边距");
    ctx.frame(&mut surface, &mut app);
    assert_eq!(app.settings.typography.margin_x, 56.0);
}

#[test]
fn custom_window_controls_request_native_actions_and_preserve_restored_size() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.motion = false;
    app.settings.zoom_percent = 125;
    let mut ctx = cpui::Context::new(Theme::light());
    ctx.set_zoom(app.settings.zoom());
    ctx.set_window_position(Some((45.0, 60.0)));
    let mut target = cpui::Offscreen::new(880.0, 640.0, 1.25).unwrap();
    ctx.frame(&mut target, &mut app);
    click_control(&mut ctx, "关闭");
    let close = ctx.frame(&mut target, &mut app);
    assert!(close.request_close && !close.close_window);
    click_control(&mut ctx, "最小化");
    assert!(ctx.frame(&mut target, &mut app).minimize_window);
    click_control(&mut ctx, "最大化");
    assert_eq!(
        ctx.frame(&mut target, &mut app).window_maximized,
        Some(true)
    );

    ctx.set_window_maximized(true);
    let mut maximized = cpui::Offscreen::new(1320.0, 860.0, 1.25).unwrap();
    ctx.frame(&mut maximized, &mut app);
    open_settings(&mut ctx, &mut maximized, &mut app);
    click_control(&mut ctx, "系统标题栏");
    let change = ctx.frame(&mut maximized, &mut app);
    assert_eq!(change.decorations, Some(true));
    assert!(change.open_windows.is_empty() && !change.close_window);
    let options = app.window_options();
    assert!(options.icon.is_some());
    assert!(options.decorations && options.maximized);
    assert_eq!(options.size, (880.0, 640.0));
    ctx.frame(&mut maximized, &mut app);
    assert!(bounds(&ctx, "关闭设置").is_some());
    assert!(bounds(&ctx, "最小化").is_none());
    assert!(bounds(&ctx, "最大化").is_none());
    click_control(&mut ctx, "系统标题栏");
    let change = ctx.frame(&mut maximized, &mut app);
    assert_eq!(change.decorations, Some(false));
    assert!(change.open_windows.is_empty() && !change.close_window);
    ctx.frame(&mut maximized, &mut app);
    assert!(bounds(&ctx, "最小化").is_some());
    assert!(bounds(&ctx, "还原").is_some());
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
    app.settings.motion = false;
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
    let links = |ctx: &cpui::Context| {
        ctx.accessibility()
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Link)
            .filter_map(|(_, n)| n.label().map(str::to_owned))
            .collect::<Vec<_>>()
    };
    let first = links(&ctx);
    assert!(first.len() < 60);
    assert!(first.iter().any(|s| s == "第 1 章"));
    assert!(!first.iter().any(|s| s == "第 49 节"));
    ctx.input.pointer = Some((128.0, 448.0));
    ctx.input.scroll = 40_000.0;
    ctx.input.touch_scroll = true;
    ctx.frame(&mut target, &mut app);
    let last = links(&ctx);
    assert!(last.len() < 60);
    assert!(!last.iter().any(|s| s == "第 1 章"));
    assert!(last.iter().any(|s| s == "第 49 节"));
    // Removing the bar must not reset a manually scrolled list to the top.
    for shown in [false, true] {
        app.settings.status_bar = shown;
        ctx.frame(&mut target, &mut app);
        assert_eq!(links(&ctx), last);
    }
    click_control(&mut ctx, "第 49 节");
    ctx.frame(&mut target, &mut app);
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    assert_eq!(app.session.spine_index, 19);
    assert_eq!(
        app.session.current_anchor.element_id.as_deref(),
        Some("s49")
    );
    assert_eq!(app.current_toc_row(), Some(999));
    assert!(!app.show_toc);
    // Open away from the last manually scrolled position.
    app.jump_to_chapter(10, Some("s25".into()), PageTarget::START);
    render(&mut app);
    click_control(&mut ctx, "目录");
    ctx.frame(&mut target, &mut app);
    let highlighted = |ctx: &cpui::Context| {
        ctx.accessibility()
            .nodes
            .iter()
            .filter(|(_, node)| node.aria_current() == Some(cpui::accesskit::AriaCurrent::Page))
            .filter_map(|(_, node)| node.label().map(str::to_owned))
            .collect::<Vec<_>>()
    };
    assert_eq!(highlighted(&ctx), ["第 25 节"]);
    ctx.input.scroll = -40_000.0;
    ctx.input.touch_scroll = true;
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(links(&ctx).iter().any(|title| title == "第 1 章"));
    click_control(&mut ctx, "定位到当前章节");
    ctx.frame(&mut target, &mut app);
    assert_eq!(highlighted(&ctx), ["第 25 节"]);
    ctx.input.keys.push(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(!app.show_toc);
    assert!(
        app.cover
            .thumbnail(&app.books[0].book, &app.scheduler, Waker::new(|| {}))
            .is_some()
    );

    app.open_epub_file(&samples.join("mixed.epub"));
    complete_open(&mut app);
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
    assert!(finish_close(&mut app));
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
    assert!(!finish_close(&mut app));
    assert!(app.progress_error());
    assert_eq!(std::fs::read_to_string(store.path()).unwrap(), "damaged");
    std::fs::rename(original, store.path()).unwrap();
    assert!(finish_close(&mut app));
    assert_eq!(store.get("b").unwrap().unwrap().anchor, latest);
    assert_eq!(store.get("a").unwrap().unwrap().anchor, first);
}

#[test]
fn reflow_preserves_pending_cross_chapter_spread_turns() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_library_book(&path);
    let mut app = SepiaApp::from_epub_path(&path, None).unwrap();
    let _wakes = attach_worker(&mut app);
    app.set_viewport((801, 430), 1.0);
    app.set_mode(ReadingMode::Spread);
    render(&mut app);

    // The intro shares a spread with the first page of the next chapter.
    app.turn_page(1);
    let before_reflow = request(&mut app);
    app.adjust_font_size(2.0);
    app.adjust_line_height(1.9);
    render(&mut app);
    assert_eq!(app.session.spine_index, 1);
    assert_eq!(app.session.spread.unwrap().left_page, 1);

    // Return to the intro, then narrow the viewport during the next turn.
    app.turn_page(-1);
    app.adjust_font_size(-2.0);
    render(&mut app);
    assert_eq!(app.session.spine_index, 0);
    assert_eq!(app.session.spread.unwrap().left_page, 0);
    app.turn_page(1);
    app.set_viewport((400, 430), 1.0);
    render(&mut app);
    assert_eq!((app.session.spine_index, app.session.page_index), (1, 1));
    assert!(app.session.page_count > 1);

    // Turning back from an even-left spread targets the previous chapter's end.
    app.set_viewport((801, 430), 1.0);
    app.jump_to_chapter(1, None, PageTarget::START);
    render(&mut app);
    app.turn_page(-1);
    app.set_mode(ReadingMode::Scroll);
    render(&mut app);
    app.apply_result(before_reflow);
    assert_eq!(app.stale_drops, 1);
    assert_eq!(app.session.spine_index, 0);
    assert!(app.session.scroll.is_some());
}

#[test]
fn spread_pairs_columns_at_native_scale_and_preserves_right_page_anchor() {
    let (mut app, _wakes) = reader((400, 430));
    let left = request(&mut app);
    let first = left.rgba();
    let count = left.page_count;
    app.apply_result(left);
    app.turn_page(1);
    let right = request(&mut app);
    let second = right.rgba();
    let anchor = right.anchor.clone();
    app.apply_result(right);

    app.set_viewport((801, 430), 1.0);
    app.set_mode(ReadingMode::Spread);
    let spread = request(&mut app);
    assert_eq!(spread.page.as_ref().unwrap().size().0, 801);
    assert_eq!(spread.page_count, count.div_ceil(2));
    assert_eq!(spread.page_index, 0);
    assert_eq!(spread.anchor, anchor);
    for (y, row) in spread
        .rgba()
        .as_chunks::<{ 801 * 4 }>()
        .0
        .iter()
        .enumerate()
    {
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
    assert_eq!(back.rgba(), second);
}

#[test]
fn scroll_moves_by_pixels_across_pages_and_preserves_anchor_on_mode_changes() {
    let (mut app, _wakes) = reader((820, 360));
    render(&mut app);
    app.set_mode(ReadingMode::Scroll);
    let start = request(&mut app);
    assert!(start.layout_reused);
    let pixels = start.rgba();
    app.apply_result(start);
    app.scroll_by(75.0);
    let moved = request(&mut app);
    assert_eq!(moved.scroll.unwrap().offset, 75);
    assert!(moved.layout_reused);
    let stride = 820 * 4;
    // The first visible column is now 75px farther into the same text.
    assert_eq!(
        &pixels[119 * stride..274 * stride],
        &moved.rgba()[44 * stride..199 * stride]
    );
    app.apply_result(moved);
    let original = app.session.current_anchor.clone();
    let before = app.page_bitmap.clone().unwrap();
    // Returning from a side-by-side contents panel must restore the partial
    // first line and not just its text anchor.
    app.set_viewport((523, 360), 1.0);
    render(&mut app);
    app.set_viewport((820, 360), 1.0);
    render(&mut app);
    assert_eq!(app.session.current_anchor, original);
    assert_eq!(app.session.scroll.unwrap().offset, 75);
    assert!(app.page_bitmap.as_ref().unwrap().rgba() == before.rgba());
    app.set_theme(ThemeKind::Night);
    let night = request(&mut app);
    assert_eq!(
        night.rgba()[100 * stride..100 * stride + 4],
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
    let original = start.rgba();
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
    assert!(back.rgba() == original);
}

#[test]
fn mode_controls_and_wheel_are_scoped_to_the_reader() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.switch_sample(3);
    app.settings.motion = false;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(1040.0, 720.0, 1.25).unwrap();
    ctx.frame(&mut target, &mut app);
    open_settings(&mut ctx, &mut target, &mut app);
    click_control(&mut ctx, "排版");
    ctx.frame(&mut target, &mut app);
    for (label, mode) in [
        ("双页", ReadingMode::Spread),
        ("连续滚动", ReadingMode::Scroll),
    ] {
        click_control(&mut ctx, "阅读模式");
        ctx.frame(&mut target, &mut app);
        click_control(&mut ctx, label);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.settings.mode, mode);
    }
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    ctx.input.pointer = Some((300.0, 310.0));
    ctx.input.scroll = 64.0;
    ctx.input.keys.push(Key::PageDown);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.scroll.unwrap().offset, 0);
    click_control(&mut ctx, "关闭设置");
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    click_control(&mut ctx, "目录");
    ctx.frame(&mut target, &mut app);
    ctx.input.pointer = Some((120.0, 300.0));
    for touch in [false, true] {
        ctx.input.touch_scroll = touch;
        ctx.input.scroll = 64.0;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.session.scroll.unwrap().offset, 0);
    }
    // Touch drags still reach the part of the page visible beside the drawer.
    ctx.input.pointer = Some((550.0, 300.0));
    ctx.input.touch_scroll = true;
    ctx.input.scroll = 64.0;
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.scroll.unwrap().offset, 80);
    let moved = receive_page(&app);
    app.apply_result(moved);
    ctx.input.keys.push(Key::Escape);
    ctx.frame(&mut target, &mut app);
    ctx.input.pointer = Some((120.0, 300.0));
    ctx.input.scroll = 16.0;
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.scroll.unwrap().offset, 100);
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
    assert!(first.rgba().as_chunks::<4>().0.contains(&[10, 20, 30, 255]));
    app.apply_result(first);

    app.set_mode(ReadingMode::Single);
    render(&mut app);
    app.set_mode(ReadingMode::Scroll);
    render(&mut app);
    assert_eq!(app.session.scroll.unwrap().offset, 0);
}

#[test]
fn rapid_theme_changes_keep_the_reader_and_settings_on_the_same_palette() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    let mut reader = cpui::Context::new(Theme::light());
    let mut page = cpui::Offscreen::new(760.0, 540.0, 1.25).unwrap();
    reader.frame(&mut page, &mut app);
    let _wakes = attach_worker(&mut app);
    render(&mut app);
    reader.frame(&mut page, &mut app);
    open_settings(&mut reader, &mut page, &mut app);
    app.set_theme(ThemeKind::Day);
    let mut superseded = Some(request(&mut app));
    let mut now = reader.input.time.unwrap();
    for (kind, frames) in [
        (ThemeKind::Night, 16),
        (ThemeKind::Sage, 3),
        (ThemeKind::Night, 1),
        (ThemeKind::Day, 16),
        (ThemeKind::Sepia, 1),
    ] {
        let shown = *reader.theme();
        let target = view::reader_theme(kind, true);
        assert!(target.motion > 0.0);
        click_control(&mut reader, kind.label());
        now += Duration::from_millis(16);
        reader.input.time = Some(now);
        reader.frame(&mut page, &mut app);
        assert_eq!(app.settings.theme, kind);
        if let Some(late) = superseded.take() {
            let revision = app.page_revision;
            app.apply_result(late);
            assert_eq!(app.page_revision, revision);
        }
        assert_eq!(*reader.theme(), shown);
        let result = receive_page(&app);
        assert_eq!(result.rgba()[..4], kind.palette().bg);
        app.apply_result(result);
        for frame in 0..frames {
            now += Duration::from_millis(16);
            reader.input.time = Some(now);
            reader.frame(&mut page, &mut app);
            assert_eq!(app.settings.theme, kind);
            assert!(bounds(&reader, "关闭设置").is_some());
            assert_eq!(*reader.theme(), target, "reader {kind:?} frame {frame}");
        }
    }
}

#[test]
fn settings_text_keeps_contrast_across_themes() {
    fn luminance(pixel: u32) -> f64 {
        let [_, r, g, b] = pixel.to_be_bytes();
        let linear = |byte| {
            let x = f64::from(byte) / 255.0;
            if x <= 0.04045 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    }

    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.status_bar = false;
    let mut ctx = cpui::Context::new(Theme::light());
    ctx.set_text_antialias(cpui::TextAntialias::Grayscale);
    // Use the book font so the captured strokes don't depend on system CJK fonts.
    let font = sepia_layout::discover_font_dir()
        .unwrap()
        .join("LXGWWenKaiGBScreen.ttf");
    let mut fonts = cpui::FontSet::default();
    fonts.ui.insert(0, cpui::FontSpec::Path(font));
    let scale = 1.25;
    let px = |coord: f64| (coord * f64::from(scale)).round() as usize;
    let mut surface = cpui::Offscreen::with_fonts(1040.0, 760.0, scale, &fonts)
        .unwrap()
        .with_hinting(false);
    ctx.frame(&mut surface, &mut app);
    open_settings(&mut ctx, &mut surface, &mut app);
    for kind in ThemeKind::ALL {
        app.set_theme(kind);
        ctx.frame(&mut surface, &mut app);
        let tree = ctx.accessibility();
        let image = surface.snapshot();
        let stride = image.width as usize;
        for label in [
            "阅读主题",
            "界面",
            "恢复默认状态栏",
            "搜索设置",
            "状态栏",
            "显示页码、章节和阅读进度",
        ] {
            let rect = tree
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
                .and_then(|(_, node)| node.bounds())
                .unwrap_or_else(|| panic!("missing {label}"));
            let rows = px(rect.y0) * stride..px(rect.y1) * stride;
            let (mut low, mut high) = (1.0_f64, 0.0_f64);
            for row in image.pixels[rows].chunks_exact(stride) {
                for &pixel in &row[px(rect.x0)..px(rect.x1)] {
                    let light = luminance(pixel);
                    low = low.min(light);
                    high = high.max(light);
                }
            }
            let ratio = (high + 0.05) / (low + 0.05);
            assert!(ratio >= 4.5, "{kind:?} {label} contrast {ratio}");
        }
    }
}

#[test]
fn independent_preference_edits_merge_without_touching_legacy_or_window_state() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("settings.json");
    let old = br#"{"zoom_percent":125,"theme":"Sage"}"#;
    std::fs::write(&legacy, old).unwrap();
    let config = dir.path().join("config.toml");
    let window = dir.path().join("window_state.toml");
    let load = || {
        let mut app = SepiaApp::from_samples(load_samples(), None);
        app.load_settings(config.clone());
        app.windows.load(window.clone()).unwrap();
        app
    };
    let mut first = load();
    let mut second = load();
    assert_eq!(first.settings.zoom_percent, 125);
    first.save_settings();
    wait_settings(&mut first);
    assert!(!config.exists());
    first.settings.typography.font_size = 27.;
    first.settings.theme = ThemeKind::Night;
    second.settings.typography.margin_x = 34.;
    first.save_settings();
    second.save_settings();
    wait_settings(&mut first);
    wait_settings(&mut second);
    assert!(!window.exists());
    let mut restored = load();
    assert_eq!(restored.settings.theme, ThemeKind::Night);
    assert_eq!(restored.settings.typography.font_size, 27.);
    assert_eq!(restored.settings.typography.margin_x, 34.);
    assert_eq!(restored.settings.zoom_percent, 125);
    let mut ctx = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(920., 680., 1.).unwrap();
    ctx.frame(&mut target, &mut restored);
    assert!(finish_close(&mut restored));
    assert_eq!(load().window_options().size, (920., 680.));
    assert_eq!(std::fs::read(&legacy).unwrap(), old);
    std::fs::write(&config, "broken = [").unwrap();
    second.settings.motion = false;
    second.save_settings();
    wait_settings(&mut second);
    assert_eq!(second.notice, Some("设置未能保存到本地"));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "broken = [");
}

fn write_library_book(path: &Path) {
    let cover = images::make_png(360, 512, [24, 64, 88, 255]).unwrap();
    let opf = r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
        <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>海边手记</dc:title><dc:creator>陈小溪</dc:creator></metadata>
        <manifest>
            <item id="cover" href="cover.png" media-type="image/png" properties="cover-image"/>
            <item id="a" href="a.xhtml" media-type="application/xhtml+xml"/>
            <item id="b" href="b.xhtml" media-type="application/xhtml+xml"/>
        </manifest>
        <spine><itemref idref="a"/><itemref idref="b"/></spine>
    </package>"#;
    let body = format!(
        "<html><body>{}</body></html>",
        "<p>潮水渐涨，没过了脚边的礁石。</p>".repeat(150)
    );
    epub::write_archive(
        std::fs::File::create(path).unwrap(),
        &[
            ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/cover.png", &cover),
            ("OEBPS/a.xhtml", b"<html><body><p>Intro</p></body></html>"),
            ("OEBPS/b.xhtml", body.as_bytes()),
        ],
    )
    .unwrap();
}

pub(crate) fn complete_open(app: &mut SepiaApp) {
    let deadline = Instant::now() + TIMEOUT;
    while app.opening.is_some() || app.restoring_json.is_some() {
        app.poll_library();
        app.poll_render_results();
        app.poll_open(Waker::new(|| {}));
        assert!(Instant::now() < deadline, "book did not open");
        std::thread::yield_now();
    }
}

fn open_with_library(path: &Path) -> SepiaApp {
    let mut app = SepiaApp::from_epub_path(path, None).unwrap();
    app.library_dir = Some(path.parent().unwrap().to_path_buf());
    attach_worker(&mut app);
    app.set_viewport((520, 346), 1.);
    assert!(app.library.as_ref().unwrap().flush());
    app.poll_library();
    render(&mut app);
    app
}

#[test]
fn sqlite_reopens_renamed_book_and_late_reflow_in_old_window_never_reverts_progress() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.epub");
    write_library_book(&path);
    let legacy = JsonProgressStore::new(dir.path().join("progress.json"));
    legacy
        .save_anchor(
            book_key_for_path(&path),
            "旧标题",
            ReadingAnchor::start_of("OEBPS/b.xhtml"),
        )
        .unwrap();
    let mut old = open_with_library(&path);
    assert_eq!(old.session.spine_index, 1);
    let mut new = open_with_library(&path);
    new.turn_page(1);
    render(&mut new);
    let anchor = new.session.current_anchor.clone();
    assert_ne!(anchor, old.session.current_anchor);
    new.library
        .as_ref()
        .unwrap()
        .cache(new.active_entry().id, &[7, 93]);
    assert!(finish_close(&mut new));
    drop(new);
    old.adjust_font_size(4.);
    render(&mut old);
    assert!(finish_close(&mut old));
    drop(old);
    let renamed = dir.path().join("new.epub");
    std::fs::rename(path, &renamed).unwrap();
    let app = open_with_library(&renamed);
    assert_eq!(app.session.current_anchor, anchor);
    assert_eq!(app.active_entry().accuracy, Accuracy::Calculated);
    assert_eq!(app.active_entry().prefix, [0, 7, 100]);
    assert_eq!(legacy.load_all().unwrap().books.len(), 1);
}

#[test]
fn failed_sqlite_migration_can_retry_without_losing_navigation_or_overwriting_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.epub");
    write_library_book(&path);
    let json = dir.path().join("progress.json");
    std::fs::write(&json, "damaged").unwrap();
    let mut app = SepiaApp::from_epub_path(&path, None).unwrap();
    app.library_dir = Some(dir.path().to_owned());
    attach_worker(&mut app);
    app.set_viewport((520, 346), 1.);
    // Observe the failed migration before turning from the fallback page.
    assert!(!app.library.as_ref().unwrap().flush());
    app.poll_library();
    render(&mut app);
    app.turn_page(1);
    render(&mut app);
    assert_eq!(app.session.spine_index, 1);
    assert!(!finish_close(&mut app));
    assert!(app.progress_error());
    assert_eq!(std::fs::read_to_string(&json).unwrap(), "damaged");
    std::fs::rename(json, dir.path().join("preserved.json")).unwrap();
    app.retry_progress();
    assert!(finish_close(&mut app));
    assert!(!app.progress_error());
    assert_eq!(
        open_with_library(&path).session.current_anchor,
        app.session.current_anchor
    );
}

#[test]
fn queued_open_restores_progress_before_bulk_import_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_library_book(&path);
    let anchor = ReadingAnchor::start_of("OEBPS/b.xhtml");
    JsonProgressStore::new(dir.path().join("progress.json"))
        .save_anchor(book_key_for_path(&path), "海边手记", anchor.clone())
        .unwrap();
    let mut app = SepiaApp::from_epub_path(&path, None).unwrap();

    // Pause after each reply so the order is independent of file size and CPU speed.
    let (wake, wakes) = unbounded();
    let (resume, wait) = unbounded();
    let waker = Waker::new(move || {
        let _ = wake.send(());
        let _ = wait.recv_timeout(TIMEOUT);
    });
    let client = library::Client::start(dir.path().to_owned(), waker);
    let _initial = client.shelf(None);
    wakes.recv_timeout(TIMEOUT).unwrap();
    let batch = client.import(vec![path.clone(), dir.path().join("missing.epub"), path]);
    app.library = Some(client);
    app.open_library_entry();
    resume.send(()).unwrap();
    wakes.recv_timeout(TIMEOUT).unwrap();
    app.poll_library();
    assert_eq!(app.session.current_anchor, anchor);
    assert!(batch.is_empty());

    drop(resume);
    assert!(app.library.as_ref().unwrap().flush());
    let outcome = batch.try_recv().unwrap();
    assert_eq!((outcome.imported, outcome.failed), (2, 1));
    assert_eq!(outcome.books.len(), 1);
}

#[test]
fn unavailable_shelf_opens_local_books_from_the_chooser_and_drop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_library_book(&path);
    let json = dir.path().join("progress.json");
    std::fs::write(&json, "damaged").unwrap();
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.library_dir = Some(dir.path().to_owned());
    app.shelf = Some(view::Shelf::default());
    attach_worker(&mut app);
    assert!(!app.library.as_ref().unwrap().flush());
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(520., 420., 1.).unwrap();
    ctx.frame(&mut surface, &mut app);
    click_control(&mut ctx, "打开书籍");
    let (id, dialog) = ctx.frame(&mut surface, &mut app).file_dialog.unwrap();
    assert_eq!(dialog.kind, cpui::FileDialogKind::OpenFile);
    ctx.input.file_dialog = Some((id, vec![path.clone()]));
    ctx.frame(&mut surface, &mut app);
    complete_open(&mut app);
    assert!(app.shelf.is_none());
    assert_eq!(app.active_entry().book.metadata().title, "海边手记");
    app.show_shelf();
    ctx.input.dropped.push(path);
    ctx.frame(&mut surface, &mut app);
    complete_open(&mut app);
    assert!(app.shelf.is_none());
    assert!(app.progress_error());
    assert_eq!(std::fs::read_to_string(json).unwrap(), "damaged");
}

#[test]
fn chooser_results_keep_their_original_action_across_view_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    let copy = dir.path().join("copy.epub");
    write_library_book(&path);
    std::fs::copy(&path, &copy).unwrap();
    let mut app = open_with_library(&path);
    app.settings.motion = false;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(920., 640., 1.).unwrap();
    ctx.frame(&mut surface, &mut app);
    ctx.input.shortcuts.push(cpui::Shortcut::command('o'));
    let (open, _) = ctx.frame(&mut surface, &mut app).file_dialog.unwrap();
    app.show_shelf();
    ctx.input.file_dialog = Some((open, vec![path.clone()]));
    ctx.frame(&mut surface, &mut app);
    complete_open(&mut app);
    assert!(app.shelf.is_none());

    app.show_shelf();
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);
    click_control(&mut ctx, "导入书籍");
    let (import, _) = ctx.frame(&mut surface, &mut app).file_dialog.unwrap();
    click_control(&mut ctx, "海边手记");
    ctx.frame(&mut surface, &mut app);
    complete_open(&mut app);
    ctx.frame(&mut surface, &mut app);
    open_settings(&mut ctx, &mut surface, &mut app);
    ctx.input.file_dialog = Some((import, vec![copy.clone()]));
    ctx.frame(&mut surface, &mut app);
    assert!(app.library.as_ref().unwrap().flush());
    assert!(app.shelf.is_none());
    assert_eq!(app.active_entry().book_key, Some(book_key_for_path(&path)));
    let db = sepia_storage::Library::open(dir.path()).unwrap();
    assert_eq!(db.shelf().unwrap()[0].path, book_key_for_path(&copy));
}

#[test]
fn empty_shelf_imports_books_without_opening_and_omits_removed_controls() {
    use cpui::{FileDialogKind, accesskit::Role};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_library_book(&path);
    let broken = dir.path().join("broken.epub");
    std::fs::write(&broken, b"not an epub").unwrap();

    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.motion = false;
    app.library_dir = Some(dir.path().to_owned());
    app.shelf = Some(view::Shelf::default());
    attach_worker(&mut app);
    assert!(app.library.as_ref().unwrap().flush());

    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(520., 420., 1.).unwrap();
    let now = Instant::now();
    ctx.input.time = Some(now);
    ctx.frame(&mut surface, &mut app);

    let import = bounds(&ctx, "导入书籍").expect("import button");
    assert!(bounds(&ctx, "打开 EPUB").is_none());
    assert!(bounds(&ctx, "试读样本").is_none());
    assert!(bounds(&ctx, "切换阅读主题").is_none());

    ctx.input.pointer = Some((
        ((import.x0 + import.x1) * 0.5) as f32,
        ((import.y0 + import.y1) * 0.5) as f32,
    ));
    ctx.frame(&mut surface, &mut app);
    ctx.input.time = Some(now + Duration::from_secs(1));
    ctx.frame(&mut surface, &mut app);
    assert!(
        !ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.role() == Role::Tooltip)
    );

    click_control(&mut ctx, "导入书籍");
    let (id, dialog) = ctx.frame(&mut surface, &mut app).file_dialog.unwrap();
    assert_eq!(dialog.kind, FileDialogKind::OpenFiles);
    ctx.input.file_dialog = Some((id, vec![broken]));
    ctx.frame(&mut surface, &mut app);
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);
    assert!(app.shelf.is_some());
    assert!(bounds(&ctx, "海边手记").is_none());
    assert!(
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.role() == Role::Status
                && node.label() == Some("无法导入这本书，请检查文件位置或格式"))
    );

    click_control(&mut ctx, "导入书籍");
    let (id, _) = ctx.frame(&mut surface, &mut app).file_dialog.unwrap();
    ctx.input.file_dialog = Some((id, vec![path]));
    ctx.frame(&mut surface, &mut app);
    assert!(app.shelf.is_some());
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);
    assert!(app.shelf.is_some());
    assert!(bounds(&ctx, "海边手记").is_some());
}

#[test]
fn compact_shelf_supports_sort_import_and_focused_card_removal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_library_book(&path);
    let mut app = open_with_library(&path);
    app.settings.motion = false;
    app.show_shelf();
    assert!(app.library.as_ref().unwrap().flush());

    let mut ctx = cpui::Context::new(Theme::light());
    ctx.set_zoom(1.5);
    let mut surface = cpui::Offscreen::new(520., 420., 1.).unwrap();
    ctx.frame(&mut surface, &mut app);
    let search = bounds(&ctx, "搜索书架").unwrap();
    let gear = bounds(&ctx, "设置").unwrap();
    assert!(search.x1 + 10. <= gear.x0);
    assert!(search.x1 - search.x0 >= 85.);
    click_control(&mut ctx, "书架排序");
    ctx.frame(&mut surface, &mut app);
    click_control(&mut ctx, "按书名");
    ctx.frame(&mut surface, &mut app);
    click_control(&mut ctx, "导入书籍");
    let (id, dialog) = ctx.frame(&mut surface, &mut app).file_dialog.unwrap();
    assert_eq!(dialog.kind, cpui::FileDialogKind::OpenFiles);
    ctx.input.file_dialog = Some((id, vec![]));
    ctx.input.shortcuts.push(cpui::Shortcut::command('k'));
    ctx.frame(&mut surface, &mut app);
    ctx.input.keys.push(Key::Delete);
    ctx.frame(&mut surface, &mut app);
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);

    let tree = ctx.accessibility();
    let (card, _) = tree
        .nodes
        .iter()
        .find(|(_, node)| node.label() == Some("海边手记"))
        .unwrap();
    for _ in 0..tree.nodes.len() {
        ctx.input.keys.push(Key::Tab);
        ctx.frame(&mut surface, &mut app);
        if ctx.accessibility().focus == *card {
            break;
        }
    }
    assert_eq!(ctx.accessibility().focus, *card);
    ctx.input.keys.push(Key::Delete);
    ctx.frame(&mut surface, &mut app);
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);
    assert!(bounds(&ctx, "海边手记").is_none());
    assert!(app.shelf.is_some());
    assert!(path.exists());
}

#[test]
fn shelf_opens_filters_and_removes_without_deleting_the_epub() {
    use cpui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_library_book(&path);
    let mut app = open_with_library(&path);
    app.settings.motion = false;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(532., 418., 1.).unwrap();
    let mut now = Instant::now();
    ctx.input.time = Some(now);
    ctx.frame(&mut surface, &mut app);
    app.turn_page(1);
    let turn = request(&mut app);
    click_control(&mut ctx, "返回书架");
    ctx.frame(&mut surface, &mut app);
    assert!(app.library.as_ref().unwrap().flush());
    // Finish the turn after the shelf's initial snapshot was taken.
    let fraction = (turn.page_index + 1) as f64 / turn.page_count as f64;
    let progress = app.active_entry().progress(turn.spine_index, fraction);
    app.apply_result(turn);
    assert!(app.page_bitmap.is_none());
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);
    assert!(app.library.as_ref().unwrap().flush());
    let db = sepia_storage::Library::open(dir.path()).unwrap();
    let books = db.shelf().unwrap();
    assert_eq!(books[0].progress, Some(progress / 100.0));
    let thumbnail = db.thumbnail(books[0].id).unwrap().unwrap();
    assert_eq!((thumbnail.width, thumbnail.height), (180, 256));
    assert_eq!(thumbnail.rgba.len(), 180 * 256 * 4);

    assert!(bounds(&ctx, "试读样本").is_none());
    assert!(bounds(&ctx, "切换阅读主题").is_none());
    assert!(bounds(&ctx, "打开 EPUB").is_none());
    for zoom in [1.5, 1.0] {
        ctx.set_zoom(zoom);
        ctx.frame(&mut surface, &mut app);
        for label in ["导入书籍", "书架排序"] {
            let rect = bounds(&ctx, label).unwrap_or_else(|| panic!("missing {label}"));
            if zoom == 1.5 {
                assert_eq!(rect.width(), rect.height());
            }
            ctx.input.pointer = Some((
                ((rect.x0 + rect.x1) * 0.5) as f32,
                ((rect.y0 + rect.y1) * 0.5) as f32,
            ));
            ctx.frame(&mut surface, &mut app);
            now += Duration::from_secs(1);
            ctx.input.time = Some(now);
            ctx.frame(&mut surface, &mut app);
            assert!(
                !ctx.accessibility()
                    .nodes
                    .iter()
                    .any(|(_, node)| node.role() == Role::Tooltip),
                "{label} should not show a tooltip"
            );
        }
        ctx.input.pointer = None;
    }

    ctx.input.shortcuts.push(cpui::Shortcut::command('k'));
    ctx.frame(&mut surface, &mut app);
    let tree = ctx.accessibility();
    let (id, _) = tree
        .nodes
        .iter()
        .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some("搜索书架"))
        .unwrap();
    assert_eq!(tree.focus, *id);
    let percent = format!("{progress:.0}%");
    assert!(
        tree.nodes
            .iter()
            .any(|(_, node)| node.value() == Some(&percent))
    );
    let id = *id;
    for (text, shown) in [("无匹配", false), ("小溪", true), ("海边", true)] {
        assert!(ctx.accessibility_action(ActionRequest {
            action: Action::SetValue,
            target_tree: TreeId::ROOT,
            target_node: id,
            data: Some(ActionData::Value(text.into()))
        }));
        ctx.frame(&mut surface, &mut app);
        assert_eq!(bounds(&ctx, "海边手记").is_some(), shown);
    }
    // The previous page may still have a cached bitmap in a different theme.
    open_settings(&mut ctx, &mut surface, &mut app);
    click_control(&mut ctx, "纸白");
    ctx.frame(&mut surface, &mut app);
    assert_eq!(
        ctx.theme().surface,
        view::reader_theme(ThemeKind::Day, false).surface
    );
    ctx.input.keys.push(Key::Escape);
    ctx.frame(&mut surface, &mut app);
    ctx.frame(&mut surface, &mut app);
    let tree = ctx.accessibility();
    assert!(
        tree.nodes
            .iter()
            .any(|(_, node)| node.label() == Some("搜索书架") && node.value() == Some("海边"))
    );
    click_control(&mut ctx, "海边手记");
    ctx.frame(&mut surface, &mut app);
    complete_open(&mut app);
    assert!(app.shelf.is_none());
    app.show_shelf();
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);
    assert!(bounds(&ctx, "从书架移除").is_none());

    // Hovering a book card must not show a top-right menu button; removal uses the context menu.
    let card = bounds(&ctx, "海边手记").unwrap();
    ctx.input.pointer = Some((
        ((card.x0 + card.x1) * 0.5) as f32,
        ((card.y0 + card.y1) * 0.5) as f32,
    ));
    ctx.frame(&mut surface, &mut app);
    assert!(bounds(&ctx, "更多操作").is_none());
    ctx.input.secondary = true;
    ctx.frame(&mut surface, &mut app);
    ctx.input.secondary = false;
    assert!(app.shelf.is_some());
    click_control(&mut ctx, "从书架移除");
    ctx.frame(&mut surface, &mut app);
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);
    assert!(ctx.accessibility().nodes.iter().any(|(_, node)| {
        node.role() == Role::Status
            && node.label() == Some("已从书架移除")
            && node.description().is_none()
    }));
    assert!(bounds(&ctx, "导入书籍").is_some());
    assert!(bounds(&ctx, "试读样本").is_none());
    assert!(db.shelf().unwrap().is_empty());
    assert!(db.position(books[0].id).unwrap().is_some());
    assert!(EpubBook::open(&path).is_ok());

    // Dropping the same removed book back shows it on the shelf instead of opening it immediately.
    ctx.input.dropped.push(path);
    ctx.frame(&mut surface, &mut app);
    assert!(app.shelf.is_some());
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);
    assert!(app.shelf.is_some());
    assert!(bounds(&ctx, "海边手记").is_some());
    assert!(
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.value() == Some(&percent))
    );
    click_control(&mut ctx, "海边手记");
    ctx.frame(&mut surface, &mut app);
    complete_open(&mut app);
    assert!(app.shelf.is_none());
    assert_eq!(app.active_entry().book.metadata().title, "海边手记");
}

#[test]
fn reader_toolbar_icons_share_size_spacing_and_ink_at_fractional_dpi() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_library_book(&path);
    let mut app = open_with_library(&path);
    let mut ctx = cpui::Context::new(Theme::light());
    let scale = 1.25;
    let mut surface = cpui::Offscreen::new(800., 520., scale).unwrap();
    ctx.frame(&mut surface, &mut app);

    let buttons = ["目录", "返回书架", "搜索本书", "书签"].map(|name| bounds(&ctx, name).unwrap());
    let step = buttons[1].x0 - buttons[0].x0;
    let image = surface.snapshot();
    let px = |v: f64| (v * f64::from(scale)).round() as usize;
    // Sample the solid strokes, ignoring antialiased edges on warm paper.
    let ink = |rect: cpui::accesskit::Rect| {
        image
            .pixels
            .chunks_exact(image.width as usize)
            .take(px(rect.y1))
            .skip(px(rect.y0))
            .flat_map(|row| &row[px(rect.x0)..px(rect.x1)])
            .min()
            .copied()
            .unwrap()
    };
    for pair in buttons.windows(2) {
        let (left, right) = (pair[0], pair[1]);
        assert_eq!((right.y0, right.y1), (left.y0, left.y1));
        assert_eq!(right.x0 - left.x0, step);
        assert_eq!(right.x1 - left.x1, step);
        assert_eq!(ink(right), ink(left));
    }
}

#[test]
fn bookmark_drawer_survives_reflow_jump_and_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    write_library_book(&path);
    let mut app = open_with_library(&path);
    app.settings.motion = false;
    app.turn_page(1);
    render(&mut app);
    app.turn_page(1);
    render(&mut app);

    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(532., 424., 1.).unwrap();
    ctx.frame(&mut surface, &mut app);
    if app.session.page_count == 0 {
        app.apply_result(receive_page(&app));
    }
    let saved = app.session.current_anchor.clone();
    click_control(&mut ctx, "书签");
    ctx.frame(&mut surface, &mut app);
    ctx.frame(&mut surface, &mut app);
    click_control(&mut ctx, "添加书签");
    ctx.frame(&mut surface, &mut app);
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);
    assert!(bounds(&ctx, "删除书签").is_some());
    let title = app.chapter_title.clone();
    app.adjust_font_size(4.);
    app.set_mode(ReadingMode::Spread);
    let mut surface = cpui::Offscreen::new(972., 692., 1.).unwrap();
    app.jump_to_chapter(0, None, PageTarget::START);
    ctx.frame(&mut surface, &mut app);
    app.apply_result(receive_page(&app));
    assert_eq!(app.session.spine_index, 0);
    ctx.frame(&mut surface, &mut app);
    click_control(&mut ctx, &title);
    ctx.frame(&mut surface, &mut app);
    assert_eq!(app.session.spine_index, 1);
    assert!(matches!(&app.session.pending_target,PageTarget::Anchor{anchor,..} if *anchor==saved));
    app.apply_result(receive_page(&app));
    assert_eq!(app.session.current_anchor, saved);
    app.show_toc = true;
    ctx.frame(&mut surface, &mut app);
    click_control(&mut ctx, "删除书签");
    let before = app.session.current_anchor.clone();
    ctx.frame(&mut surface, &mut app);
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);
    assert!(bounds(&ctx, "删除书签").is_none());
    assert_eq!(app.session.current_anchor, before);
}

fn tool_reader(path: &Path) -> (SepiaApp, cpui::Context, cpui::Offscreen) {
    let opf = r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
        <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>潮汐</dc:title></metadata>
        <manifest>
        <item id="first" href="first.xhtml" media-type="application/xhtml+xml"/>
        <item id="second" href="second.xhtml" media-type="application/xhtml+xml"/>
        <item id="notes" href="notes.xhtml" media-type="application/xhtml+xml"/>
        </manifest><spine><itemref idref="first"/><itemref idref="second"/></spine></package>"#;
    let first = r##"<html xmlns:epub="http://www.idpf.org/2007/ops"><body>
        <p>山海之间<a epub:type="noteref" href="#here">注解</a>，风景如画<a href="notes.xhtml#there">[2]</a>。</p>
        <aside id="here" epub:type="footnote"><p>章内的注释。</p></aside></body></html>"##;
    let second =
        "<html><body><p>İstanbul 的海<strong>Ab</strong><em>C</em>风吹来了。</p></body></html>";
    let notes = r##"<html><body><p>无关</p><aside id="there"><p>独立文件的注释。</p><p>第二段。</p><a role="doc-backlink" href="first.xhtml">返回</a></aside></body></html>"##;
    epub::write_archive(
        std::fs::File::create(path).unwrap(),
        &[
            ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/first.xhtml", first.as_bytes()),
            ("OEBPS/second.xhtml", second.as_bytes()),
            ("OEBPS/notes.xhtml", notes.as_bytes()),
        ],
    )
    .unwrap();
    let mut app = SepiaApp::from_epub_path(path, None).unwrap();
    app.settings.motion = false;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(820., 500., 1.).unwrap();
    ctx.frame(&mut surface, &mut app);
    attach_worker(&mut app);
    render(&mut app);
    ctx.frame(&mut surface, &mut app);
    (app, ctx, surface)
}

fn click_note(
    app: &mut SepiaApp,
    ctx: &mut cpui::Context,
    surface: &mut cpui::Offscreen,
    i: usize,
) {
    let area = bounds(ctx, "Sepia reading page").unwrap();
    let rect = app.regions.notes[i].0;
    ctx.input.pointer = Some((
        area.x0 as f32 + rect.x + rect.w / 2.,
        area.y0 as f32 + rect.y + rect.h / 2.,
    ));
    ctx.frame(surface, app);
    ctx.input.down = true;
    ctx.input.pressed = true;
    ctx.frame(surface, app);
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.frame(surface, app);
    assert!(app.note.is_some());
}

#[test]
fn footnotes_open_internal_and_non_spine_targets_and_cancel_on_escape() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, mut ctx, mut surface) = tool_reader(&dir.path().join("notes.epub"));
    let before = app.session.current_anchor.clone();
    let revision = app.page_revision;
    assert_eq!(app.regions.notes.len(), 2);
    for (i, text) in ["章内的注释。", "独立文件的注释。 第二段。"]
        .into_iter()
        .enumerate()
    {
        click_note(&mut app, &mut ctx, &mut surface, i);
        let (send, rx) = crossbeam_channel::bounded(1);
        app.scheduler.interactive(move || send.send(()).unwrap());
        rx.recv_timeout(TIMEOUT).unwrap();
        ctx.frame(&mut surface, &mut app);
        assert_eq!(app.note.as_ref().unwrap().text, text);
        click_control(&mut ctx, "返回正文");
        ctx.frame(&mut surface, &mut app);
        ctx.frame(&mut surface, &mut app);
        assert!(app.note.is_none());
        assert_eq!(app.session.current_anchor, before);
        assert_eq!(app.page_revision, revision);
    }
    let (release, block) = crossbeam_channel::bounded(1);
    app.scheduler.interactive(move || {
        let _ = block.recv_timeout(TIMEOUT);
    });
    click_note(&mut app, &mut ctx, &mut surface, 0);
    ctx.input.keys.push(Key::Escape);
    ctx.frame(&mut surface, &mut app);
    release.send(()).unwrap();
    ctx.frame(&mut surface, &mut app);
    assert!(app.note.is_none());
    assert_eq!(app.session.current_anchor, before);
    assert_eq!(app.page_revision, revision);
}

#[test]
fn find_cancels_older_queries_jumps_and_highlights_only_the_matching_text() {
    use cpui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};
    let dir = tempfile::tempdir().unwrap();
    let (mut app, mut ctx, mut surface) = tool_reader(&dir.path().join("find.epub"));
    let (wake, rx) = unbounded();
    ctx.set_waker(Waker::new(move || {
        let _ = wake.send(());
    }));
    let (release, blocked) = crossbeam_channel::bounded(1);
    app.scheduler.interactive(move || {
        let _ = blocked.recv_timeout(TIMEOUT);
    });
    ctx.input.shortcuts.push(cpui::Shortcut::command('f'));
    ctx.frame(&mut surface, &mut app);
    for query in ["山海", "海abc风"] {
        let tree = ctx.accessibility();
        let (id, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some("搜索本书"))
            .unwrap();
        assert!(ctx.accessibility_action(ActionRequest {
            action: Action::SetValue,
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: Some(ActionData::Value(query.into()))
        }));
        ctx.frame(&mut surface, &mut app);
    }
    release.send(()).unwrap();
    while app.search.as_ref().unwrap().matches.is_empty() {
        rx.recv_timeout(TIMEOUT).unwrap();
        ctx.frame(&mut surface, &mut app);
    }
    let hits = &app.search.as_ref().unwrap().matches;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].selection.spine, 1);
    click_control(&mut ctx, "定位第 1 处");
    ctx.frame(&mut surface, &mut app);
    app.apply_result(receive_page(&app));
    assert_eq!(app.session.spine_index, 1);
    assert_eq!(
        app.session.current_anchor.byte_offset,
        "İstanbul 的".len() as u32
    );
    for mode in [
        ReadingMode::Single,
        ReadingMode::Spread,
        ReadingMode::Scroll,
    ] {
        if mode != app.settings.mode {
            app.set_mode(mode);
            render(&mut app);
        }
        ctx.frame(&mut surface, &mut app);
        assert_eq!(app.regions.highlights.len(), 1);
        let r = app.regions.highlights[0];
        assert!(r.x > 100. && r.w > 40. && r.w < 120. && r.h > 10.);
    }
    let marked = surface.snapshot().pixels.to_vec();
    let revision = app.page_revision;
    ctx.input.keys.push(Key::Escape);
    ctx.frame(&mut surface, &mut app);
    let changed = marked
        .iter()
        .zip(surface.snapshot().pixels.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(changed > 100 && changed < 6000, "{changed} changed pixels");
    assert_eq!(app.page_revision, revision);
}

#[test]
fn cache_budgets_stay_within_88_mib_during_4k_flips_and_zoom() {
    use sepia_layout::DEFAULT_LAYOUT_CACHE_BYTES;
    use sepia_render::{
        DEFAULT_GLYPH_CACHE_BYTES, DEFAULT_IMAGE_CACHE_BYTES, DEFAULT_PAGE_CACHE_BYTES,
    };

    let (mut app, _wakes) = reader((3840, 2160));
    app.set_viewport((3840, 2160), 2.0);
    render(&mut app);

    // Rapid 4K page turns: page cache must stay <= 32 MiB and prefetch must not evict visible.
    for _ in 0..4 {
        if app.session.page_index + 1 < app.session.page_count {
            app.turn_page(1);
            render(&mut app);
        }
        let s = app.last_stats;
        let layout = app.last_layout_cache_bytes;
        let search = app
            .search
            .as_ref()
            .map_or(0, crate::search::Search::approx_bytes);
        assert!(s.glyph_bytes <= DEFAULT_GLYPH_CACHE_BYTES);
        assert!(s.page_bytes <= DEFAULT_PAGE_CACHE_BYTES);
        assert!(s.image_bytes <= DEFAULT_IMAGE_CACHE_BYTES);
        assert!(layout <= DEFAULT_LAYOUT_CACHE_BYTES);
        assert!(search <= crate::search::DEFAULT_SEARCH_CACHE_BYTES);
        let total = s.glyph_bytes + s.page_bytes + s.image_bytes + layout + search;
        assert!(
            total <= 88 * 1024 * 1024,
            "total cache exceeded 88 MiB: {total}"
        );
        assert_eq!(s.page_evictions_visible, 0);
    }

    // Zoom / DPI transitions drop stale page generations immediately.
    for (w, h, scale) in [(1920, 1080, 1.25), (2560, 1440, 1.5), (1280, 720, 1.0)] {
        app.set_viewport((w, h), scale);
        render(&mut app);
        assert!(app.last_stats.page_bytes <= DEFAULT_PAGE_CACHE_BYTES);
        assert!(app.last_layout_cache_bytes <= DEFAULT_LAYOUT_CACHE_BYTES);
    }
}

#[test]
fn chinese_path_drag_drop_hover_and_non_epub_feedback() {
    use cpui::accesskit::Role;

    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("中文书库（测试）");
    std::fs::create_dir_all(&nested).unwrap();
    let book_path = nested.join("红楼梦·第一卷.epub");
    let txt_path = nested.join("说明文档.txt");
    write_library_book(&book_path);
    std::fs::write(&txt_path, "plain text").unwrap();

    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.motion = false;
    app.library_dir = Some(dir.path().to_owned());
    app.shelf = Some(view::Shelf::default());
    attach_worker(&mut app);
    assert!(app.library.as_ref().unwrap().flush());

    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(900., 620., 1.25).unwrap();
    ctx.frame(&mut surface, &mut app);

    // Drag hover displays shelf drop hint.
    ctx.input.file_hover = true;
    ctx.frame(&mut surface, &mut app);
    assert!(
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.value() == Some("松开以导入 EPUB 到书架"))
    );
    ctx.input.file_hover = false;

    // Dropping a non-EPUB shows warning toast instead of silently failing.
    ctx.input.dropped.push(txt_path.clone());
    ctx.frame(&mut surface, &mut app);
    ctx.frame(&mut surface, &mut app);
    assert!(
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.role() == Role::Status
                && node.label() == Some("仅支持打开或导入 EPUB 文件"))
    );

    // Dropping a Chinese-path EPUB onto the shelf imports it cleanly.
    ctx.input.dropped.push(book_path.clone());
    ctx.frame(&mut surface, &mut app);
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);
    assert!(bounds(&ctx, "海边手记").is_some());

    // Open the book, then drag hover displays reader drop hint and dropping reopens cleanly.
    click_control(&mut ctx, "海边手记");
    ctx.frame(&mut surface, &mut app);
    complete_open(&mut app);
    assert!(app.shelf.is_none());
    ctx.input.file_hover = true;
    ctx.frame(&mut surface, &mut app);
    assert!(
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.value() == Some("松开以打开 EPUB"))
    );
    ctx.input.file_hover = false;

    let second_path = nested.join("第二卷·副本.epub");
    std::fs::copy(&book_path, &second_path).unwrap();
    ctx.input.dropped.push(second_path.clone());
    ctx.frame(&mut surface, &mut app);
    complete_open(&mut app);
    assert!(app.shelf.is_none());
    assert_eq!(
        app.active_entry().book_key,
        Some(book_key_for_path(&second_path))
    );
}

#[test]
fn keyboard_navigation_supports_shift_space_arrows_page_keys_and_font_shortcuts() {
    use cpui::Shortcut;

    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.settings.motion = false;
    app.switch_sample(3);
    let _wakes = attach_worker(&mut app);
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(540., 440., 1.0).unwrap();

    let settle = |ctx: &mut cpui::Context, surface: &mut cpui::Offscreen, app: &mut SepiaApp| {
        let before = app
            .session
            .latest_request
            .load(std::sync::atomic::Ordering::Relaxed);
        ctx.frame(surface, app);
        if app.session.dirty {
            ctx.frame(surface, app);
        }
        if app
            .session
            .latest_request
            .load(std::sync::atomic::Ordering::Relaxed)
            > before
        {
            let result = receive_page(app);
            app.apply_result(result);
            ctx.frame(surface, app);
        }
    };
    settle(&mut ctx, &mut surface, &mut app);
    assert_eq!(app.session.page_index, 0);
    assert!(app.session.page_count >= 4);

    // Forward keys: Right, PageDown, Down, Space.
    for (expected, key) in [
        (1, Key::Right),
        (2, Key::PageDown),
        (3, Key::Down),
        (4, Key::Space),
    ] {
        ctx.input.keys.push(key);
        settle(&mut ctx, &mut surface, &mut app);
        assert_eq!(app.session.page_index, expected, "after {key:?}");
    }

    // Backward keys: Shift+Space, Up, PageUp, Left.
    ctx.input.shortcuts.push(Shortcut::new(Key::Space).shift());
    ctx.input.keys.push(Key::Space);
    settle(&mut ctx, &mut surface, &mut app);
    assert_eq!(app.session.page_index, 3, "after Shift+Space");

    for (expected, key) in [(2, Key::Up), (1, Key::PageUp), (0, Key::Left)] {
        ctx.input.keys.push(key);
        settle(&mut ctx, &mut surface, &mut app);
        assert_eq!(app.session.page_index, expected, "after {key:?}");
    }

    // Font size shortcuts: Ctrl+=, Ctrl+-, Ctrl+0.
    let base_font = app.settings.typography.font_size;
    ctx.input.shortcuts.push(Shortcut::command('='));
    settle(&mut ctx, &mut surface, &mut app);
    assert_eq!(app.settings.typography.font_size, base_font + 1.0);
    ctx.input.shortcuts.push(Shortcut::command('='));
    settle(&mut ctx, &mut surface, &mut app);
    assert_eq!(app.settings.typography.font_size, base_font + 2.0);
    ctx.input.shortcuts.push(Shortcut::command('-'));
    settle(&mut ctx, &mut surface, &mut app);
    assert_eq!(app.settings.typography.font_size, base_font + 1.0);
    ctx.input.shortcuts.push(Shortcut::command('0'));
    settle(&mut ctx, &mut surface, &mut app);
    assert_eq!(app.settings.typography.font_size, base_font);
}

#[test]
fn multi_monitor_dpi_switch_and_side_by_side_widths_preserve_anchor_and_scroll() {
    let dir = tempfile::tempdir().unwrap();
    let win_state = dir.path().join("window_state.toml");
    let (mut app, _wakes) = reader((1200, 800));
    app.windows.load(win_state.clone()).unwrap();
    app.set_mode(ReadingMode::Spread);
    render(&mut app);
    app.turn_page(1);
    render(&mut app);
    let anchor = app.session.current_anchor.clone();
    assert!(anchor.byte_offset > 0);

    // Simulate side-by-side Windows Snap (narrow half-screen) and multi-monitor DPI switches.
    for (w, h, scale, expected_mode) in [
        (560, 800, 1.0, ReadingMode::Single),
        (1440, 1080, 1.5, ReadingMode::Spread),
        (1920, 1200, 2.0, ReadingMode::Spread),
        (1125, 900, 1.25, ReadingMode::Spread),
    ] {
        app.set_viewport((w, h), scale);
        render(&mut app);
        assert_eq!(app.session.current_anchor, anchor);
        assert_eq!(app.settings.mode.effective(w, scale), expected_mode);
        let bmp = app.page_bitmap.as_ref().unwrap();
        assert_eq!(bmp.size(), (w, h));
    }

    // Continuous scroll sub-line offset scales cleanly when dragging across 100% <-> 200% monitors.
    app.set_mode(ReadingMode::Scroll);
    app.set_viewport((900, 600), 1.0);
    render(&mut app);
    app.scroll_by(17.0);
    render(&mut app);
    let scroll_anchor = app.session.current_anchor.clone();
    let delta_1x = app.session.scroll_anchor_delta();
    app.set_viewport((1800, 1200), 2.0);
    assert_eq!(app.session.scroll_anchor_delta(), delta_1x * 2);
    render(&mut app);
    assert_eq!(app.session.current_anchor, scroll_anchor);

    // Collapsed/minimized client rect (0x0 on Windows WS_MINIMIZE) must not overwrite window_state.
    let mut ctx = cpui::Context::new(Theme::light());
    let mut normal = cpui::Offscreen::new(960., 700., 1.0).unwrap();
    ctx.frame(&mut normal, &mut app);
    app.windows.save().unwrap();
    let saved_normal = std::fs::read_to_string(&win_state).unwrap();
    let mut tiny = cpui::Offscreen::new(1., 1., 1.0).unwrap();
    ctx.frame(&mut tiny, &mut app);
    app.windows.save().unwrap();
    assert_eq!(std::fs::read_to_string(&win_state).unwrap(), saved_normal);
}

#[test]
fn same_book_dual_window_exit_order_preserves_latest_progress() {
    let dir = tempfile::tempdir().unwrap();
    let book_dir = dir.path().join("中文书架");
    std::fs::create_dir_all(&book_dir).unwrap();
    let book_path = book_dir.join("同书双开测试.epub");
    let long = "<p>海风吹过灯塔与长堤，夜色渐深。</p>".repeat(80);
    let ch1 = format!(
        r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>第一章</h1>{long}</body></html>"#
    );
    let ch2 = format!(
        r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>第二章</h1>{long}</body></html>"#
    );
    let opf = r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
        <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
            <dc:title>同书双开测试</dc:title>
        </metadata>
        <manifest>
            <item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/>
            <item id="c2" href="c2.xhtml" media-type="application/xhtml+xml"/>
        </manifest>
        <spine><itemref idref="c1"/><itemref idref="c2"/></spine>
    </package>"#;
    epub::write_archive(
        std::fs::File::create(&book_path).unwrap(),
        &[
            ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/c1.xhtml", ch1.as_bytes()),
            ("OEBPS/c2.xhtml", ch2.as_bytes()),
        ],
    )
    .unwrap();

    let open_window = |lib_dir: &Path, path: &Path| {
        let mut app = SepiaApp::from_epub_path(path, None).unwrap();
        app.library_dir = Some(lib_dir.to_owned());
        let _wakes = attach_worker(&mut app);
        assert!(app.library.as_ref().unwrap().flush());
        app.poll_library();
        app.set_viewport((720, 540), 1.0);
        render(&mut app);
        app
    };

    // Case 1: Window A turns early, Window B turns later and closes FIRST;
    // Window A then resizes, switches theme, and closes SECOND -> B's newer progress MUST win.
    let mut win_a = open_window(dir.path(), &book_path);
    win_a.turn_page(1);
    render(&mut win_a);
    assert!(win_a.library.as_ref().unwrap().flush());
    let anchor_a = win_a.session.current_anchor.clone();

    std::thread::sleep(Duration::from_millis(2));
    let mut win_b = open_window(dir.path(), &book_path);
    assert_eq!(win_b.session.current_anchor, anchor_a);
    win_b.jump_to_chapter(1, None, PageTarget::START);
    render(&mut win_b);
    win_b.turn_page(1);
    render(&mut win_b);
    assert!(win_b.library.as_ref().unwrap().flush());
    let anchor_b = win_b.session.current_anchor.clone();
    assert_ne!(anchor_b, anchor_a);

    // B closes first, then A performs non-reading actions and closes second.
    drop(win_b);
    win_a.set_theme(ThemeKind::Night);
    render(&mut win_a);
    win_a.set_viewport((900, 620), 1.5);
    render(&mut win_a);
    drop(win_a);

    let verify_1 = open_window(dir.path(), &book_path);
    assert_eq!(verify_1.session.current_anchor, anchor_b);
    drop(verify_1);

    // Case 2: Re-open A & B; B advances further, A closes FIRST, B closes SECOND -> B's progress wins.
    let mut win_a2 = open_window(dir.path(), &book_path);
    let mut win_b2 = open_window(dir.path(), &book_path);
    std::thread::sleep(Duration::from_millis(2));
    win_b2.turn_page(1);
    render(&mut win_b2);
    assert!(win_b2.library.as_ref().unwrap().flush());
    let anchor_b2 = win_b2.session.current_anchor.clone();
    assert_ne!(anchor_b2, anchor_b);
    win_a2.set_theme(ThemeKind::Day);
    render(&mut win_a2);
    drop(win_a2);
    drop(win_b2);

    let verify_2 = open_window(dir.path(), &book_path);
    assert_eq!(verify_2.session.current_anchor, anchor_b2);
}

#[test]
fn subpixel_mode_change_only_repaints_without_relayout() {
    let (mut app, _wakes) = reader((900, 620));
    assert_eq!(app.settings.subpixel_mode, SubpixelMode::Grayscale);
    render(&mut app);
    let anchor = app.session.current_anchor.clone();
    let prev = app.session.gens;

    for mode in [
        SubpixelMode::LcdRgb,
        SubpixelMode::LcdBgr,
        SubpixelMode::Grayscale,
    ] {
        app.set_subpixel_mode(mode);
        let result = request(&mut app);
        app.apply_result(result);
        assert_eq!(app.session.current_anchor, anchor);
        assert_eq!(app.session.gens.layout, prev.layout);
        assert!(app.last_layout_reused);
        assert_eq!(app.last_layout_us, 0);
    }
    assert_eq!(app.session.gens.paint, prev.paint + 3);
}

#[test]
fn subpixel_mode_change_invalidates_scroll_framebuffer_immediately() {
    let (mut app, _wakes) = reader((900, 620));
    app.set_theme(ThemeKind::Day);
    app.set_mode(ReadingMode::Scroll);
    render(&mut app);

    app.scroll_by(40.0);
    let gray = request(&mut app);
    let offset_before = gray.scroll.unwrap().offset;
    assert!(offset_before > 0);
    let gray_rgba = gray.rgba();
    app.apply_result(gray);

    app.set_subpixel_mode(SubpixelMode::LcdRgb);
    let rgb = request(&mut app);
    assert!(rgb.layout_reused);
    assert!(!rgb.from_cache);
    assert_eq!(rgb.scroll.unwrap().offset, offset_before);
    assert!(rgb.rgba() != gray_rgba);
    let rgb_rgba = rgb.rgba();
    app.apply_result(rgb);

    // Subsequent scrolling reuses the refreshed LCD RGB framebuffer instead of stale Grayscale rows.
    app.scroll_by(16.0);
    let scrolled_rgb = request(&mut app);
    let offset_after = scrolled_rgb.scroll.unwrap().offset;
    assert!(offset_after > offset_before);
    let scrolled_rgb_rgba = scrolled_rgb.rgba();
    app.apply_result(scrolled_rgb);

    app.set_subpixel_mode(SubpixelMode::LcdBgr);
    let bgr = request(&mut app);
    assert!(bgr.layout_reused);
    assert_eq!(bgr.scroll.unwrap().offset, offset_after);
    assert!(bgr.rgba() != scrolled_rgb_rgba);
    app.apply_result(bgr);

    app.set_subpixel_mode(SubpixelMode::LcdRgb);
    let fresh_rgb = request(&mut app);
    assert_eq!(fresh_rgb.scroll.unwrap().offset, offset_after);
    assert!(fresh_rgb.rgba() == scrolled_rgb_rgba);
    app.apply_result(fresh_rgb);

    app.set_subpixel_mode(SubpixelMode::Grayscale);
    let back_gray = request(&mut app);
    assert_eq!(back_gray.scroll.unwrap().offset, offset_after);
    assert!(back_gray.rgba() != scrolled_rgb_rgba);
    app.apply_result(back_gray);

    app.scroll_by(-16.0);
    let back_origin = request(&mut app);
    assert_eq!(back_origin.scroll.unwrap().offset, offset_before);
    assert!(back_origin.rgba() == gray_rgba);
    assert!(back_origin.rgba() != rgb_rgba);
}

fn write_titled_library_book(path: &Path, title: &str, author: &str, color: [u8; 4]) {
    let cover = images::make_png(360, 512, color).unwrap();
    let opf = format!(
        r#"<package version="3.0" xmlns="http://www.idpf.org/opf">
        <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{title}</dc:title><dc:creator>{author}</dc:creator></metadata>
        <manifest>
            <item id="cover" href="cover.png" media-type="image/png" properties="cover-image"/>
            <item id="a" href="a.xhtml" media-type="application/xhtml+xml"/>
        </manifest>
        <spine><itemref idref="a"/></spine>
    </package>"#
    );
    let body = format!("<html><body><p>{title}</p></body></html>");
    epub::write_archive(
        std::fs::File::create(path).unwrap(),
        &[
            ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/cover.png", &cover),
            ("OEBPS/a.xhtml", body.as_bytes()),
        ],
    )
    .unwrap();
}

#[test]
fn shelf_cards_reserve_title_height_and_preserve_covers_on_return() {
    let dir = tempfile::tempdir().unwrap();
    let short_path = dir.path().join("short.epub");
    let long_path = dir.path().join("long.epub");
    write_titled_library_book(&short_path, "西遊記", "吴承恩", [24, 64, 88, 255]);
    write_titled_library_book(
        &long_path,
        "白月光影后总对我图谋不轨的长标题测试",
        "测试作者",
        [88, 48, 32, 255],
    );

    let mut app = open_with_library(&short_path);
    app.settings.motion = false;
    let import = app.library.as_ref().unwrap().import(vec![long_path]);
    assert!(app.library.as_ref().unwrap().flush());
    let _ = import.recv_timeout(TIMEOUT).unwrap();

    app.show_shelf();
    assert!(app.library.as_ref().unwrap().flush());
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(960., 700., 1.).unwrap();
    // Frame 1 populates books and queues cover loads; flush + Frame 2 adopts cached covers.
    ctx.frame(&mut surface, &mut app);
    assert!(app.library.as_ref().unwrap().flush());
    ctx.frame(&mut surface, &mut app);

    let shelf = app.shelf.as_ref().unwrap();
    assert_eq!(shelf.cached_cover_count(), 2);
    assert_eq!(shelf.pending_cover_count(), 0);

    // Single-line and two-line titles must keep card heights and author baselines aligned.
    let short_card = bounds(&ctx, "西遊記").unwrap();
    let long_card = bounds(&ctx, "白月光影后总对我图谋不轨的长标题测试").unwrap();
    assert!((short_card.y0 - long_card.y0).abs() < 0.5);
    assert!((short_card.y1 - long_card.y1).abs() < 0.5);
    let author_y = |name: &str| {
        ctx.accessibility()
            .nodes
            .iter()
            .find(|(_, node)| node.value() == Some(name))
            .and_then(|(_, node)| node.bounds())
            .unwrap()
            .y0
    };
    assert!((author_y("吴承恩") - author_y("测试作者")).abs() < 0.5);

    // Opening a book and returning to the shelf must reuse cached covers without re-fetching.
    click_control(&mut ctx, "西遊記");
    ctx.frame(&mut surface, &mut app);
    complete_open(&mut app);
    assert!(app.shelf.is_none());

    app.show_shelf();
    ctx.frame(&mut surface, &mut app);
    let shelf = app.shelf.as_ref().unwrap();
    assert_eq!(shelf.cached_cover_count(), 2);
    assert_eq!(shelf.pending_cover_count(), 0);
    // Cover images are already displayed on the very first frame back on the shelf.
    let cover_images = ctx
        .accessibility()
        .nodes
        .iter()
        .filter(|(_, node)| node.label() == Some("封面"))
        .count();
    assert_eq!(cover_images, 2);
}

#[test]
fn spread_continues_across_chapter_boundaries_and_turns_symmetrically() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("spread-chapters.epub");
    let opf = r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
        <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>双页跨章</dc:title></metadata>
        <manifest>
            <item id="c0" href="c0.xhtml" media-type="application/xhtml+xml"/>
            <item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/>
            <item id="c2" href="c2.xhtml" media-type="application/xhtml+xml"/>
            <item id="c3" href="c3.xhtml" media-type="application/xhtml+xml"/>
        </manifest>
        <spine>
            <itemref idref="c0"/><itemref idref="c1"/><itemref idref="c2"/><itemref idref="c3"/>
        </spine></package>"#;
    let repeat_paras = |prefix: &str, count: usize| {
        (0..count)
            .map(|i| {
                format!(
                    "<p>{prefix}第{i}段，窗外的雨点顺着檐角轻轻滑落，纸页翻动时带着柔和的墨香。</p>"
                )
            })
            .collect::<String>()
    };
    let c0 = format!(
        "<html><body><h1>第一章</h1>{}</body></html>",
        repeat_paras("甲", 12)
    );
    let c1 = format!(
        r##"<html xmlns:epub="http://www.idpf.org/ops"><body><h1>第二章</h1><p>开篇带注释<a epub:type="noteref" href="#n1">[1]</a>的段落。</p>{}<aside id="n1" epub:type="footnote"><p>右页脚注内容。</p></aside></body></html>"##,
        repeat_paras("乙", 11)
    );
    let c2 = "<html><body><h1>第三章</h1><p>第三章只有短短一页。</p></body></html>";
    let c3 = "<html><body><h1>第四章</h1><p>第四章也只有短短一页。</p></body></html>";
    epub::write_archive(
        std::fs::File::create(&path).unwrap(),
        &[
            ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/c0.xhtml", c0.as_bytes()),
            ("OEBPS/c1.xhtml", c1.as_bytes()),
            ("OEBPS/c2.xhtml", c2.as_bytes()),
            ("OEBPS/c3.xhtml", c3.as_bytes()),
        ],
    )
    .unwrap();

    let mut app = SepiaApp::from_epub_path(&path, None).unwrap();
    let _wakes = attach_worker(&mut app);
    app.set_viewport((400, 430), 1.0);

    // Collect every single-column page across all 4 chapters for exact bitmap comparison.
    let mut single_pages: Vec<Vec<Arc<[u8]>>> = Vec::new();
    for spine in 0..4 {
        app.jump_to_chapter(spine, None, PageTarget::START);
        let first = request(&mut app);
        let count = first.page_count;
        let mut pages = vec![first.rgba()];
        app.apply_result(first);
        for _ in 1..count {
            app.turn_page(1);
            let page = request(&mut app);
            pages.push(page.rgba());
            app.apply_result(page);
        }
        single_pages.push(pages);
    }
    assert_eq!(single_pages[0].len() % 2, 1, "c0 should have odd pages");
    assert!(single_pages[0].len() >= 3);
    assert_eq!(single_pages[1].len() % 2, 1, "c1 should have odd pages");
    assert!(single_pages[1].len() >= 3);
    assert_eq!(single_pages[2].len(), 1);
    assert_eq!(single_pages[3].len(), 1);

    let assert_halves = |spread: &RenderResult, left: &[u8], right: Option<&[u8]>, bg: [u8; 4]| {
        assert_eq!(spread.page.as_ref().unwrap().size().0, 801);
        for (y, row) in spread
            .rgba()
            .as_chunks::<{ 801 * 4 }>()
            .0
            .iter()
            .enumerate()
        {
            let range = y * 1600..(y + 1) * 1600;
            assert_eq!(&row[..1600], &left[range.clone()], "left row {y}");
            if let Some(right) = right {
                assert_eq!(&row[1604..], &right[range], "right row {y}");
            } else {
                for &px in row[1604..].as_chunks::<4>().0 {
                    assert_eq!(px, bg, "blank right row {y}");
                }
            }
        }
    };
    let bg = app.settings.theme.palette().bg;

    // Start from chapter 0 in Spread mode and flip through the entire book.
    app.jump_to_chapter(0, None, PageTarget::START);
    app.set_viewport((801, 430), 1.0);
    app.set_mode(ReadingMode::Spread);
    let mut visited = Vec::new();
    let res = request(&mut app);
    visited.push((res.spine_index, res.spread.unwrap().left_page));
    assert_halves(&res, &single_pages[0][0], Some(&single_pages[0][1]), bg);
    app.apply_result(res);

    // Advance to the end of c0 (odd last page pairs with c1 page 0).
    let c0_last = single_pages[0].len() - 1;
    while app.session.spread.unwrap().left_page < c0_last {
        app.turn_page(1);
        let res = request(&mut app);
        if res.spread.unwrap().left_page == c0_last {
            assert_halves(
                &res,
                &single_pages[0][c0_last],
                Some(&single_pages[1][0]),
                bg,
            );
        }
        visited.push((res.spine_index, res.spread.unwrap().left_page));
        app.apply_result(res);
    }
    // Verify the cross-chapter spread [c0.last | c1.0] has c1's footnote on the right half.
    assert_eq!(app.session.spine_index, 0);
    assert_eq!(app.session.spread.unwrap().left_page, c0_last);
    assert!(
        app.regions.notes.iter().any(|(r, _)| r.x > 401.0),
        "right-half footnote from next chapter should be interactive"
    );
    // Turning forward from [c0.last | c1.0] must start at c1 page 1 (no duplicate c1 page 0).
    app.turn_page(1);
    let c1_odd = request(&mut app);
    assert_eq!(c1_odd.spine_index, 1);
    assert_eq!(c1_odd.spread.unwrap().left_page, 1);
    assert_halves(&c1_odd, &single_pages[1][1], Some(&single_pages[1][2]), bg);
    visited.push((c1_odd.spine_index, c1_odd.spread.unwrap().left_page));
    app.apply_result(c1_odd);

    // A theme repaint on an odd-left spread must keep the same odd-left pairing.
    let orig_theme = app.settings.theme;
    app.set_theme(ThemeKind::Night);
    let themed = request(&mut app);
    assert_eq!(themed.spine_index, 1);
    assert_eq!(themed.spread.unwrap().left_page, 1);
    app.apply_result(themed);
    app.set_theme(orig_theme);
    render(&mut app);

    // Continue to the end of the book: consecutive 1-page chapters c2 and c3 pair together.
    loop {
        if app.session.spread.unwrap().next_spread.is_none() {
            break;
        }
        app.turn_page(1);
        let res = request(&mut app);
        visited.push((res.spine_index, res.spread.unwrap().left_page));
        if res.spine_index == 2 {
            assert_halves(&res, &single_pages[2][0], Some(&single_pages[3][0]), bg);
        }
        app.apply_result(res);
    }
    assert_eq!(*visited.last().unwrap(), (2, 0));
    assert!(!app.session.turn(1), "end of book should not advance");

    // Turning backward must retrace the exact same spread sequence back to (0, 0).
    let mut back = vec![*visited.last().unwrap()];
    while app.session.spine_index > 0 || app.session.spread.unwrap().left_page > 0 {
        app.turn_page(-1);
        let res = request(&mut app);
        back.push((res.spine_index, res.spread.unwrap().left_page));
        app.apply_result(res);
    }
    back.reverse();
    assert_eq!(back, visited);

    // Also verify a 3-chapter 1-page-each book pairs [0|1] -> [2|blank] -> [0|1].
    let three_path = dir.path().join("three-singles.epub");
    let opf3 = r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
        <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>三短章</dc:title></metadata>
        <manifest>
            <item id="a" href="a.xhtml" media-type="application/xhtml+xml"/>
            <item id="b" href="b.xhtml" media-type="application/xhtml+xml"/>
            <item id="c" href="c.xhtml" media-type="application/xhtml+xml"/>
        </manifest>
        <spine><itemref idref="a"/><itemref idref="b"/><itemref idref="c"/></spine></package>"#;
    epub::write_archive(
        std::fs::File::create(&three_path).unwrap(),
        &[
            ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf3.as_bytes()),
            ("OEBPS/a.xhtml", b"<html><body><p>A</p></body></html>"),
            ("OEBPS/b.xhtml", b"<html><body><p>B</p></body></html>"),
            ("OEBPS/c.xhtml", b"<html><body><p>C</p></body></html>"),
        ],
    )
    .unwrap();
    let mut app3 = SepiaApp::from_epub_path(&three_path, None).unwrap();
    let _wakes3 = attach_worker(&mut app3);
    app3.set_viewport((801, 430), 1.0);
    app3.set_mode(ReadingMode::Spread);
    render(&mut app3);
    assert_eq!(app3.session.spine_index, 0);
    assert_eq!(app3.session.spread.unwrap().left_page, 0);
    app3.turn_page(1);
    let last_spread = request(&mut app3);
    assert_eq!(last_spread.spine_index, 2);
    assert_eq!(last_spread.spread.unwrap().left_page, 0);
    assert!(last_spread.spread.unwrap().next_spread.is_none());
    app3.apply_result(last_spread);
    app3.turn_page(-1);
    let back_spread = request(&mut app3);
    assert_eq!(back_spread.spine_index, 0);
    assert_eq!(back_spread.spread.unwrap().left_page, 0);
}

#[test]
fn queued_turn_cannot_overwrite_a_later_navigation_in_another_window() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.epub");
    write_library_book(&path);
    let mut slow = open_with_library(&path);
    let mut fast = open_with_library(&path);

    // Hold A's chapter boundary while B completes a later turn in the same chapter.
    slow.turn_page(1);
    let boundary = request(&mut slow);
    slow.turn_page(1);
    std::thread::sleep(Duration::from_millis(2));
    fast.turn_page(1);
    render(&mut fast);
    fast.turn_page(1);
    fast.turn_page(1);
    render(&mut fast);
    assert!(fast.library.as_ref().unwrap().flush());

    slow.apply_result(boundary);
    render(&mut slow);
    assert!(slow.library.as_ref().unwrap().flush());
    assert_ne!(slow.session.current_anchor, fast.session.current_anchor);
    let reopened = open_with_library(&path);
    assert_eq!(reopened.session.current_anchor, fast.session.current_anchor);
}

#[test]
fn returning_to_shelf_releases_book_and_pixels_even_when_a_turn_arrives_late() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("return.epub");
    write_library_book(&path);
    let mut app = open_with_library(&path);
    let book = Arc::downgrade(&app.active_entry().book);
    app.turn_page(1);
    let result = request(&mut app);
    let anchor = result.anchor.clone();
    app.show_shelf();
    app.apply_result(result);
    assert!(app.library.as_ref().unwrap().flush());
    assert!(app.page_bitmap.is_none());
    let deadline = Instant::now() + TIMEOUT;
    while book.strong_count() != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        book.upgrade().is_none(),
        "shelf still owns the reading archive"
    );
    assert_eq!(open_with_library(&path).session.current_anchor, anchor);
}

#[test]
fn restoring_the_same_book_preserves_early_turns_but_a_jump_supersedes_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saved.epub");
    write_library_book(&path);
    let mut prior = open_with_library(&path);
    prior.turn_page(1);
    render(&mut prior);
    prior.turn_page(1);
    render(&mut prior);
    assert!(finish_close(&mut prior));
    let mut app = SepiaApp::from_epub_path(&path, None).unwrap();
    app.library_dir = Some(dir.path().to_owned());
    attach_worker(&mut app);
    app.set_viewport((520, 346), 1.);
    app.turn_page(1);
    assert!(app.library.as_ref().unwrap().flush());
    app.poll_library();
    assert_eq!(app.session.current_anchor, prior.session.current_anchor);
    assert!(app.session.has_queued_turns());
    render(&mut app);
    render(&mut app);
    assert_eq!(app.session.page_index, prior.session.page_index + 1);
    app.jump_to_chapter(0, None, PageTarget::START);
    app.turn_page(1);
    app.jump_to_chapter(1, None, PageTarget::START);
    assert!(!app.session.has_queued_turns());
    render(&mut app);
    assert_eq!(app.session.page_index, 0);
}

#[test]
fn closing_during_a_boundary_turn_saves_the_replayed_position() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("closing.epub");
    write_library_book(&path);
    let mut app = open_with_library(&path);
    app.turn_page(1);
    app.turn_page(1);
    assert!(app.session.has_queued_turns());
    assert!(finish_close(&mut app));
    assert_eq!(app.session.spine_index, 1);
    assert_eq!(app.session.page_index, 1);
    assert_eq!(
        open_with_library(&path).session.current_anchor,
        app.session.current_anchor
    );
}

#[test]
fn a_blocked_configuration_write_does_not_hold_the_window_thread() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = SepiaApp::empty(None);
    let path = dir.path().join("config.toml");
    app.load_settings(path.clone());
    app.settings.zoom_percent = 125;
    let lock = std::fs::File::create(path.with_extension("lock")).unwrap();
    lock.lock().unwrap();
    let wakes = attach_worker(&mut app);
    assert!(!app.close_requested(Window::MAIN));
    assert!(!app.close_requested(Window::MAIN));
    assert!(!app.poll_close());
    assert!(app.closing.is_some());
    lock.unlock().unwrap();
    wakes.recv_timeout(TIMEOUT).unwrap();
    assert!(app.poll_close());
    assert_eq!(
        sepia_storage::config::read::<Settings>(&path)
            .unwrap()
            .zoom_percent,
        125
    );
}

#[test]
fn a_failed_config_write_keeps_the_window_and_edits_for_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut app = SepiaApp::empty(None);
    app.load_settings(path.clone());
    app.settings.zoom_percent = 120;
    std::fs::write(&path, b"broken [").unwrap();
    assert!(!finish_close(&mut app));
    assert!(app.close_error.is_some());
    assert_eq!(std::fs::read(&path).unwrap(), b"broken [");
    std::fs::rename(&path, dir.path().join("preserved")).unwrap();
    assert!(finish_close(&mut app));
    assert_eq!(
        sepia_storage::config::read::<Settings>(&path)
            .unwrap()
            .zoom_percent,
        120
    );
}

#[test]
fn a_failed_turn_cannot_pin_the_archive_on_the_shelf() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.epub");
    write_library_book(&path);
    let mut app = open_with_library(&path);
    app.turn_page(1);
    let mut result = request(&mut app);
    result.error = Some("missing chapter".into());
    app.apply_result(result);
    assert!(app.status_error.is_some());
    app.show_shelf();
    assert_eq!(app.active_entry().id, BookId(0));
    assert!(!app.navigation_in_flight());
}

#[test]
fn opening_another_book_after_returning_preserves_the_first_books_last_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("original.epub");
    let next = dir.path().join("next.epub");
    write_library_book(&path);
    write_library_book(&next);
    let mut app = open_with_library(&path);
    app.turn_page(1);
    let late = request(&mut app);
    let anchor = late.anchor.clone();
    app.show_shelf();
    app.open_epub_file(&next);
    assert!(!app.poll_open(Waker::new(|| {})));
    app.apply_result(late);
    complete_open(&mut app);
    assert_eq!(app.active_entry().book_key, Some(book_key_for_path(&next)));
    assert!(app.library.as_ref().unwrap().flush());
    app.poll_library();
    assert_eq!(app.session.current_anchor, anchor);
}

#[test]
fn changing_an_open_file_cannot_block_shelf_access_or_save_unverified_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("changed.epub");
    write_library_book(&path);
    let mut app = SepiaApp::from_epub_path(&path, None).unwrap();
    std::fs::write(&path, b"different").unwrap();
    app.library_dir = Some(dir.path().to_owned());
    attach_worker(&mut app);
    assert!(app.library.as_ref().unwrap().flush());
    app.poll_library();
    assert!(app.restore_failed);
    assert!(!finish_close(&mut app));
    assert_eq!(app.close_error, Some(library::SOURCE_CHANGED));
    let db = sepia_storage::Library::open(dir.path()).unwrap();
    assert!(db.shelf().unwrap().is_empty());
    let good = dir.path().join("repaired.epub");
    write_library_book(&good);
    std::fs::rename(good, &path).unwrap();
    app.retry_progress();
    complete_open(&mut app);
    assert!(app.library.as_ref().unwrap().flush());
    app.poll_library();
    assert!(!app.restore_failed);
    assert_eq!(db.shelf().unwrap().len(), 1);
}

#[test]
fn json_close_waits_for_a_dispatched_turn_even_after_the_queue_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.epub");
    write_library_book(&path);
    let store = JsonProgressStore::new(dir.path().join("state.json"));
    let mut app = SepiaApp::from_epub_path(&path, Some(store.clone())).unwrap();
    attach_worker(&mut app);
    app.set_viewport((520, 346), 1.);
    render(&mut app);
    app.turn_page(1);
    app.dispatch_render();
    assert!(finish_close(&mut app));
    let saved = store.get(&book_key_for_path(&path)).unwrap().unwrap();
    assert_eq!(saved.anchor.spine_href, "OEBPS/b.xhtml");
    assert_eq!(saved.anchor, app.session.current_anchor);
}

#[test]
fn a_slow_library_cannot_replay_relative_turns_from_the_wrong_chapter() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.epub");
    write_library_book(&path);
    let mut prior = open_with_library(&path);
    for _ in 0..3 {
        prior.turn_page(1);
        render(&mut prior);
    }
    assert_eq!(prior.session.page_index, 2);
    assert!(finish_close(&mut prior));
    let mut app = SepiaApp::from_epub_path(&path, None).unwrap();
    attach_worker(&mut app);
    let release = pause_library_before_open(&mut app, dir.path());
    app.set_viewport((520, 346), 1.);
    app.turn_page(1);
    render(&mut app);
    assert!(app.session.has_queued_turns());
    assert!(app.navigation_at.is_none());
    drop(release);
    assert!(app.library.as_ref().unwrap().flush());
    app.poll_library();
    render(&mut app);
    render(&mut app);
    assert!(finish_close(&mut app));
    let reopened = open_with_library(&path);
    assert_eq!(
        (reopened.session.spine_index, reopened.session.page_index),
        (1, 3)
    );
}

#[test]
fn going_home_cancels_an_unfinished_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.epub");
    write_library_book(&path);
    let mut app = open_with_library(&path);
    app.open_epub_file(&path);
    app.show_shelf();
    complete_open(&mut app);
    assert!(app.shelf.is_some());
    assert_eq!(app.active_entry().id, BookId(0));
}

#[test]
#[cfg(target_os = "linux")]
fn a_failed_library_queues_verification_without_pinning_each_book_handle() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("outage.epub");
    let json = dir.path().join("progress.json");
    write_library_book(&path);
    std::fs::write(&json, "invalid").unwrap();
    let mut app = SepiaApp::empty(None);
    app.init_shelf_for_bench(dir.path().to_owned());
    attach_worker(&mut app);
    assert!(!app.library.as_ref().unwrap().flush());
    for _ in 0..32 {
        app.open_epub_file(&path);
        complete_open(&mut app);
        app.show_shelf();
    }
    assert!(!app.library.as_ref().unwrap().flush());
    let handles = std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
        .filter(|file| file == &path)
        .count();
    assert_eq!(handles, 0);
    std::fs::rename(json, dir.path().join("preserved.json")).unwrap();
    app.retry_progress();
    assert!(app.library.as_ref().unwrap().flush());
    assert_eq!(
        sepia_storage::Library::open(dir.path())
            .unwrap()
            .shelf()
            .unwrap()
            .len(),
        1
    );
}

// Hold the library worker at the shelf reply until the test releases it.
fn pause_library_before_open(app: &mut SepiaApp, directory: &Path) -> Sender<()> {
    let (wake, observed) = unbounded();
    let (release, wait) = unbounded::<()>();
    let client = library::Client::start(
        directory.to_owned(),
        Waker::new(move || {
            let _ = wake.send(());
            let _ = wait.recv_timeout(TIMEOUT);
        }),
    );
    let _shelf = client.shelf(None);
    observed.recv_timeout(TIMEOUT).unwrap();
    app.library = Some(client);
    app.open_library_entry();
    release
}

#[test]
fn verification_failure_after_return_cannot_silently_close_the_shelf() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("changed.epub");
    write_library_book(&path);
    let mut app = SepiaApp::from_epub_path(&path, None).unwrap();
    attach_worker(&mut app);
    let release = pause_library_before_open(&mut app, dir.path());
    app.set_viewport((520, 346), 1.);
    render(&mut app);
    app.jump_to_chapter(1, None, PageTarget::START);
    render(&mut app);
    app.show_shelf();
    std::fs::write(&path, "changed").unwrap();
    app.request_close();
    drop(release);
    assert!(!finish_close(&mut app));
    assert_eq!(app.close_error, Some(library::SOURCE_CHANGED));
    assert!(
        sepia_storage::Library::open(dir.path())
            .unwrap()
            .shelf()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn simultaneous_keys_preserve_input_order_and_reversals() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.session.page_count = 20;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut target = cpui::Offscreen::new(960., 740., 1.).unwrap();
    ctx.frame(&mut target, &mut app);
    ctx.input.keys.extend([
        Key::PageUp,
        Key::PageDown,
        Key::PageDown,
        Key::PageUp,
        Key::PageDown,
    ]);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.page_index, 2);
}

#[test]
fn a_wheel_delta_received_during_restore_applies_to_the_saved_page() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wheel.epub");
    write_library_book(&path);
    let mut prior = open_with_library(&path);
    prior.set_mode(ReadingMode::Scroll);
    prior.jump_to_chapter(1, None, PageTarget::START);
    render(&mut prior);
    prior.scroll_by(940.);
    render(&mut prior);
    let old = prior.session.current_anchor.block_index;
    assert!(old > 0);
    assert!(finish_close(&mut prior));
    let mut app = SepiaApp::from_epub_path(&path, None).unwrap();
    app.settings.mode = ReadingMode::Scroll;
    attach_worker(&mut app);
    let release = pause_library_before_open(&mut app, dir.path());
    app.set_viewport((520, 346), 1.);
    render(&mut app);
    app.scroll_by(220.);
    assert!(app.session.has_queued_turns());
    drop(release);
    assert!(app.library.as_ref().unwrap().flush());
    app.poll_library();
    render(&mut app);
    render(&mut app);
    assert_eq!(app.session.spine_index, 1);
    assert!(app.session.current_anchor.block_index > old);
    assert!(finish_close(&mut app));
}

#[test]
fn a_blocked_json_writer_does_not_hold_the_window_during_a_book_switch() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.epub");
    let next = dir.path().join("next.epub");
    write_library_book(&first);
    write_library_book(&next);
    let path = dir.path().join("state.json");
    let store = JsonProgressStore::new(&path);
    let mut app = SepiaApp::from_epub_path(&first, Some(store.clone())).unwrap();
    attach_worker(&mut app);
    app.set_viewport((520, 346), 1.);
    let lock = std::fs::File::create(path.with_added_extension("lock")).unwrap();
    lock.lock().unwrap();
    render(&mut app);
    app.open_epub_file(&next);
    let (ready, wait) = unbounded();
    app.scheduler.interactive(move || ready.send(()).unwrap());
    wait.recv_timeout(TIMEOUT).unwrap();
    let (signal, returned) = unbounded::<()>();
    let guard = std::thread::spawn(move || {
        let nonblocking = returned.recv_timeout(TIMEOUT).is_ok();
        drop(lock);
        nonblocking
    });
    assert!(app.poll_open(Waker::new(|| {})));
    assert!(app.restoring_json.is_some());
    let _ = signal.send(());
    assert!(guard.join().unwrap());
    complete_open(&mut app);
    render(&mut app);
    assert!(finish_close(&mut app));
    assert_eq!(store.load_all().unwrap().books.len(), 2);
}

#[test]
fn a_scroll_key_burst_settles_the_boundary_and_replays_discrete_keys_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bursts.epub");
    write_library_book(&path);
    let mut app = open_with_library(&path);
    app.set_mode(ReadingMode::Scroll);
    app.jump_to_chapter(1, None, PageTarget::START);
    render(&mut app);
    for _ in 0..8 {
        app.turn_page(1);
    }
    render(&mut app);
    assert!(app.session.scroll.unwrap().offset > 0);
    for _ in 0..9 {
        app.turn_page(-1);
    }
    assert!(app.session.has_queued_turns());
    render(&mut app);
    assert!(app.session.scroll.is_none());
    render(&mut app);
    assert_eq!(
        (app.session.spine_index, app.session.scroll.unwrap().offset),
        (0, 0)
    );
    assert!(!app.session.has_queued_turns());
}

#[test]
fn failed_direct_open_offers_a_real_retry_without_reader_only_actions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("offline.epub");
    let mut app = SepiaApp::empty(None);
    attach_worker(&mut app);
    app.open_epub_file(&path);
    complete_open(&mut app);
    let mut ctx = cpui::Context::new(Theme::light());
    ctx.set_zoom(1.5);
    let mut surface = cpui::Offscreen::new(520., 420., 1.).unwrap();
    ctx.frame(&mut surface, &mut app);
    assert!(bounds(&ctx, "选择其他书籍").is_some());
    for action in ["搜索本书", "书签", "目录", "下一页", "上一页"] {
        assert!(
            bounds(&ctx, action).is_none(),
            "{action} needs an open book"
        );
    }
    write_library_book(&path);
    click_control(&mut ctx, "重试");
    ctx.frame(&mut surface, &mut app);
    complete_open(&mut app);
    ctx.frame(&mut surface, &mut app);
    assert!(app.has_book());
    assert!(app.status_error.is_none());
    assert!(bounds(&ctx, "搜索本书").is_some());
}

#[test]
fn closing_search_keeps_its_own_contents_while_returning_focus_to_the_page() {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.session.page_count = 4;
    let mut ctx = cpui::Context::new(Theme::light());
    let mut surface = cpui::Offscreen::new(1040., 760., 1.).unwrap();
    ctx.frame(&mut surface, &mut app);
    ctx.input.shortcuts.push(cpui::Shortcut::command('f'));
    for _ in 0..6 {
        advance_frame(&mut ctx, &mut surface, &mut app);
    }
    assert!(app.show_toc);
    ctx.input.keys.push(Key::Escape);
    advance_frame(&mut ctx, &mut surface, &mut app);
    assert!(!app.show_toc);
    ctx.input.keys.push(Key::PageDown);
    advance_frame(&mut ctx, &mut surface, &mut app);
    assert_eq!(app.session.page_index, 1);
    assert!(app.search.is_some());
    assert!(bounds(&ctx, "搜索本书").is_some());
    assert!(bounds(&ctx, "打开").is_none());
    for _ in 0..6 {
        advance_frame(&mut ctx, &mut surface, &mut app);
    }
    assert!(app.search.is_none());
}

#[test]
fn chapter_keys_during_restore_use_the_saved_chapter_in_input_order() {
    for (keys, expected) in [
        (vec![Key::WordLeft], (0, 0)),
        (vec![Key::PageDown, Key::Home], (1, 0)),
        (vec![Key::WordRight, Key::Home], (1, 0)),
        (vec![Key::End, Key::Home, Key::PageDown], (1, 1)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restoring.epub");
        write_library_book(&path);
        let mut prior = open_with_library(&path);
        for _ in 0..3 {
            prior.turn_page(1);
            render(&mut prior);
        }
        assert!(finish_close(&mut prior));
        let mut app = SepiaApp::from_epub_path(&path, None).unwrap();
        attach_worker(&mut app);
        let release = pause_library_before_open(&mut app, dir.path());
        let mut ctx = cpui::Context::new(Theme::light());
        let mut surface = cpui::Offscreen::new(540., 440., 1.).unwrap();
        ctx.frame(&mut surface, &mut app);
        app.apply_result(receive_page(&app));
        assert_eq!(app.session.spine_index, 0);
        assert!(app.session.page_count > 0);
        ctx.input.keys.extend(keys.iter().copied());
        ctx.frame(&mut surface, &mut app);
        drop(release);
        assert!(finish_close(&mut app));
        let saved = open_with_library(&path);
        assert_eq!(
            (saved.session.spine_index, saved.session.page_index),
            expected,
            "{keys:?}"
        );
    }
}

#[test]
fn dismissing_settings_returns_while_another_window_holds_the_file_lock() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = SepiaApp::empty(None);
    let path = dir.path().join("config.toml");
    app.load_settings(path.clone());
    attach_worker(&mut app);
    app.settings.zoom_percent = 125;
    let lock = std::fs::File::create(path.with_extension("lock")).unwrap();
    lock.lock().unwrap();
    let (returned, wait) = unbounded::<()>();
    let guard = std::thread::spawn(move || {
        let responsive = wait.recv_timeout(Duration::from_millis(500)).is_ok();
        drop(lock);
        responsive
    });
    app.save_settings();
    let _ = returned.send(());
    assert!(guard.join().unwrap());
    app.settings.theme = ThemeKind::Night;
    app.save_settings();
    app.settings.zoom_percent = 120;
    assert!(finish_close(&mut app));
    assert_eq!(
        sepia_storage::config::read::<Settings>(&path).unwrap(),
        app.settings
    );
}

#[test]
fn exiting_the_last_reader_waits_for_the_library_to_close() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("last.epub");
    write_library_book(&path);
    let mut app = open_with_library(&path);
    app.turn_page(1);
    assert!(finish_close(&mut app));
    drop(app);

    // With no other connection, SQLite folds this reader's WAL into the
    // standalone database. Reopening a copy must not need either sidecar.
    let snapshot = tempfile::tempdir().unwrap();
    std::fs::copy(
        dir.path().join("library.db"),
        snapshot.path().join("library.db"),
    )
    .unwrap();
    let library = sepia_storage::Library::open(snapshot.path()).unwrap();
    let shelf = library.shelf().unwrap();
    assert_eq!(shelf.len(), 1);
    assert_eq!(
        library
            .position(shelf[0].id)
            .unwrap()
            .unwrap()
            .anchor
            .spine_href,
        "OEBPS/b.xhtml"
    );
}
