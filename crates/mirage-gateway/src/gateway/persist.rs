//! What `<home>/gateway.json` keeps (the connections and the rules a user armed), saving it
//! without holding the state lock while the disk is written, and what went wrong reading or
//! saving it ([`GatewayProblem`]).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Connection, Gateway, Rule, State};

/// What `<home>/gateway.json` keeps.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Saved {
    #[serde(default)]
    pub(super) connections: Vec<Connection>,
    #[serde(default)]
    pub(super) rules: Vec<Rule>,
}

/// Something wrong with `gateway.json` that the gateway works around but its user should hear of.
///
/// The gateway logs each one, and also keeps it as a value ([`Gateway::problems`], the control
/// API's status), since only the `mirage` command shows the log: the app reads these to say why
/// connections are gone or changes aren't kept. Paths are absolute, as the gateway was given its home.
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
}

impl std::fmt::Display for GatewayProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GatewayProblem::MovedAside { file, moved_to, error } => write!(f, "can't read {file} ({error}); moved it to {moved_to} and started with no saved connections or rules"),
            GatewayProblem::NotSaving { file, error, move_error } => write!(f, "can't read {file} ({error}) or move it aside ({move_error}); nothing this gateway changes will be saved"),
            GatewayProblem::SaveFailed { file, error } => write!(f, "can't save {file}: {error}"),
        }
    }
}

/// What `gateway.json` should hold, taken under the state lock and written outside it
/// ([`Gateway::write`]): `seq` orders snapshots as the state changed.
#[must_use = "a snapshot is saved only once written"]
pub(crate) struct PendingSave {
    seq: u64,
    text: String,
}

/// The latest snapshot written or tried: its number, and its text once `gateway.json` holds it
/// (`None` after a failed write, when what the file holds isn't known).
#[derive(Default)]
pub(super) struct Written {
    seq: u64,
    text: Option<String>,
}

fn saved_path(home: &Path) -> PathBuf {
    home.join("gateway.json")
}

/// What `<home>/gateway.json` holds, and what went wrong reading it.
///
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
    /// The connections and the user's rules as `gateway.json` keeps them, when persisting: take it
    /// under the state lock, then [`write`](Self::write) it after letting the lock go, so other
    /// requests never wait on the disk.
    pub(super) fn save(&self, s: &mut State) -> Option<PendingSave> {
        if !self.persist {
            return None;
        }
        s.saves += 1;
        let saved = Saved { connections: s.connections.values().cloned().collect(), rules: s.rules.iter().filter(|r| r.owner.is_none()).cloned().collect() };
        Some(PendingSave { seq: s.saves, text: serde_json::to_string_pretty(&saved).expect("JSON values serialize") + "\n" })
    }

    /// Writes a snapshot [`save`](Self::save) took, unless a newer one is already written or
    /// tried (it holds this one's changes too) or the file holds the same text. Returns once the
    /// file holds this snapshot or a newer one, or the write failed: then it is logged and kept as
    /// [`GatewayProblem::SaveFailed`] until a later write lands.
    pub(crate) fn write(&self, save: Option<PendingSave>) {
        let Some(save) = save else { return };
        let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        if save.seq <= written.seq {
            return;
        }
        if written.text.as_deref() != Some(save.text.as_str()) {
            let path = saved_path(&self.home);
            if let Err(e) = std::fs::create_dir_all(&self.home).and_then(|()| mirage_core::os::write_atomic(&path, save.text.as_bytes())) {
                let problem = GatewayProblem::SaveFailed { file: path.display().to_string(), error: e.to_string() };
                tracing::error!("{problem}");
                *self.save_failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(problem);
                // An older snapshot, slower to arrive, must not land and read as saved.
                *written = Written { seq: save.seq, text: None };
                return;
            }
        }
        *self.save_failed.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *written = Written { seq: save.seq, text: Some(save.text) };
    }

    /// What is wrong with `gateway.json` now: what its start found ([`GatewayProblem::MovedAside`]
    /// or [`GatewayProblem::NotSaving`]), then a save that failed and hasn't been followed by one
    /// that landed. Empty when the gateway doesn't persist.
    pub fn problems(&self) -> Vec<GatewayProblem> {
        let failed = self.save_failed.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.loaded.iter().cloned().chain(failed).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::gateway::GatewayConfig;

    fn persisting(home: &Path) -> Arc<Gateway> {
        let mut c = GatewayConfig::new("token", home, home.join("snapshots"));
        c.persist = true;
        Gateway::new(&c).unwrap()
    }

    fn saved_names(home: &Path) -> Vec<String> {
        let saved: Saved = serde_json::from_str(&std::fs::read_to_string(saved_path(home)).unwrap()).unwrap();
        saved.connections.into_iter().map(|c| c.name).collect()
    }

    #[test]
    fn an_older_snapshot_never_lands_over_a_newer_one() {
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        let older = {
            let mut s = gw.state();
            s.connections.insert("a".into(), Connection { name: "a".into(), created: 0.0 });
            gw.save(&mut s)
        };
        let newer = {
            let mut s = gw.state();
            s.connections.insert("b".into(), Connection { name: "b".into(), created: 0.0 });
            gw.save(&mut s)
        };
        gw.write(newer);
        gw.write(older); // the slower of two callers
        assert_eq!(saved_names(home.path()), ["a", "b"]);
    }

    #[test]
    fn other_callers_never_wait_while_gateway_json_is_written() {
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        let writing = gw.written.lock().unwrap(); // a write in progress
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
        let snapshot = |name: &str| {
            let mut s = gw.state();
            s.connections.insert(name.into(), Connection { name: name.into(), created: 0.0 });
            gw.save(&mut s)
        };
        let (older, newer) = (snapshot("a"), snapshot("b"));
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
