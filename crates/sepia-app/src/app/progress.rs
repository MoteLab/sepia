//! Only the writer touches the JSON file. The UI replaces pending positions
//! under a short lock, never held across file I/O.
use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use cpui::Waker;
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use sepia_core::{JsonProgressStore, ReadingAnchor, SavedBookProgress};
use sepia_storage::interaction_time;

struct Position {
    title: String,
    anchor: ReadingAnchor,
    at_ms: u64,
    first_paint: bool,
}

type Pending = BTreeMap<String, Position>;
pub(super) type RestoreResult = Result<Option<ReadingAnchor>, ()>;

enum Command {
    Save(Option<Waker>),
    // A switch also reads the new book *after* outstanding writes finish.
    Flush {
        restore: Option<String>,
        reply: Sender<RestoreResult>,
    },
}

#[derive(Default)]
struct State {
    pending: Mutex<Pending>,
    failed: AtomicBool,
}

impl State {
    fn write(&self, mut save: impl FnMut(&str, &Position) -> bool) -> bool {
        let mut batch = std::mem::take(&mut *self.pending.lock().unwrap());
        batch.retain(|key, position| !save(key, position));
        if batch.is_empty() {
            return true;
        }

        let mut pending = self.pending.lock().unwrap();
        for (key, position) in batch {
            // Never replace a newer turn made during slow or failed I/O.
            pending.entry(key).or_insert(position);
        }
        false
    }

    fn restore(
        &self,
        store: &JsonProgressStore,
        key: &str,
        known: &mut Option<SavedBookProgress>,
    ) -> RestoreResult {
        // A failed write is still the newest position in this process.
        if let Some(position) = self.pending.lock().unwrap().get(key) {
            return Ok(Some(position.anchor.clone()));
        }
        *known = store.get(key).map_err(|_| ())?;
        Ok(known.as_ref().map(|saved| saved.anchor.clone()))
    }
}

pub(super) struct ProgressWriter {
    state: Arc<State>,
    commands: Sender<Command>,
    pub waker: Option<Waker>,
    first_page_at: Option<i64>,
    flushed: Cell<bool>,
}

impl ProgressWriter {
    pub fn new(store: JsonProgressStore) -> Self {
        Self::spawn(store, || {})
    }

    fn spawn(store: JsonProgressStore, mut before_write: impl FnMut() + Send + 'static) -> Self {
        let (commands, receiver) = bounded(1);
        let state = Arc::new(State::default());
        let worker = Arc::clone(&state);
        let started = thread::Builder::new()
            .name("sepia-progress".into())
            .spawn(move || {
                let mut known = None;
                while let Ok(command) = receiver.recv() {
                    let saved = worker.write(|key, position| {
                        before_write();
                        let entry = SavedBookProgress::new(
                            key,
                            &position.title,
                            position.anchor.clone(),
                            position.at_ms,
                        );
                        match store.save_if_newer(&entry, position.first_paint, known.as_ref()) {
                            Ok(true) => known = Some(entry),
                            Ok(false) => {}
                            Err(_) => return false,
                        }
                        true
                    });
                    let failed = !saved;
                    let previous = worker.failed.swap(failed, Ordering::Relaxed);
                    match command {
                        Command::Save(Some(waker)) if failed != previous => waker.wake(),
                        Command::Save(_) => {}
                        Command::Flush { restore, reply } => {
                            let result = match restore {
                                Some(key) => worker.restore(&store, &key, &mut known),
                                None => Ok(None),
                            };
                            let _ = reply.send(result);
                        }
                    }
                }
            });
        if started.is_err() {
            state.failed.store(true, Ordering::Relaxed);
        }
        Self {
            state,
            commands,
            waker: None,
            first_page_at: Some(interaction_time()),
            flushed: Cell::new(true),
        }
    }

    pub fn failed(&self) -> bool {
        self.state.failed.load(Ordering::Relaxed)
    }

    pub fn submit(
        &mut self,
        key: &str,
        title: &str,
        anchor: &ReadingAnchor,
        input_us: Option<i64>,
    ) {
        if anchor.spine_href.is_empty() {
            return;
        }
        // A queued key can predate first paint. Timestamp the initial position
        // at open and suppress passive layout changes after it.
        let Some(at) = input_us.or(self.first_page_at.take()) else {
            return;
        };
        self.state.pending.lock().unwrap().insert(
            key.to_owned(),
            Position {
                title: title.to_owned(),
                anchor: anchor.clone(),
                at_ms: at.max(0) as u64 / 1000,
                first_paint: input_us.is_none(),
            },
        );
        self.retry();
    }

    pub fn retry(&self) {
        self.flushed.set(false);
        // A full channel already guarantees another pass over the pending map.
        let command = Command::Save(self.waker.clone());
        if let Err(TrySendError::Disconnected(_)) = self.commands.try_send(command) {
            self.state.failed.store(true, Ordering::Relaxed);
        }
    }

    pub fn begin_restore(
        &mut self,
        key: &str,
        scheduler: &crate::scheduler::Scheduler,
        waker: Waker,
    ) -> Receiver<RestoreResult> {
        // Even sending the barrier can wait behind a slow save on the bounded
        // channel. Keep both the send and the read off the native event loop.
        self.first_page_at = Some(interaction_time());
        let key = key.to_owned();
        let commands = self.commands.clone();
        let (send, result) = bounded(1);
        scheduler.interactive(move || {
            let position = sync(&commands, Some(key));
            if send.send(position).is_ok() {
                waker.wake();
            }
        });
        result
    }

    pub fn restore(&mut self, key: &str) -> RestoreResult {
        self.first_page_at = Some(interaction_time());
        let position = sync(&self.commands, Some(key.to_owned()));
        self.remember(&position);
        position
    }

    pub fn remember(&mut self, position: &RestoreResult) {
        if !matches!(position, Ok(None)) {
            self.first_page_at = None;
        }
    }

    pub fn flush(&self) -> bool {
        let saved = sync(&self.commands, None).is_ok() && !self.failed();
        self.flushed.set(true);
        saved
    }
}

fn sync(commands: &Sender<Command>, restore: Option<String>) -> RestoreResult {
    let (reply, result) = bounded(1);
    commands
        .send(Command::Flush { restore, reply })
        .map_err(|_| ())?;
    result.recv().map_err(|_| ())?
}

impl Drop for ProgressWriter {
    fn drop(&mut self) {
        if !self.flushed.get() {
            self.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{BookEntry, BookId, PlainTextBook, SepiaApp};
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn open(store: &JsonProgressStore) -> SepiaApp {
        let book = BookEntry::from_source(
            BookId(1),
            "Story",
            Some("story".into()),
            Arc::new(PlainTextBook::single_chapter(
                "Story",
                "chapter",
                "one two three",
            )),
        );
        let mut app = SepiaApp::from_samples(vec![book], Some(store.clone()));
        app.restore_saved_progress_for_active();
        app
    }

    fn adopt(app: &mut SepiaApp, byte_offset: u32, input_us: Option<i64>) {
        app.session.current_anchor = ReadingAnchor::start_of("chapter");
        app.session.current_anchor.byte_offset = byte_offset;
        app.navigation_at = input_us;
        app.persist_progress();
        assert!(app.progress.as_ref().unwrap().flush());
    }

    #[test]
    fn delayed_first_page_and_reflow_cannot_overwrite_another_windows_turn() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonProgressStore::new(dir.path().join("progress.json"));
        let mut slow = open(&store);
        let mut fast = open(&store);
        adopt(&mut fast, 8, Some(3_001));
        let latest = store.get("story").unwrap().unwrap();
        adopt(&mut slow, 0, None);
        adopt(&mut slow, 4, None);
        assert_eq!(store.get("story").unwrap().unwrap(), latest);
    }

    #[test]
    fn delayed_turn_uses_the_input_time_even_when_replayed_after_the_first_page() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonProgressStore::new(dir.path().join("progress.json"));
        let mut slow = open(&store);
        let mut fast = open(&store);
        // The queued event and open share one millisecond, well before paint.
        slow.progress.as_mut().unwrap().first_page_at = Some(1_000);
        adopt(&mut slow, 0, None);
        adopt(&mut slow, 4, Some(1_999));
        let queued = store.get("story").unwrap().unwrap();
        assert_eq!(queued.anchor.byte_offset, 4);
        assert_eq!(queued.updated_at_unix_ms, 1);
        adopt(&mut fast, 8, Some(3_001));
        adopt(&mut slow, 0, Some(2_999));
        assert_eq!(store.get("story").unwrap().unwrap().anchor.byte_offset, 8);
    }

    #[test]
    fn same_millisecond_turns_only_replace_a_position_known_to_the_writer() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonProgressStore::new(dir.path().join("progress.json"));
        let mut first = open(&store);
        adopt(&mut first, 4, Some(3_200));
        let mut other = open(&store);
        adopt(&mut first, 8, Some(3_500));
        adopt(&mut other, 0, Some(3_400));
        assert_eq!(store.get("story").unwrap().unwrap().anchor.byte_offset, 8);
        let mut resumed = open(&store);
        adopt(&mut resumed, 4, Some(3_700));
        assert_eq!(store.get("story").unwrap().unwrap().anchor.byte_offset, 4);
    }

    #[test]
    fn a_held_progress_lock_reports_failure_and_preserves_the_turn_for_retry() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonProgressStore::new(dir.path().join("progress.json"));
        let mut app = open(&store);
        let (wake, wakes) = bounded(1);
        app.progress.as_mut().unwrap().waker = Some(Waker::new(move || {
            let _ = wake.try_send(());
        }));
        let lock = std::fs::File::create(store.path().with_added_extension("lock")).unwrap();
        lock.lock().unwrap();
        app.session.current_anchor = ReadingAnchor::start_of("chapter");
        app.navigation_at = Some(7_300);
        app.persist_progress();
        let notified = wakes.recv_timeout(TIMEOUT);
        drop(lock);
        notified.unwrap();
        assert!(app.progress_error());
        assert!(!store.path().exists());
        app.retry_progress();
        assert!(app.progress.as_ref().unwrap().flush());
        assert!(!app.progress_error());
        assert_eq!(store.get("story").unwrap().unwrap().updated_at_unix_ms, 7);
    }

    #[test]
    fn retry_cannot_revert_another_window_but_a_new_jump_to_the_same_anchor_can() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonProgressStore::new(dir.path().join("progress.json"));
        let mut slow = open(&store);
        let mut fast = open(&store);
        let lock = store.path().with_added_extension("lock");
        std::fs::create_dir(&lock).unwrap();
        slow.session.current_anchor = ReadingAnchor::start_of("chapter");
        slow.navigation_at = Some(2_000);
        slow.persist_progress();
        assert!(!slow.progress.as_ref().unwrap().flush());
        assert!(slow.progress_error());
        std::fs::remove_dir(lock).unwrap();

        adopt(&mut fast, 8, Some(3_000));
        slow.retry_progress();
        assert!(slow.progress.as_ref().unwrap().flush());
        assert!(!slow.progress_error());
        assert_eq!(store.get("story").unwrap().unwrap().anchor.byte_offset, 8);
        adopt(&mut slow, 0, Some(4_000));
        assert_eq!(store.get("story").unwrap().unwrap().anchor.byte_offset, 0);
    }

    #[test]
    fn slow_write_coalesces_turns_per_book_and_drop_waits_for_the_last_anchor() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonProgressStore::new(dir.path().join("progress.json"));
        let (started, calls) = crossbeam_channel::unbounded();
        let (release, blocked) = bounded(1);
        let mut first = true;
        let mut writer = ProgressWriter::spawn(store.clone(), move || {
            started.send(()).unwrap();
            if std::mem::take(&mut first) {
                blocked.recv_timeout(TIMEOUT).unwrap();
            }
        });
        let mut a = ReadingAnchor::start_of("first");
        let mut b = ReadingAnchor::start_of("second");
        writer.submit("a", "A", &a, None);
        calls.recv_timeout(TIMEOUT).unwrap();
        for index in 1..=100 {
            a.byte_offset = index;
            b.byte_offset = index * 2;
            let at = Some(interaction_time());
            writer.submit("a", "A", &a, at);
            writer.submit("b", "B", &b, at);
        }
        assert!(!store.path().exists());
        release.send(()).unwrap();
        drop(writer);
        assert_eq!(calls.try_iter().count(), 2);
        assert_eq!(store.get("a").unwrap().unwrap().anchor, a);
        assert_eq!(store.get("b").unwrap().unwrap().anchor, b);
    }

    #[test]
    fn failed_saves_are_visible_and_retry_preserves_the_latest_position() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonProgressStore::new(dir.path().join("progress.json"));
        std::fs::write(store.path(), "damaged").unwrap();
        let mut writer = ProgressWriter::new(store.clone());
        let (wake, wakes) = crossbeam_channel::unbounded();
        writer.waker = Some(Waker::new(move || wake.send(()).unwrap()));
        let mut anchor = ReadingAnchor::start_of("first");
        writer.submit("a", "A", &anchor, None);
        wakes.recv_timeout(TIMEOUT).unwrap();
        assert!(writer.failed());
        anchor.byte_offset = 120;
        writer.submit("a", "A", &anchor, Some(interaction_time()));
        assert!(!writer.flush());
        assert_eq!(writer.restore("a"), Ok(Some(anchor.clone())));
        assert_eq!(std::fs::read_to_string(store.path()).unwrap(), "damaged");
        std::fs::rename(store.path(), dir.path().join("preserved.json")).unwrap();
        writer.retry();
        wakes.recv_timeout(TIMEOUT).unwrap();
        assert!(!writer.failed());
        assert_eq!(store.get("a").unwrap().unwrap().anchor, anchor);
    }
}
