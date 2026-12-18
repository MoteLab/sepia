//! Only the writer touches the JSON file. The UI replaces pending positions
//! under a short lock, never held across file I/O.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use cpui::Waker;
use crossbeam_channel::{Sender, TrySendError, bounded};
use sepia_core::{JsonProgressStore, ReadingAnchor};

struct Position {
    title: String,
    anchor: ReadingAnchor,
}

type Pending = BTreeMap<String, Position>;
type RestoreResult = Result<Option<ReadingAnchor>, ()>;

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

    fn restore(&self, store: &JsonProgressStore, key: &str) -> RestoreResult {
        // A failed write is still the newest position in this process.
        if let Some(position) = self.pending.lock().unwrap().get(key) {
            return Ok(Some(position.anchor.clone()));
        }
        store
            .get(key)
            .map(|saved| saved.map(|s| s.anchor))
            .map_err(|_| ())
    }
}

pub(super) struct ProgressWriter {
    state: Arc<State>,
    commands: Sender<Command>,
    pub waker: Option<Waker>,
    last_submitted: Option<(String, ReadingAnchor)>,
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
                while let Ok(command) = receiver.recv() {
                    let saved = worker.write(|key, position| {
                        before_write();
                        store
                            .save_anchor(key, &position.title, position.anchor.clone())
                            .is_ok()
                    });
                    let failed = !saved;
                    let previous = worker.failed.swap(failed, Ordering::Relaxed);
                    match command {
                        Command::Save(Some(waker)) if failed != previous => waker.wake(),
                        Command::Save(_) => {}
                        Command::Flush { restore, reply } => {
                            let result = match restore {
                                Some(key) => worker.restore(&store, &key),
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
            last_submitted: None,
        }
    }

    pub fn failed(&self) -> bool {
        self.state.failed.load(Ordering::Relaxed)
    }

    pub fn submit(&mut self, key: &str, title: &str, anchor: &ReadingAnchor) {
        if anchor.spine_href.is_empty()
            || self
                .last_submitted
                .as_ref()
                .is_some_and(|(prev, saved)| prev == key && saved == anchor)
        {
            return;
        }
        self.last_submitted = Some((key.to_owned(), anchor.clone()));
        self.state.pending.lock().unwrap().insert(
            key.to_owned(),
            Position {
                title: title.to_owned(),
                anchor: anchor.clone(),
            },
        );
        self.retry();
    }

    pub fn retry(&self) {
        // A full channel already guarantees another pass over the pending map.
        let command = Command::Save(self.waker.clone());
        if let Err(TrySendError::Disconnected(_)) = self.commands.try_send(command) {
            self.state.failed.store(true, Ordering::Relaxed);
        }
    }

    pub fn restore(&mut self, key: &str) -> RestoreResult {
        self.last_submitted = None;
        let anchor = self.sync(Some(key.to_owned()))?;
        self.last_submitted = anchor
            .as_ref()
            .map(|anchor| (key.to_owned(), anchor.clone()));
        Ok(anchor)
    }

    pub fn flush(&self) -> bool {
        self.sync(None).is_ok() && !self.failed()
    }

    fn sync(&self, restore: Option<String>) -> RestoreResult {
        let (reply, result) = bounded(1);
        if self
            .commands
            .send(Command::Flush { restore, reply })
            .is_ok()
            && let Ok(saved) = result.recv()
        {
            return saved;
        }
        self.state.failed.store(true, Ordering::Relaxed);
        Err(())
    }
}

impl Drop for ProgressWriter {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_secs(5);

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
        writer.submit("a", "A", &a);
        calls.recv_timeout(TIMEOUT).unwrap();
        for index in 1..=100 {
            a.byte_offset = index;
            b.byte_offset = index * 2;
            writer.submit("a", "A", &a);
            writer.submit("b", "B", &b);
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
        writer.submit("a", "A", &anchor);
        wakes.recv_timeout(TIMEOUT).unwrap();
        assert!(writer.failed());
        anchor.byte_offset = 120;
        writer.submit("a", "A", &anchor);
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
