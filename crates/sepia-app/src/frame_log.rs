//! Opt-in timings. Only numeric measurements and fixed labels reach stderr.
use std::io::{self, Write};
use std::time::{Duration, Instant};

use cpui::{FrameTiming, Ui};
use sepia_core::BookId;

use crate::worker::RenderResult;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Open,
    Turn,
    Jump,
    FontSize,
    Reflow,
    Theme,
}

#[derive(Debug, PartialEq, Eq)]
enum Stage {
    Input,
    Queue,
    Worker,
    Result,
    Accepted,
    Paint,
    Complete,
    Error,
}

// Ownership follows a single input through the UI queue, worker and CPUI frame.
// Dropping it early (including worker coalescing) reports exactly one cancellation.
pub type Trace = Option<Box<RequestTiming>>;

pub struct RequestTiming {
    input_id: u64,
    request_id: u64,
    action: Action,
    input_frame: Duration,
    input: Instant,
    dispatch: Instant,
    queue: Duration,
    stage: Stage,
    #[cfg(test)]
    capture: Option<tests::Capture>,
}

impl RequestTiming {
    pub fn worker_started(&mut self) {
        self.queue = self.dispatch.elapsed();
        self.stage = Stage::Worker;
    }

    pub fn worker_finished(&mut self) {
        self.stage = Stage::Result;
    }

    pub fn failed(&mut self) {
        self.stage = Stage::Error;
    }

    fn emit(&self, line: std::fmt::Arguments<'_>) {
        #[cfg(test)]
        if let Some(capture) = &self.capture {
            capture.lock().unwrap().push(line.to_string());
            return;
        }
        let _ = writeln!(io::stderr(), "{line}");
    }
}

impl Drop for RequestTiming {
    fn drop(&mut self) {
        let (status, stage) = match self.stage {
            Stage::Input => ("undispatched", "input"),
            Stage::Queue => ("cancelled", "queue"),
            Stage::Worker => ("cancelled", "worker"),
            Stage::Result => ("cancelled", "result"),
            Stage::Accepted => ("cancelled", "accepted"),
            Stage::Paint => ("unconfirmed", "paint"),
            Stage::Error => ("error", "error"),
            Stage::Complete => return,
        };
        self.emit(format_args!(
            "sepia_frame status={status} input={} request={} action={:?} stage={stage} elapsed_us={}",
            self.input_id,
            self.request_id,
            self.action,
            self.input.elapsed().as_micros()
        ));
    }
}

struct Accepted {
    trace: Box<RequestTiming>,
    boundary: &'static str,
    cache: bool,
    reused: bool,
    layout_us: u64,
    render_us: u64,
    adopted: Duration,
    persist: Duration,
}

impl Accepted {
    fn finish(mut self, frame_start: Duration, timing: &FrameTiming) -> Duration {
        let trace = &mut self.trace;
        // Exclude the wait for the follow-up frame that provides the paint timing.
        let end = frame_start.saturating_sub(trace.input_frame) + timing.total;
        trace.stage = Stage::Complete;
        trace.emit(format_args!(
            concat!(
                "sepia_frame status=complete input={} request={} action={:?} boundary={} ",
                "cache={} layout_reused={} dispatch_us={} queue_us={} layout_us={} render_us={} ",
                "adopt_us={} persist_us={} cpui_input_us={} cpui_layout_us={} cpui_paint_us={} ",
                "cpui_total_us={} input_frame_to_paint_us={}"
            ),
            trace.input_id,
            trace.request_id,
            trace.action,
            self.boundary,
            if self.cache { "hit" } else { "miss" },
            self.reused,
            trace.dispatch.duration_since(trace.input).as_micros(),
            trace.queue.as_micros(),
            self.layout_us,
            self.render_us,
            self.adopted.as_micros(),
            self.persist.as_micros(),
            timing.input.as_micros(),
            timing.layout.as_micros(),
            timing.paint.as_micros(),
            timing.total.as_micros(),
            end.as_micros()
        ));
        end
    }
}

#[derive(Default)]
pub struct FrameLog {
    frame: Duration,
    inputs: u64,
    pending: Trace,
    previous: Option<(BookId, usize, usize)>,
    accepted: Option<Accepted>,
    painting: Option<Accepted>,
    #[cfg(test)]
    pub last_latency: Option<Duration>,
    #[cfg(test)]
    capture: Option<tests::Capture>,
}

impl FrameLog {
    pub fn from_env() -> Option<Self> {
        Self::from_setting(std::env::var("SEPIA_FRAME_LOG").ok().as_deref())
    }

    fn from_setting(value: Option<&str>) -> Option<Self> {
        (value == Some("1")).then(Self::default)
    }

    pub fn begin(&mut self, ui: &mut Ui<'_>) {
        ui.profile_frames(true);
        if let Some(mut page) = self.painting.take() {
            if let Some(timing) = ui.frame_times().last() {
                let _latency = page.finish(self.frame, timing);
                #[cfg(test)]
                {
                    self.last_latency = Some(_latency);
                }
            } else {
                // Another pass of the same frame can replace the page before paint.
                page.trace.stage = Stage::Accepted;
                self.accepted = Some(page);
            }
        }
        self.frame = ui.elapsed();
        // The settings window has its own frame clock. A change made there
        // may have arrived long after the previous reader frame.
        if let Some(trace) = &mut self.pending
            && matches!(
                trace.action,
                Action::Theme | Action::FontSize | Action::Reflow
            )
        {
            trace.input_frame = self.frame.saturating_sub(trace.input.elapsed());
        }
    }

    pub fn input(&mut self, action: Action) -> Box<RequestTiming> {
        self.inputs += 1;
        let now = Instant::now();
        Box::new(RequestTiming {
            input_id: self.inputs,
            request_id: 0,
            action,
            input_frame: self.frame,
            input: now,
            dispatch: now,
            queue: Duration::ZERO,
            stage: Stage::Input,
            #[cfg(test)]
            capture: self.capture.clone(),
        })
    }

    pub fn schedule(&mut self, action: Action, queued: Trace) {
        self.pending = Some(queued.unwrap_or_else(|| self.input(action)));
    }

    pub fn dispatch(&mut self, id: u64) -> Trace {
        let mut trace = self.pending.take()?;
        trace.request_id = id;
        trace.dispatch = Instant::now();
        trace.stage = Stage::Queue;
        Some(trace)
    }

    pub fn clear_accepted(&mut self) {
        self.accepted = None;
    }

    pub fn accept(&mut self, result: &mut RenderResult) {
        self.clear_accepted();
        let Some(mut trace) = result.trace.take() else {
            return;
        };
        trace.stage = Stage::Accepted;
        let position = (result.book_id, result.spine_index, result.chunk_index);
        let boundary = match self.previous.replace(position) {
            Some((book, _, _)) if book != result.book_id => "book",
            Some((_, spine, _)) if spine != result.spine_index => "chapter",
            Some((_, _, chunk)) if chunk != result.chunk_index => "chunk",
            Some(_) => "same",
            None => "initial",
        };
        self.accepted = Some(Accepted {
            adopted: trace.input.elapsed(),
            trace,
            boundary,
            cache: result.from_cache,
            reused: result.layout_reused,
            layout_us: result.layout_elapsed_us,
            render_us: result.render_elapsed_us,
            persist: Duration::ZERO,
        });
    }

    pub fn record_persist(&mut self, elapsed: Duration) {
        if let Some(page) = &mut self.accepted {
            page.persist = elapsed;
        }
    }

    pub fn draw_page(&mut self, ui: &mut Ui<'_>) {
        if let Some(mut page) = self.accepted.take() {
            // Only FrameLog uses CPUI's timing history. Reset it once for this page.
            // CPUI publishes a timing after all layout passes, even if elapsed() is
            // unchanged or the 120-frame history was already full.
            if !ui.frame_times().is_empty() {
                ui.profile_frames(false);
                ui.profile_frames(true);
            }
            page.trace.stage = Stage::Paint;
            self.painting = Some(page);
            ui.request_repaint();
        }
    }
}
