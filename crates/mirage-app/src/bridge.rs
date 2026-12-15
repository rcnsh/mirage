//! Work off the UI thread. A [`Bridge`] runs a blocking engine call on a std thread and hands the
//! result back to the UI thread through `AppHandle::update_if`, so the view never waits. It also
//! follows a chat's or a job's updates for as long as a screen shows it. Scenes and unit tests
//! have no bridge, so nothing they do reaches the engine.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rune::{AppHandle, Tx};
use serde_json::{Value, json};

use crate::backend::Backend;
use crate::state::State;

/// A change to apply on the UI thread; returns whether the view needs rebuilding.
pub type Update = Box<dyn FnOnce(&mut State, &mut Tx) -> bool + Send>;

#[derive(Clone)]
pub struct Bridge {
    pub backend: Backend,
    post: Arc<dyn Fn(Update) + Send + Sync>,
    /// The app, for window and Dock requests (None in tests driven by hand).
    pub app: Option<AppHandle<State>>,
}

impl Bridge {
    pub fn new(backend: Backend, handle: AppHandle<State>) -> Bridge {
        let poster = handle.clone();
        Bridge { backend, post: Arc::new(move |u: Update| poster.update_if(move |s, tx| u(s, tx))), app: Some(handle) }
    }

    /// A bridge whose updates go to `sink` (tests drive it by hand).
    pub fn with_sink(backend: Backend, sink: impl Fn(Update) + Send + Sync + 'static) -> Bridge {
        Bridge { backend, post: Arc::new(sink), app: None }
    }

    pub fn post(&self, f: impl FnOnce(&mut State, &mut Tx) -> bool + Send + 'static) {
        (self.post)(Box::new(f));
    }

    /// Runs `work` on a thread, then `done` with its result on the UI thread.
    pub fn run<R: Send + 'static>(&self, work: impl FnOnce(&Backend) -> R + Send + 'static, done: impl FnOnce(&mut State, &mut Tx, R) + Send + 'static) {
        let b = self.clone();
        let spawned = std::thread::Builder::new().name("mirage-call".into()).spawn(move || {
            let r = work(&b.backend);
            b.post(move |s, tx| {
                done(s, tx, r);
                true
            });
        });
        if let Err(e) = spawned {
            let msg = format!("couldn't start a worker thread: {e}");
            self.post(move |s, tx| {
                s.show_notice(tx, msg);
                true
            });
        }
    }

    /// Posts `f` unless the stream `generation` no longer holds `mine` (the screen moved on).
    fn post_live(&self, generation: &Arc<AtomicU64>, mine: u64, f: impl FnOnce(&mut State, &mut Tx) + Send + 'static) {
        let g = generation.clone();
        self.post(move |s, tx| {
            if g.load(Ordering::SeqCst) != mine {
                return false; // a stream nobody watches must not touch the shown one's state
            }
            f(s, tx);
            true
        });
    }

    /// Follows a chat for as long as `generation` holds `mine`: a `chat` event with the whole
    /// chat first, then a `node` event per change, each to `on_event` on the UI thread. When the
    /// engine replaces its chat service (a new snapshot folder), it subscribes again.
    pub fn follow_chat(&self, id: String, generation: Arc<AtomicU64>, mine: u64, on_event: fn(&mut State, &mut Tx, &str, Value), on_state: fn(&mut State, StreamState)) {
        let b = self.clone();
        let _ = std::thread::Builder::new().name("mirage-chat-stream".into()).spawn(move || {
            let live = || generation.load(Ordering::SeqCst) == mine;
            'subscribe: while live() {
                let (mut sub, epoch) = match b.backend.chat_subscribe(&id) {
                    Ok(s) => s,
                    Err(e) => {
                        b.post_live(&generation, mine, move |s, _| on_state(s, StreamState::Refused(e)));
                        return;
                    }
                };
                b.post_live(&generation, mine, move |s, _| on_state(s, StreamState::Live));
                while live() {
                    if b.backend.chat_epoch() != epoch {
                        continue 'subscribe;
                    }
                    let events = match b.backend.chat_events(&mut sub, Duration::from_millis(500)) {
                        Ok(events) => events,
                        Err(_) => return, // quitting
                    };
                    for event in events {
                        let (name, data) = (event.name(), event.data());
                        b.post_live(&generation, mine, move |s, tx| on_event(s, tx, name, data));
                    }
                }
            }
        });
    }

    /// Follows a job's output from its first line: a `line` event (`{n, line}`) per line, then an
    /// `end` event (`{job}`) when it ends, while `generation` holds `mine`.
    pub fn follow_job(&self, id: String, generation: Arc<AtomicU64>, mine: u64, on_event: fn(&mut State, &str, Value), on_state: fn(&mut State, StreamState)) {
        let b = self.clone();
        let _ = std::thread::Builder::new().name("mirage-job-stream".into()).spawn(move || {
            let live = || generation.load(Ordering::SeqCst) == mine;
            let mut from = 0u64;
            let mut first = true;
            while live() {
                let Some(mut tail) = b.backend.job_tail(&id, from) else {
                    let msg = format!("no job {id}");
                    b.post_live(&generation, mine, move |s, _| on_state(s, StreamState::Refused(msg)));
                    return;
                };
                if first {
                    first = false;
                    b.post_live(&generation, mine, move |s, _| on_state(s, StreamState::Live));
                }
                for (n, line) in tail.lines.drain(..) {
                    from = n + 1;
                    b.post_live(&generation, mine, move |s, _| on_event(s, "line", json!({"n": n, "line": line})));
                }
                if let Some(job) = tail.ended {
                    let data = json!({"job": job});
                    b.post_live(&generation, mine, move |s, _| on_event(s, "end", data));
                    return;
                }
                b.backend.wait_job(&mut tail.changed, Duration::from_millis(500));
            }
        });
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum StreamState {
    Idle,
    Live,
    Refused(String),
}

impl StreamState {
    pub fn label(&self) -> String {
        match self {
            StreamState::Idle => String::new(),
            StreamState::Live => "live".into(),
            StreamState::Refused(m) => format!("can't follow it: {m}"),
        }
    }
}
