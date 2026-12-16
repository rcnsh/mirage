//! Work off the UI thread. A [`Bridge`] runs a blocking engine call on a worker and hands the
//! result back to the UI thread through `AppHandle::update_if`, so the view never waits. It also
//! follows a chat's or a job's updates for as long as a screen shows it. Scenes and unit tests
//! have no bridge, so nothing they do reaches the engine.
//!
//! Calls share a small pool of workers ([`Pool`]): at most [`WORKERS`] threads, the rest queued,
//! so a burst of refreshes can't start a thread each. Every call ends in its completion, even one
//! that never got a worker (it gets an error), so a screen's busy flag always comes down.
//!
//! A reply can land after the screen moved on (another row, another folder, a restarted
//! gateway). Screens guard those reads with a [`Generation`]: bump it when what is shown
//! changes, and [`State::net_for`](crate::state::State::net_for) drops a reply taken under an
//! older one.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use mirage_chat::ChatEvent;
use rune::{AppHandle, Tx};

use crate::backend::Backend;
use crate::backend::jobs::JobInfo;
use crate::state::State;

/// A change to apply on the UI thread; returns whether the view needs rebuilding.
pub type Update = Box<dyn FnOnce(&mut State, &mut Tx) -> bool + Send>;

/// The most engine calls running at once; more wait their turn.
pub const WORKERS: usize = 8;

/// How long an idle worker waits for another call before it ends.
const IDLE: Duration = Duration::from_secs(30);

/// A queued call: run with `None`, or told with `Some(why)` that it will never run, in which case
/// it reports that through its completion.
type Job = Box<dyn FnOnce(Option<String>) + Send>;

/// Starts a named thread (tests inject one that refuses).
type Spawn = Arc<dyn Fn(&str, Box<dyn FnOnce() + Send>) -> std::io::Result<()> + Send + Sync>;

fn spawn_thread() -> Spawn {
    Arc::new(|name, f| std::thread::Builder::new().name(name.into()).spawn(f).map(|_| ()))
}

/// A counter a screen bumps each time what a selection-dependent read is for changes (the row
/// shown, the library, the gateway): a reply taken under an older value is for something no
/// longer on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Generation(u64);

impl Generation {
    /// Moves on, and returns the new value.
    pub fn bump(&mut self) -> Generation {
        self.0 += 1;
        *self
    }
}

/// The bounded set of worker threads engine calls run on.
pub struct Pool {
    max: usize,
    spawn: Spawn,
    state: Mutex<PoolState>,
    ready: Condvar,
}

#[derive(Default)]
struct PoolState {
    queue: VecDeque<Job>,
    threads: usize,
    idle: usize,
}

impl Pool {
    pub fn new(max: usize) -> Arc<Pool> {
        Pool::with_spawn(max, spawn_thread())
    }

    fn with_spawn(max: usize, spawn: Spawn) -> Arc<Pool> {
        Arc::new(Pool { max: max.max(1), spawn, state: Mutex::new(PoolState::default()), ready: Condvar::new() })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queues `job` for a worker, starting one if none is free and there is room. When no worker
    /// can start and none is left to take the queue, every queued job is told why.
    fn submit(self: &Arc<Self>, job: Job) {
        let mut st = self.lock();
        st.queue.push_back(job);
        // A worker counts as idle until it wakes and takes a job, so several calls queued back to
        // back all see it: only as many as there are idle workers go to them, the rest get their own.
        if st.queue.len() <= st.idle {
            drop(st);
            self.ready.notify_one();
            return;
        }
        self.ready.notify_all();
        if st.threads >= self.max {
            return; // a running worker takes it next
        }
        st.threads += 1;
        drop(st);
        let me = self.clone();
        if let Err(e) = (self.spawn)("mirage-call", Box::new(move || me.work())) {
            let mut st = self.lock();
            st.threads -= 1;
            let stranded: Vec<Job> = if st.threads == 0 { st.queue.drain(..).collect() } else { Vec::new() };
            drop(st);
            let why = format!("couldn't start a worker thread: {e}");
            for job in stranded {
                job(Some(why.clone()));
            }
        }
    }

    fn work(&self) {
        loop {
            let job = {
                let mut st = self.lock();
                loop {
                    if let Some(job) = st.queue.pop_front() {
                        break job;
                    }
                    st.idle += 1;
                    let (next, wait) = self.ready.wait_timeout(st, IDLE).unwrap_or_else(|e| e.into_inner());
                    st = next;
                    st.idle -= 1;
                    if wait.timed_out() && st.queue.is_empty() {
                        st.threads -= 1;
                        return;
                    }
                }
            };
            job(None);
        }
    }
}

/// Where calls run: the pool, or (tests) a list the test runs by hand, in any order.
#[derive(Clone)]
enum Exec {
    Pool(Arc<Pool>),
    Held(Held),
}

/// Calls a test holds instead of running: it runs them in the order it likes, so a reply can
/// land after a later one, or fail as if no worker started.
#[derive(Clone, Default)]
pub struct Held(Arc<Mutex<Vec<Job>>>);

impl Held {
    fn jobs(&self) -> std::sync::MutexGuard<'_, Vec<Job>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Calls waiting.
    pub fn len(&self) -> usize {
        self.jobs().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Runs the call made `i`-th among those waiting (0: the oldest), here and now.
    pub fn run(&self, i: usize) {
        let job = self.jobs().remove(i);
        job(None);
    }

    /// Runs every waiting call, oldest first, including ones they make.
    pub fn run_all(&self) {
        while !self.is_empty() {
            self.run(0);
        }
    }

    /// Ends call `i` as if no worker could start for it.
    pub fn refuse(&self, i: usize, why: &str) {
        let job = self.jobs().remove(i);
        job(Some(why.to_owned()));
    }
}

#[derive(Clone)]
pub struct Bridge {
    pub backend: Backend,
    post: Arc<dyn Fn(Update) + Send + Sync>,
    exec: Exec,
    /// Starts the threads that follow a chat or a job.
    streams: Spawn,
    /// The app, for window and Dock requests (None in tests driven by hand).
    pub app: Option<AppHandle<State>>,
}

impl Bridge {
    pub fn new(backend: Backend, handle: AppHandle<State>) -> Bridge {
        let poster = handle.clone();
        Bridge { backend, post: Arc::new(move |u: Update| poster.update_if(move |s, tx| u(s, tx))), exec: Exec::Pool(Pool::new(WORKERS)), streams: spawn_thread(), app: Some(handle) }
    }

    /// A bridge whose updates go to `sink` and whose calls wait in the returned [`Held`] until the
    /// test runs them.
    pub fn held(backend: Backend, sink: impl Fn(Update) + Send + Sync + 'static) -> (Bridge, Held) {
        let held = Held::default();
        (Bridge { backend, post: Arc::new(sink), exec: Exec::Held(held.clone()), streams: spawn_thread(), app: None }, held)
    }

    /// The same bridge, except that no thread to follow a chat or a job can start (`why`), for
    /// a test of what the screen says then.
    pub fn refusing_streams(mut self, why: &str) -> Bridge {
        let why = why.to_owned();
        self.streams = Arc::new(move |_, _| Err(std::io::Error::other(why.clone())));
        self
    }

    /// Runs `follow` on a thread of its own; when none can start, the stream is refused with why.
    fn stream(&self, name: &str, generation: &Arc<AtomicU64>, mine: u64, on_state: fn(&mut State, StreamState), follow: impl FnOnce() + Send + 'static) {
        if let Err(e) = (self.streams)(name, Box::new(follow)) {
            let why = format!("couldn't start a thread to follow it: {e}");
            self.post_live(generation, mine, move |s, _| on_state(s, StreamState::Refused(why)));
        }
    }

    pub fn post(&self, f: impl FnOnce(&mut State, &mut Tx) -> bool + Send + 'static) {
        (self.post)(Box::new(f));
    }

    /// Runs `work` on a worker, then `done` with its result on the UI thread. A call that never
    /// gets a worker still ends in `done`, with the reason as its error.
    pub fn run<R: Send + 'static>(&self, work: impl FnOnce(&Backend) -> Result<R, String> + Send + 'static, done: impl FnOnce(&mut State, &mut Tx, Result<R, String>) + Send + 'static) {
        let b = self.clone();
        let job: Job = Box::new(move |refused: Option<String>| {
            // A call that panics still answers, and its worker lives to take the next one.
            let r = match refused {
                None => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&b.backend))).unwrap_or_else(|_| Err("the call failed unexpectedly (it panicked); see the log".into())),
                Some(why) => Err(why),
            };
            b.post(move |s, tx| {
                done(s, tx, r);
                true
            });
        });
        match &self.exec {
            Exec::Pool(pool) => pool.submit(job),
            Exec::Held(held) => held.jobs().push(job),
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

    /// Follows a chat for as long as `generation` holds `mine`: [`ChatEvent::Chat`] with the
    /// whole chat first, then [`ChatEvent::Node`] per change, each to `on_event` on the UI thread;
    /// the chat again when another process changed the file, [`ChatEvent::Unsaved`] when a turn's
    /// end couldn't be saved, and [`ChatEvent::Gone`] once the chat is deleted, after which it stops. When the engine replaces
    /// its chat service (a new snapshot folder), it subscribes again.
    pub fn follow_chat(&self, id: String, generation: Arc<AtomicU64>, mine: u64, on_event: fn(&mut State, &mut Tx, ChatEvent), on_state: fn(&mut State, StreamState)) {
        let (b, g) = (self.clone(), generation.clone());
        self.stream("mirage-chat-stream", &g, mine, on_state, move || {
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
                        let gone = matches!(event, ChatEvent::Gone(_));
                        b.post_live(&generation, mine, move |s, tx| on_event(s, tx, event));
                        if gone {
                            return; // nothing comes after
                        }
                    }
                }
            }
        });
    }

    /// Follows a job's output from its first line: a [`JobEvent::Line`] per line, then
    /// [`JobEvent::End`] when it ends, while `generation` holds `mine`.
    pub fn follow_job(&self, id: String, generation: Arc<AtomicU64>, mine: u64, on_event: fn(&mut State, JobEvent), on_state: fn(&mut State, StreamState)) {
        let (b, g) = (self.clone(), generation.clone());
        self.stream("mirage-job-stream", &g, mine, on_state, move || {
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
                    b.post_live(&generation, mine, move |s, _| on_event(s, JobEvent::Line(n, line)));
                }
                if let Some(job) = tail.ended {
                    b.post_live(&generation, mine, move |s, _| on_event(s, JobEvent::End(Box::new(job))));
                    return;
                }
                b.backend.wait_job(&mut tail.changed, Duration::from_millis(500));
            }
        });
    }
}

/// What a followed job says: an output line with its number, or that it ended, as it ended.
#[derive(Clone, Debug, PartialEq)]
pub enum JobEvent {
    Line(u64, String),
    End(Box<JobInfo>),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn job(tx: mpsc::Sender<Option<String>>) -> Job {
        Box::new(move |refused| tx.send(refused).unwrap())
    }

    #[test]
    fn a_pool_runs_every_call_on_at_most_its_workers() {
        let started = Arc::new(AtomicU64::new(0));
        let counter = started.clone();
        let pool = Pool::with_spawn(
            2,
            Arc::new(move |_, f| {
                counter.fetch_add(1, Ordering::SeqCst);
                std::thread::Builder::new().spawn(f).map(|_| ())
            }),
        );
        let (tx, rx) = mpsc::channel();
        for _ in 0..20 {
            pool.submit(job(tx.clone()));
        }
        for _ in 0..20 {
            assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), None, "every call runs");
        }
        assert!(started.load(Ordering::SeqCst) <= 2, "{} threads for 20 calls", started.load(Ordering::SeqCst));
    }

    /// Calls queued back to back don't all count on the one idle worker: a quick call never waits
    /// behind a slow one while the pool has room.
    #[test]
    fn a_quick_call_never_waits_behind_a_slow_one_for_the_one_idle_worker() {
        let pool = Pool::new(4);
        let (tx, rx) = mpsc::channel();
        pool.submit(job(tx.clone()));
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // Until its worker is idle, waiting for the next call: the case this test is about.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while pool.lock().idle == 0 {
            assert!(std::time::Instant::now() < deadline, "the worker never went idle");
            std::thread::yield_now();
        }
        assert_eq!(pool.lock().threads, 1);
        let (release, held) = mpsc::channel::<()>();
        pool.submit(Box::new(move |_| {
            let _ = held.recv_timeout(Duration::from_secs(10));
        }));
        pool.submit(job(tx));
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).expect("the quick call ran while the slow one was held"), None);
        release.send(()).unwrap();
    }

    #[test]
    fn a_call_no_worker_can_take_still_completes_with_why() {
        let pool = Pool::with_spawn(4, Arc::new(|_, _| Err(std::io::Error::other("no threads left"))));
        let (tx, rx) = mpsc::channel();
        pool.submit(job(tx.clone()));
        pool.submit(job(tx));
        for _ in 0..2 {
            let why = rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(why.as_deref().is_some_and(|w| w.contains("no threads left")), "{why:?}");
        }
        assert_eq!(pool.lock().threads, 0);
        assert!(pool.lock().queue.is_empty(), "nothing is left waiting for a worker that never comes");
    }
}
