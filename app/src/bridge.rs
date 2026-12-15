//! Work off the UI thread. A [`Bridge`] runs a blocking call on a std thread and hands the result
//! back to the UI thread through `AppHandle::update_if`, so the view never waits on the network.
//! Scenes and unit tests have no bridge, so nothing they do reaches the network.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rune::{AppHandle, Tx};
use serde_json::Value;

use crate::api::{Client, StreamEnd};
use crate::state::State;

/// A change to apply on the UI thread; returns whether the view needs rebuilding.
pub type Update = Box<dyn FnOnce(&mut State, &mut Tx) -> bool + Send>;

#[derive(Clone)]
pub struct Bridge {
    pub client: Client,
    post: Arc<dyn Fn(Update) + Send + Sync>,
}

impl Bridge {
    pub fn new(client: Client, handle: AppHandle<State>) -> Bridge {
        Bridge { client, post: Arc::new(move |u: Update| handle.update_if(move |s, tx| u(s, tx))) }
    }

    /// A bridge whose updates go to `sink` (tests drive it by hand).
    pub fn with_sink(client: Client, sink: impl Fn(Update) + Send + Sync + 'static) -> Bridge {
        Bridge { client, post: Arc::new(sink) }
    }

    pub fn post(&self, f: impl FnOnce(&mut State, &mut Tx) -> bool + Send + 'static) {
        (self.post)(Box::new(f));
    }

    /// Runs `work` on a thread, then `done` with its result on the UI thread.
    pub fn run<R: Send + 'static>(&self, work: impl FnOnce(&Client) -> R + Send + 'static, done: impl FnOnce(&mut State, &mut Tx, R) + Send + 'static) {
        let b = self.clone();
        let spawned = std::thread::Builder::new().name("mirage-call".into()).spawn(move || {
            let r = work(&b.client);
            b.post(move |s, tx| {
                done(s, tx, r);
                true
            });
        });
        if let Err(e) = spawned {
            let msg = format!("couldn't start a worker thread: {e}");
            self.post(move |s, _| {
                s.notice = Some(msg);
                true
            });
        }
    }

    /// Follows an SSE stream on a thread for as long as `generation` still holds `mine`, reconnecting
    /// with backoff when it drops. Each event goes to `on_event` on the UI thread; `on_state`
    /// hears about connects, drops and refusals. A stream that closes cleanly (a finished job's)
    /// stops unless `reopen` is set. A `lagged` event means the server dropped a reader that fell
    /// behind: the stream reconnects at once, and the replay is deduplicated by the caller.
    pub fn follow(&self, path: String, generation: Arc<AtomicU64>, mine: u64, reopen: bool, on_event: fn(&mut State, &str, Value), on_state: fn(&mut State, StreamState)) {
        let b = self.clone();
        let _ = std::thread::Builder::new().name("mirage-stream".into()).spawn(move || {
            let live = || generation.load(Ordering::SeqCst) == mine;
            let mut backoff = 1u64;
            while live() {
                let g = generation.clone();
                b.post(move |s, _| {
                    if g.load(Ordering::SeqCst) != mine {
                        return false; // a stream nobody watches must not touch the shown one's state
                    }
                    on_state(s, StreamState::Connecting);
                    true
                });
                let mut got_any = false;
                let mut lagged = false;
                let end = b.client.stream(&path, |event, data| {
                    if !live() {
                        return false;
                    }
                    if event == ":" {
                        return true; // a heartbeat: only checked whether this stream is still wanted
                    }
                    if event == "lagged" {
                        lagged = true;
                    }
                    if !got_any {
                        got_any = true;
                        let g = generation.clone();
                        b.post(move |s, _| {
                            if g.load(Ordering::SeqCst) != mine {
                                return false;
                            }
                            on_state(s, StreamState::Live);
                            true
                        });
                    }
                    let event = event.to_owned();
                    let g = generation.clone();
                    b.post(move |s, _| {
                        if g.load(Ordering::SeqCst) != mine {
                            return false;
                        }
                        on_event(s, &event, data);
                        true
                    });
                    true
                });
                if got_any {
                    backoff = 1;
                }
                if after_close(&end, lagged) == AfterClose::Reconnect {
                    continue;
                }
                match end {
                    StreamEnd::Stopped => return,
                    StreamEnd::Closed if !reopen => return,
                    StreamEnd::Refused(msg) => {
                        let g = generation.clone();
                        b.post(move |s, _| {
                            if g.load(Ordering::SeqCst) != mine {
                                return false;
                            }
                            on_state(s, StreamState::Refused(msg));
                            true
                        });
                        return;
                    }
                    StreamEnd::Closed | StreamEnd::Failed(_) => {
                        let why = match end {
                            StreamEnd::Failed(m) => m,
                            _ => "the stream closed".into(),
                        };
                        let wait = backoff;
                        let g = generation.clone();
                        b.post(move |s, _| {
                            if g.load(Ordering::SeqCst) == mine {
                                on_state(s, StreamState::Retrying { why, seconds: wait });
                            }
                            true
                        });
                        // Sleep in short steps, so a stream nobody watches any more ends promptly.
                        for _ in 0..wait * 10 {
                            if !live() {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        backoff = (backoff * 2).min(30);
                    }
                }
            }
        });
    }
}

#[derive(Debug, PartialEq)]
enum AfterClose {
    Reconnect,
    Other,
}

/// A clean close after `lagged` reconnects straight away (no backoff), even on a stream that
/// doesn't reopen; any other end is handled by `follow`.
fn after_close(end: &StreamEnd, lagged: bool) -> AfterClose {
    match end {
        StreamEnd::Closed if lagged => AfterClose::Reconnect,
        _ => AfterClose::Other,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum StreamState {
    Idle,
    Connecting,
    Live,
    Retrying { why: String, seconds: u64 },
    Refused(String),
}

impl StreamState {
    pub fn label(&self) -> String {
        match self {
            StreamState::Idle => String::new(),
            StreamState::Connecting => "connecting…".into(),
            StreamState::Live => "live".into(),
            StreamState::Retrying { why, seconds } => {
                format!("stream dropped ({why}); retrying in {seconds}s")
            }
            StreamState::Refused(m) => format!("stream refused: {m}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lagged_stream_reconnects() {
        assert_eq!(after_close(&StreamEnd::Closed, true), AfterClose::Reconnect);
        assert_eq!(after_close(&StreamEnd::Closed, false), AfterClose::Other);
        assert_eq!(after_close(&StreamEnd::Stopped, true), AfterClose::Other);
    }
}
