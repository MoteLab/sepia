use super::*;
use crate::app::tests::{attach_worker, click_control, request};
use crate::app::{SepiaApp, load_samples};
use crate::session::PageTarget;
use cpui::{Context, Offscreen, Theme};

pub(super) type Capture = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

fn reader() -> (SepiaApp, Capture) {
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.frame_log = FrameLog::from_setting(Some("1"));
    let capture = Capture::default();
    app.frame_log.as_mut().unwrap().capture = Some(capture.clone());
    (app, capture)
}

#[test]
fn disabled_diagnostics_do_not_collect_or_request_a_followup() {
    assert!(FrameLog::from_setting(None).is_none());
    assert!(FrameLog::from_setting(Some("true")).is_none());
    let mut app = SepiaApp::from_samples(load_samples(), None);
    app.frame_log = FrameLog::from_setting(Some("0"));
    let mut ctx = Context::new(Theme::light());
    let mut surface = Offscreen::new(720.0, 560.0, 1.0).unwrap();
    ctx.frame(&mut surface, &mut app);
    let _wakes = attach_worker(&mut app);
    let first = request(&mut app);
    assert!(first.trace.is_none());
    app.apply_result(first);
    let painted = ctx.frame(&mut surface, &mut app);
    assert!(painted.drawn && !painted.repaint);
    assert!(ctx.frame_times().is_empty());
}

#[test]
fn frozen_clock_settles_once_even_with_full_cpui_history() {
    let (mut app, _) = reader();
    let mut ctx = Context::new(Theme::light());
    let mut surface = Offscreen::new(720.0, 560.0, 1.0).unwrap();
    ctx.input.time = Some(Instant::now());
    for _ in 0..125 {
        ctx.frame(&mut surface, &mut app);
    }
    let _wakes = attach_worker(&mut app);
    let first = request(&mut app);
    assert!(matches!(first.trace.as_ref().unwrap().action, Action::Open));
    app.apply_result(first);
    let painted = ctx.frame(&mut surface, &mut app);
    assert!(painted.drawn && painted.repaint);
    let total = ctx.frame_times().last().unwrap().total;
    assert!(app.frame_log.as_ref().unwrap().last_latency.is_none());
    let followup = ctx.frame(&mut surface, &mut app);
    assert!(!followup.repaint);
    assert_eq!(
        app.frame_log.as_mut().unwrap().last_latency.take(),
        Some(total)
    );
    assert!(!ctx.frame(&mut surface, &mut app).repaint);
    assert!(app.frame_log.as_ref().unwrap().last_latency.is_none());
}

#[test]
fn ignored_turns_do_not_allocate_inputs_and_queued_turns_keep_their_start() {
    let (mut app, _) = reader();
    app.turn_page(0);
    app.session.page_count = 1;
    for delta in [-1, 0, 1] {
        app.turn_page(delta);
    }
    assert!(!app.session.dirty);
    let log = app.frame_log.as_mut().unwrap();
    assert_eq!(log.inputs, 0);
    assert!(log.dispatch(1).is_none());

    app.session.page_count = 0;
    app.frame_log.as_mut().unwrap().frame = Duration::from_millis(12);
    app.turn_page(1);
    app.frame_log.as_mut().unwrap().frame = Duration::from_millis(200);
    app.session.page_count = 2;
    let (delta, at, trace) = app.session.next_queued_turn().unwrap();
    app.apply_turn(delta, at, trace);
    let log = app.frame_log.as_ref().unwrap();
    assert_eq!(log.inputs, 1);
    assert_eq!(
        log.pending.as_ref().unwrap().input_frame,
        Duration::from_millis(12)
    );
}

#[test]
fn replacing_or_hiding_an_undrawn_page_cancels_it_immediately() {
    let (mut app, capture) = reader();
    let _wakes = attach_worker(&mut app);
    app.set_viewport((720, 486), 1.0);
    let first = request(&mut app);
    app.apply_result(first);
    assert!(app.frame_log.as_ref().unwrap().accepted.is_some());
    app.switch_sample(1);
    let log = app.frame_log.as_ref().unwrap();
    assert!(log.accepted.is_none());
    assert!(capture.lock().unwrap()[0].contains("stage=accepted"));

    let second = request(&mut app);
    app.apply_result(second);
    assert!(app.frame_log.as_ref().unwrap().accepted.is_some());
    let empty = tempfile::tempdir().unwrap();
    app.open_epub_file(&empty.path().join("missing.epub"));
    crate::app::tests::complete_open(&mut app);
    // A failed open leaves the active book and its pending paint intact.
    assert!(app.page_bitmap.is_some());
    assert!(app.frame_log.as_ref().unwrap().accepted.is_some());
    app.switch_sample(2);
    assert!(app.frame_log.as_ref().unwrap().accepted.is_none());
    let records = capture.lock().unwrap();
    assert_eq!(records.len(), 2);
    assert!(records[1].contains("status=cancelled"));
    assert!(records[1].contains("stage=accepted"));
    assert!(!records[1].contains("missing.epub"));
}

#[test]
fn switching_books_in_a_later_layout_pass_does_not_report_a_paint() {
    let (mut app, capture) = reader();
    let mut ctx = Context::new(Theme::light());
    let mut surface = Offscreen::new(1040.0, 760.0, 1.0).unwrap();
    ctx.frame(&mut surface, &mut app);
    let _wakes = attach_worker(&mut app);
    let first = request(&mut app);
    app.apply_result(first);

    // CPUI processes the key first and the accessibility click in a later pass.
    ctx.input.keys.push(cpui::Key::Escape);
    click_control(&mut ctx, "English");
    ctx.frame(&mut surface, &mut app);
    assert_eq!(app.active_book_idx, 1);
    assert!(app.page_bitmap.is_none());
    ctx.frame(&mut surface, &mut app);
    let records = capture.lock().unwrap();
    assert_eq!(records.len(), 1);
    assert!(records[0].contains("status=cancelled"));
    assert!(records[0].contains("stage=accepted"));
}

#[test]
fn stale_worker_errors_are_cancelled_at_the_result_stage() {
    let (mut app, capture) = reader();
    let _wakes = attach_worker(&mut app);
    app.session.set_destination(42, PageTarget::START);
    app.schedule(Action::Jump);
    app.set_viewport((720, 486), 1.0);
    let failed = request(&mut app);
    assert!(failed.error.is_some());
    let trace = failed.trace.as_ref().unwrap();
    assert_eq!(trace.stage, Stage::Result);
    assert!(matches!(trace.action, Action::Jump));
    let error = failed.error.clone().unwrap();
    app.jump_to_chapter(0, None, PageTarget::START);
    app.dispatch_render();
    app.apply_result(failed);
    assert_eq!(app.stale_drops, 1);
    assert!(app.status_error.is_none());
    let records = capture.lock().unwrap();
    assert_eq!(records.len(), 1);
    assert!(records[0].contains("status=cancelled"));
    assert!(records[0].contains("stage=result"));
    assert!(!records[0].contains(&error));
}

#[test]
fn completed_logs_classify_navigation_without_exposing_book_data() {
    let (mut app, capture) = reader();
    let _wakes = attach_worker(&mut app);
    app.set_viewport((720, 486), 1.0);
    let mut result = request(&mut app);
    result.chapter_title = "PRIVATE_TITLE".into();
    result.anchor.context = Some("PRIVATE_TEXT".into());
    result.anchor.spine_href = "/PRIVATE_PATH/chapter".into();
    let mut ctx = Context::new(Theme::light());
    let mut surface = Offscreen::new(720.0, 560.0, 1.0).unwrap();
    ctx.profile_frames(true);
    ctx.frame(&mut surface, &mut crate::app::view::EmptyWindow);
    let timing = ctx.frame_times().last().unwrap();
    let log = app.frame_log.as_mut().unwrap();
    for (id, book, spine, chunk, boundary, hit) in [
        (1, 1, 0, 0, "initial", false),
        (2, 1, 0, 0, "same", true),
        (3, 1, 0, 1, "chunk", false),
        (4, 1, 1, 0, "chapter", false),
        (5, 2, 0, 0, "book", false),
    ] {
        if id > 1 {
            log.schedule(Action::Turn, None);
            result.trace = log.dispatch(id);
        }
        result.book_id = BookId(book);
        result.spine_index = spine;
        result.chunk_index = chunk;
        result.from_cache = hit;
        log.accept(&mut result);
        log.record_persist(Duration::from_micros(1234));
        let page = log.accepted.take().unwrap();
        page.finish(log.frame, timing);
        let mut records = capture.lock().unwrap();
        assert_eq!(records.len(), 1);
        let line = records.pop().unwrap();
        assert!(line.contains("status=complete"));
        assert!(line.contains(&format!("boundary={boundary}")));
        assert!(line.contains(if hit { "cache=hit" } else { "cache=miss" }));
        assert!(line.contains("persist_us=1234 "));
        assert!(!line.contains("PRIVATE"));
    }
}
