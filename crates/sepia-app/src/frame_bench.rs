//! Reproducible input-to-paint measurements with the real CPUI and render worker.
use std::path::Path;
use std::time::Duration;

use cpui::{Context, Key, Offscreen, Theme};

use crate::app::{
    SepiaApp,
    tests::{attach_worker, click_control, settings_context, step_font},
};
use sepia_core::JsonProgressStore;

#[test]
#[ignore = "requires cargo xtask samples and SEPIA_FRAME_LOG=1"]
fn input_to_paint() {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let run = tempfile::Builder::new()
        .prefix("frame-bench-")
        .tempdir_in(&target)
        .unwrap();
    let progress = JsonProgressStore::new(run.path().join("progress.json"));
    let mut app =
        SepiaApp::from_epub_path(&target.join("samples/mixed.epub"), Some(progress.clone()))
            .unwrap();
    assert!(app.frame_log.is_some(), "set SEPIA_FRAME_LOG=1");
    let wakes = attach_worker(&mut app);
    let mut ctx = Context::new(Theme::light());
    let mut surface = Offscreen::new(1040.0, 760.0, 1.0).unwrap();

    let frame = |app: &mut SepiaApp, ctx: &mut Context, surface: &mut Offscreen| {
        ctx.frame(surface, app);
        wakes.recv_timeout(Duration::from_secs(10)).unwrap();
        let page = app.worker_rx.as_ref().unwrap().try_recv().unwrap();
        app.apply_result(page);
        assert_eq!(app.stale_drops, 0);
        assert!(!app.progress_error() && app.page_bitmap.is_some());
        let painted = ctx.frame(surface, app);
        assert!(painted.drawn && painted.repaint);
        // Run the deferred work normally started by the next native update.
        app.start_after_paint();
        // Collect the completed paint via the one follow-up frame requested by FrameLog.
        let followup = ctx.frame(surface, app);
        assert!(!followup.repaint, "idle benchmark requested another frame");
        app.frame_log
            .as_mut()
            .unwrap()
            .last_latency
            .take()
            .expect("missing paint timing")
    };
    frame(&mut app, &mut ctx, &mut surface);

    let mut turns = Vec::new();
    for _ in 0..64 {
        let previous = app.session.current_anchor.clone();
        ctx.input.keys.push(Key::PageDown);
        turns.push(frame(&mut app, &mut ctx, &mut surface));
        assert_ne!(app.session.current_anchor, previous);
    }
    assert!(app.session.spine_index > 0);

    app.settings.motion = false;
    click_control(&mut ctx, "设置");
    ctx.frame(&mut surface, &mut app);
    let (mut settings, mut panel) = settings_context(&mut app);
    click_control(&mut settings, "排版");
    settings.frame(&mut panel, &mut app);
    let anchor = app.session.current_anchor.clone();
    let mut font_sizes = Vec::new();
    for increase in [true, false].into_iter().cycle().take(34) {
        let old_size = app.settings.typography.font_size;
        step_font(&mut settings, increase);
        settings.frame(&mut panel, &mut app);
        font_sizes.push(frame(&mut app, &mut ctx, &mut surface));
        assert_ne!(app.settings.typography.font_size, old_size);
        assert_eq!(app.session.current_anchor, anchor);
    }

    drop(app);
    let saved = progress.load_all().unwrap();
    assert_eq!(saved.books.len(), 1);
    assert_eq!(saved.books.values().next().unwrap().anchor, anchor);

    for (action, samples) in [("Turn", turns), ("FontSize", font_sizes)] {
        let mut measured = samples.into_iter().skip(4).collect::<Vec<_>>();
        measured.sort_unstable();
        let n = measured.len();
        let percentile = |p: usize| measured[(n * p).div_ceil(100) - 1].as_micros();
        println!(
            "{action} input_frame_to_paint_us warmup=4 n={n} p50={} p95={}",
            percentile(50),
            percentile(95)
        );
    }
}
