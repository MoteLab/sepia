//! Reproducible input-to-paint measurements with the real CPUI and render worker.
use std::path::Path;
use std::time::Duration;

use cpui::{Context, Key, Offscreen, Theme};

use crate::app::{
    SepiaApp,
    tests::{attach_worker, click_control, step_font},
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
    let mut surface =
        Offscreen::with_fonts(1040.0, 760.0, 1.0, &crate::app::interface_fonts()).unwrap();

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
    click_control(&mut ctx, "排版");
    ctx.frame(&mut surface, &mut app);
    let anchor = app.session.current_anchor.clone();
    let mut font_sizes = Vec::new();
    for increase in [true, false].into_iter().cycle().take(34) {
        let old_size = app.settings.typography.font_size;
        step_font(&mut ctx, increase);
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

#[test]
#[ignore = "requires cargo xtask samples and SEPIA_FRAME_LOG=1"]
fn v04_hit_miss_and_reflow() {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    for (label, log_w, log_h, scale) in [
        ("1040x760@1.0x", 1040.0f32, 760.0f32, 1.0f32),
        ("1080p@1.5x", 1280.0f32, 720.0f32, 1.5f32),
    ] {
        let run = tempfile::Builder::new()
            .prefix("frame-v04-")
            .tempdir_in(&target)
            .unwrap();
        let progress = JsonProgressStore::new(run.path().join("progress.json"));
        let mut app =
            SepiaApp::from_epub_path(&target.join("samples/mixed.epub"), Some(progress)).unwrap();
        assert!(app.frame_log.is_some(), "set SEPIA_FRAME_LOG=1");
        app.settings.motion = false;
        let wakes = attach_worker(&mut app);
        let mut ctx = Context::new(Theme::light());
        let mut surface =
            Offscreen::with_fonts(log_w, log_h, scale, &crate::app::interface_fonts()).unwrap();

        let drive = |app: &mut SepiaApp, ctx: &mut Context, surface: &mut Offscreen| {
            ctx.frame(surface, app);
            wakes.recv_timeout(Duration::from_secs(10)).unwrap();
            let page = app
                .worker_rx
                .as_ref()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            while wakes.try_recv().is_ok() {}
            let hit = page.from_cache;
            let layout_reused = page.layout_reused;
            app.apply_result(page);
            assert_eq!(app.stale_drops, 0);
            let painted = ctx.frame(surface, app);
            assert!(painted.drawn && painted.repaint);
            app.start_after_paint();
            let followup = ctx.frame(surface, app);
            assert!(!followup.repaint);
            let latency = app
                .frame_log
                .as_mut()
                .unwrap()
                .last_latency
                .take()
                .expect("missing paint timing");
            (latency, hit, layout_reused)
        };

        // Initial page open.
        drive(&mut app, &mut ctx, &mut surface);
        assert!(app.session.page_count >= 16);

        // 1. Cache-hit turns: allow P2 prefetch to warm next page, then PageDown.
        let mut hits = Vec::new();
        for _ in 0..34 {
            if app.session.page_index + 2 >= app.session.page_count {
                app.session.set_page(0, 1);
                app.schedule(crate::frame_log::Action::Jump);
                drive(&mut app, &mut ctx, &mut surface);
            }
            // Brief yield so P2 prefetch completes before measuring a cache-hit turn.
            std::thread::sleep(Duration::from_millis(8));
            ctx.input.keys.push(Key::PageDown);
            let (lat, hit, reused) = drive(&mut app, &mut ctx, &mut surface);
            if hit && reused {
                hits.push(lat);
            }
        }
        assert!(
            hits.len() >= 25,
            "{label}: expected >=25 cache hits, got {}",
            hits.len()
        );

        // 2. Cache-miss turns: step forward by 3 pages (skipping P2 +1 prefetch and clearing via paint gen).
        let mut misses = Vec::new();
        for i in 0..34 {
            let target_page = ((i * 3 + 2) % app.session.page_count.max(1)).max(1);
            app.session.gens.bump_paint();
            app.session.set_page(target_page, 0);
            app.schedule(crate::frame_log::Action::Turn);
            let (lat, hit, reused) = drive(&mut app, &mut ctx, &mut surface);
            assert!(
                !hit && reused,
                "{label}: expected cache-miss with reused layout"
            );
            misses.push(lat);
        }

        // 3. Font-size reflow & anchor restore: use 34 strictly distinct sizes (none equal to
        //    the initial 18.0 pt) so every sample forces an uncached shaping + pagination reflow.
        let anchor = app.session.current_anchor.clone();
        let mut font_sizes = Vec::new();
        for i in 0..34 {
            app.settings.typography.font_size = 16.0625 + (i as f32) * 0.125;
            app.session.reset_scroll();
            app.session.gens.bump_layout();
            app.session.page_count = 0;
            app.schedule(crate::frame_log::Action::FontSize);
            let (lat, hit, reused) = drive(&mut app, &mut ctx, &mut surface);
            assert!(
                !hit && !reused,
                "{label}: expected uncached font-size reflow"
            );
            assert_eq!(app.session.current_anchor, anchor);
            font_sizes.push(lat);
        }

        for (metric, samples) in [
            ("TurnHit", hits),
            ("TurnMiss", misses),
            ("FontSizeReflow", font_sizes),
        ] {
            let mut measured: Vec<_> = samples.into_iter().skip(4).collect();
            measured.sort_unstable();
            let n = measured.len();
            let pct = |p: usize| measured[(n * p).div_ceil(100) - 1].as_micros();
            println!(
                "[{label}] {metric}_us n={n} p50={} p95={}",
                pct(50),
                pct(95)
            );
        }
    }
}
