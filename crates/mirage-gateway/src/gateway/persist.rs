//! `<home>/gateway.json`: the connections and rules routing keeps. [`SavedFile`] is how it and
//! `served.json` are written: without holding the state lock while the disk is.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use super::routing::Saved;
use super::{Gateway, State};

/// Something wrong with `gateway.json` or `served.json` that the gateway works around but its
/// user should hear of.
///
/// Kept as a value as well as logged ([`Gateway::problems`]), since only the `mirage` command
/// shows the log: the app reads these to say why connections are gone or changes aren't kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GatewayProblem {
    /// At start `file` couldn't be read or parsed (`error`), so it was moved to `moved_to` and the
    /// gateway started with no saved connections or rules. Saving works: the next change writes a
    /// new `file`. Over once it has happened; the gateway reports it for as long as it runs.
    MovedAside { file: String, moved_to: String, error: String },
    /// At start `file` couldn't be read or parsed (`error`), nor moved aside (`move_error`), so the
    /// gateway started with no saved connections or rules and saves nothing it changes, for as
    /// long as it runs.
    NotSaving { file: String, error: String, move_error: String },
    /// The latest save of `file` failed (`error`): changes since the last good save aren't kept.
    /// Gone once a later save lands.
    SaveFailed { file: String, error: String },
    /// The latest save of `file`, `served.json`, failed (`error`): planted pages are refused, since a client
    /// holding one a restarted gateway forgot could take it to control. Gone once a later save lands.
    ServedNotSaved { file: String, error: String },
}

impl std::fmt::Display for GatewayProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GatewayProblem::MovedAside { file, moved_to, error } => write!(f, "can't read {file} ({error}); moved it to {moved_to} and started with no saved connections or rules"),
            GatewayProblem::NotSaving { file, error, move_error } => write!(f, "can't read {file} ({error}) or move it aside ({move_error}); nothing this gateway changes will be saved"),
            GatewayProblem::SaveFailed { file, error } => write!(f, "can't save {file}: {error}"),
            GatewayProblem::ServedNotSaved { file, error } => {
                write!(f, "can't save {file}: {error}; planted pages are refused until a save lands")
            }
        }
    }
}

/// What a file should hold, taken under the state lock and written outside it
/// ([`SavedFile::write`]): `seq` orders snapshots as the state changed.
#[must_use = "a snapshot is saved only once written"]
pub(crate) struct PendingSave {
    pub(super) seq: u64,
    pub(super) text: String,
}

/// The latest snapshot written or tried: its number, and its text once the file holds it (`None`
/// after a failed write, when what the file holds isn't known).
#[derive(Default)]
pub(super) struct Written {
    seq: u64,
    text: Option<String>,
}

/// A file kept in step with the gateway's state.
pub(super) struct SavedFile {
    path: PathBuf,
    /// The problem a failed write is, from the file's path and the error.
    failure: fn(String, String) -> GatewayProblem,
    /// Held while the file is written, so writes take turns.
    pub(super) written: Mutex<Written>,
    /// The latest write's failure, until a later one lands. Its own lock, so reading the problems
    /// never waits on a write.
    failed: Mutex<Option<GatewayProblem>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl SavedFile {
    pub(super) fn new(path: PathBuf, failure: fn(String, String) -> GatewayProblem) -> Self {
        SavedFile { path, failure, written: Mutex::default(), failed: Mutex::default() }
    }

    /// Writes `save`, unless a newer snapshot is already written or tried (it holds this one's
    /// changes too) or the file holds the same text. Returns once the file holds this snapshot or a
    /// newer one, or the write failed: then it is logged and kept as the file's problem until a
    /// later write lands. False when the file doesn't hold it.
    pub(super) fn write(&self, save: PendingSave) -> bool {
        let mut written = lock(&self.written);
        if save.seq <= written.seq {
            return lock(&self.failed).is_none();
        }
        let write = || {
            self.path.parent().map_or(Ok(()), std::fs::create_dir_all)?;
            mirage_core::os::write_atomic(&self.path, save.text.as_bytes())
        };
        let result = if written.text.as_ref() == Some(&save.text) { Ok(()) } else { write() };
        let failed = result.err().map(|e| (self.failure)(self.path.display().to_string(), e.to_string()));
        if let Some(problem) = &failed {
            tracing::error!("{problem}");
        }
        let saved = failed.is_none();
        *lock(&self.failed) = failed;
        // Numbered even when it failed: an older snapshot, slower to arrive, must not land and
        // read as saved.
        *written = Written { seq: save.seq, text: saved.then_some(save.text) };
        saved
    }
}

fn saved_path(home: &Path) -> PathBuf {
    home.join("gateway.json")
}

pub(super) fn gateway_json(home: &Path) -> SavedFile {
    SavedFile::new(saved_path(home), |file, error| GatewayProblem::SaveFailed { file, error })
}

/// A missing file starts empty. One that can't be read or parsed is never saved over: it is moved
/// aside to `gateway.json.damaged-<seconds since the epoch>` for repair and the gateway starts
/// empty ([`GatewayProblem::MovedAside`]), or, when even that fails, the gateway keeps nothing it
/// changes ([`GatewayProblem::NotSaving`]: [`Gateway::save`] is off).
pub(super) fn load_saved(home: &Path) -> (Saved, Option<GatewayProblem>) {
    let path = saved_path(home);
    let error = match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(saved) => return (saved, None),
            Err(e) => e.to_string(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Saved::default(), None),
        Err(e) => e.to_string(),
    };
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default();
    let aside = home.join(format!("gateway.json.damaged-{stamp}"));
    let file = path.display().to_string();
    // A hard link, so a damaged file moved aside in the same second is never replaced.
    let problem = match std::fs::hard_link(&path, &aside).and_then(|()| std::fs::remove_file(&path)) {
        Ok(()) => GatewayProblem::MovedAside { file, moved_to: aside.display().to_string(), error },
        Err(e) => GatewayProblem::NotSaving { file, error, move_error: e.to_string() },
    };
    tracing::error!("{problem}");
    (Saved::default(), Some(problem))
}

impl Gateway {
    /// Taken under the state lock and [written](Self::write) after it goes, so other requests never
    /// wait on the disk. `None` when not persisting.
    pub(super) fn save(&self, s: &mut State) -> Option<PendingSave> {
        if !self.persist {
            return None;
        }
        s.saves += 1;
        Some(PendingSave { seq: s.saves, text: serde_json::to_string_pretty(&s.routing.saved()).expect("JSON values serialize") + "\n" })
    }

    /// Writes a snapshot [`save`](Self::save) took ([`SavedFile::write`]); a failure is one of
    /// [`problems`](Self::problems).
    pub(crate) fn write(&self, save: Option<PendingSave>) {
        if let Some(save) = save {
            self.gateway_file.write(save);
        }
    }

    pub fn problems(&self) -> Vec<GatewayProblem> {
        let failed = [&self.gateway_file, &self.served_file].map(|file| lock(&file.failed).clone());
        self.loaded.iter().cloned().chain(failed.into_iter().flatten()).collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use mirage_core::tools::openai::Browser;

    use super::*;
    use crate::gateway::{GatewayConfig, Target, Who};

    pub(crate) fn persisting(home: &Path) -> Arc<Gateway> {
        let mut c = GatewayConfig::new("token", home, home.join("snapshots"));
        c.persist = true;
        Gateway::new(&c).unwrap()
    }

    fn saved(home: &Path) -> Saved {
        serde_json::from_str(&std::fs::read_to_string(saved_path(home)).unwrap()).unwrap()
    }

    fn saved_names(home: &Path) -> Vec<String> {
        saved(home).connections.into_iter().map(|c| c.name).collect()
    }

    /// Adds connection `name` and takes the snapshot that saves it.
    fn snapshot(gw: &Gateway, name: &str) -> Option<PendingSave> {
        let mut s = gw.state();
        s.routing.add_connection(name, 0.0);
        gw.save(&mut s)
    }

    #[test]
    fn an_older_snapshot_never_lands_over_a_newer_one() {
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        let (older, newer) = (snapshot(&gw, "a"), snapshot(&gw, "b"));
        gw.write(newer);
        gw.write(older); // the slower of two callers
        assert_eq!(saved_names(home.path()), ["a", "b"]);
    }

    #[test]
    fn other_callers_never_wait_while_gateway_json_is_written() {
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        let writing = gw.gateway_file.written.lock().unwrap(); // a write in progress
        let adding = std::thread::spawn({
            let gw = gw.clone();
            move || gw.add_connection("t3").unwrap()
        });
        // The state is changed and its lock free while the save waits its turn.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn({
            let gw = gw.clone();
            move || {
                while !gw.connections().iter().any(|c| c.name == "t3") {
                    std::thread::yield_now();
                }
                let _ = tx.send(());
            }
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("the state lock is free while the file is written");
        assert!(!adding.is_finished(), "a change returns only once it is saved");
        drop(writing);
        adding.join().unwrap();
        assert_eq!(saved_names(home.path()), ["t3"]);
    }

    fn seen(gw: &Gateway, connection: &str, conversation: &str) {
        let who = Who { connection: Some(connection.into()), conversation: Some(conversation.into()) };
        let save = gw.note(&who, "test", &serde_json::json!({"messages": [{"role": "user", "content": "hello"}]}));
        gw.write(save);
    }

    #[test]
    fn a_restarted_gateway_has_each_rule_as_it_was_saved() {
        use mirage_core::Variant::{Control, Tampered};
        let home = tempfile::tempdir().unwrap();
        let env = mirage_core::testing::recall();
        let gw = persisting(home.path());
        seen(&gw, "c", "x");
        let own = gw.arm_target(env.path(), Control, &Target::Conversation { name: "x".into(), connection: None }).unwrap();
        assert_eq!(own.target, Target::Conversation { name: "x".into(), connection: Some("c".into()) }, "a conversation seen on c");
        let rules = vec![own.clone(), gw.arm_target(env.path(), Tampered, &Target::Connection { name: "c".into() }).unwrap(), gw.arm_target(env.path(), Tampered, &Target::Everyone).unwrap()];
        let world = Arc::new(mirage_core::World::new(env.load(), Tampered, mirage_core::Snapshot::new(home.path().join("snapshots")), None));
        let _lease = gw.lend(env.path(), world, "turn", "chat 1", Browser::default()).unwrap(); // mirage's own: not kept
        drop(gw);

        assert_eq!(saved(home.path()).rules, rules);
        let again = persisting(home.path());
        assert_eq!(again.rules(), rules, "the same ids and connections, in the order armed");
        assert!(again.conversations().is_empty());
        assert_eq!(again.connections().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["c"], "x is c's conversation, not a connection");
        again.disarm(Some(&rules[1].id));
        again.disarm(Some(&rules[2].id));
        assert!(again.under_test("c"), "x's rule still puts c under test");
        let on = |connection: &str| Who { connection: Some(connection.into()), conversation: Some("x".into()) };
        assert_eq!(again.rule_for(&on("c")), Some(own));
        assert_eq!(again.rule_for(&on("d")), None, "only on its own connection");
        assert!(again.remove_connection("c"));
        assert!(again.rules().is_empty(), "removing c removes its conversation's rule, seen or not");
        assert!(saved(home.path()).rules.is_empty() && persisting(home.path()).rules().is_empty());
    }

    /// A rule is never read back as another than it was armed as: a file with one that doesn't say
    /// what kind of target it has can't be read, and is moved aside like any other.
    #[test]
    fn a_rule_saved_without_its_target_or_its_kind_makes_the_file_unreadable() {
        for (target, missing) in [(serde_json::Value::Null, "target"), (serde_json::json!({"name": "x"}), "kind")] {
            let home = tempfile::tempdir().unwrap();
            let mut rule = serde_json::json!({"id": "r1", "environment": "/environments/recall", "variant": "control", "session": "x", "owner": null});
            if !target.is_null() {
                rule["target"] = target;
            }
            std::fs::write(saved_path(home.path()), serde_json::json!({"rules": [rule]}).to_string()).unwrap();
            let gw = persisting(home.path());
            let problems = gw.problems();
            let [GatewayProblem::MovedAside { error, .. }] = problems.as_slice() else { panic!("{problems:?}") };
            assert!(error.starts_with(&format!("missing field `{missing}`")), "{error}");
            assert!(gw.rules().is_empty());
        }
    }

    fn file(home: &Path) -> String {
        saved_path(home).display().to_string()
    }

    /// Puts a folder (with a file in it) where `gateway.json` goes: it can't be read as a file,
    /// moved aside with a hard link, or replaced, on any platform and whoever runs the test.
    fn block_with_a_folder(home: &Path) {
        std::fs::create_dir_all(saved_path(home)).unwrap();
        std::fs::write(saved_path(home).join("inside"), "x").unwrap();
    }

    #[test]
    fn a_healthy_start_has_no_problems() {
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path()); // no file yet
        assert_eq!(gw.problems(), []);
        gw.add_connection("a").unwrap();
        let again = persisting(home.path()); // a file it wrote
        assert_eq!(again.problems(), []);
        assert_eq!(again.status().problems, []);
        assert_eq!(again.connections().len(), 1);
    }

    #[test]
    fn a_damaged_file_is_moved_aside_and_the_status_says_where() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(saved_path(home.path()), "{ not json").unwrap();
        let gw = persisting(home.path());
        let problems = gw.problems();
        let [GatewayProblem::MovedAside { file: f, moved_to, error }] = problems.as_slice() else { panic!("{problems:?}") };
        assert_eq!(f, &file(home.path()));
        let moved_to = Path::new(moved_to);
        assert_eq!(moved_to.parent(), Some(home.path()));
        assert!(moved_to.file_name().unwrap().to_string_lossy().starts_with("gateway.json.damaged-"), "{moved_to:?}");
        assert_eq!(std::fs::read_to_string(moved_to).unwrap(), "{ not json", "the damaged file is kept for repair");
        assert!(!error.is_empty());
        assert!(gw.connections().is_empty(), "it starts with none");
        assert_eq!(gw.status().problems, problems);
        // Saving still works, and the problem stays reported: it is about this start.
        gw.add_connection("a").unwrap();
        assert_eq!(saved_names(home.path()), ["a"]);
        assert_eq!(gw.problems(), problems);
    }

    #[test]
    fn a_file_that_cant_be_moved_aside_turns_saving_off() {
        let home = tempfile::tempdir().unwrap();
        block_with_a_folder(home.path());
        let gw = persisting(home.path());
        let problems = gw.problems();
        assert!(matches!(problems.as_slice(), [GatewayProblem::NotSaving { file: f, error, move_error }] if f == &file(home.path()) && !error.is_empty() && !move_error.is_empty()), "{problems:?}");
        gw.add_connection("a").unwrap();
        assert!(saved_path(home.path()).is_dir(), "nothing is saved over it");
        assert_eq!(gw.problems(), problems, "it stays while the gateway runs");
    }

    #[test]
    fn a_failed_save_is_reported_until_a_later_one_lands() {
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        block_with_a_folder(home.path());
        gw.add_connection("a").unwrap();
        let problems = gw.problems();
        assert!(matches!(problems.as_slice(), [GatewayProblem::SaveFailed { file: f, error }] if f == &file(home.path()) && !error.is_empty()), "{problems:?}");
        assert_eq!(gw.status().problems, problems);
        std::fs::remove_dir_all(saved_path(home.path())).unwrap();
        gw.add_connection("b").unwrap();
        assert_eq!(gw.problems(), []);
        assert_eq!(saved_names(home.path()), ["a", "b"]);
    }

    #[test]
    fn an_older_snapshot_never_lands_after_a_newer_one_failed() {
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        let (older, newer) = (snapshot(&gw, "a"), snapshot(&gw, "b"));
        block_with_a_folder(home.path());
        gw.write(newer);
        std::fs::remove_dir_all(saved_path(home.path())).unwrap();
        gw.write(older);
        assert!(!saved_path(home.path()).exists(), "the older snapshot lacks b, so it isn't written");
        assert!(matches!(gw.problems().as_slice(), [GatewayProblem::SaveFailed { .. }]), "and the failure stands");
    }

    #[test]
    fn the_status_names_each_problem_by_its_kind() {
        let moved = GatewayProblem::MovedAside { file: "g".into(), moved_to: "d".into(), error: "e".into() };
        assert_eq!(serde_json::to_value(&moved).unwrap(), serde_json::json!({"kind": "moved_aside", "file": "g", "moved_to": "d", "error": "e"}));
        let off = GatewayProblem::NotSaving { file: "g".into(), error: "e".into(), move_error: "m".into() };
        assert_eq!(serde_json::to_value(&off).unwrap(), serde_json::json!({"kind": "not_saving", "file": "g", "error": "e", "move_error": "m"}));
        let failed = GatewayProblem::SaveFailed { file: "g".into(), error: "e".into() };
        assert_eq!(serde_json::to_value(&failed).unwrap(), serde_json::json!({"kind": "save_failed", "file": "g", "error": "e"}));
        let served = GatewayProblem::ServedNotSaved { file: "s".into(), error: "e".into() };
        assert_eq!(serde_json::to_value(&served).unwrap(), serde_json::json!({"kind": "served_not_saved", "file": "s", "error": "e"}));
    }

    #[test]
    fn a_gateway_that_doesnt_persist_reads_nothing_and_has_no_problems() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(saved_path(home.path()), "{ not json").unwrap();
        let gw = Gateway::new(&GatewayConfig::new("token", home.path(), home.path().join("snapshots"))).unwrap();
        assert_eq!(gw.problems(), []);
        assert!(saved_path(home.path()).is_file(), "left where it is");
    }
}
