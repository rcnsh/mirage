//! What `<home>/gateway.json` keeps (the connections and the rules a user armed), and saving it
//! without holding the state lock while the disk is written.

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

/// What `gateway.json` should hold, taken under the state lock and written outside it
/// ([`Gateway::write`]): `seq` orders snapshots as the state changed.
#[must_use = "a snapshot is saved only once written"]
pub(crate) struct PendingSave {
    seq: u64,
    text: String,
}

/// The snapshot `gateway.json` holds: its number and text.
#[derive(Default)]
pub(super) struct Written {
    seq: u64,
    text: Option<String>,
}

fn saved_path(home: &Path) -> PathBuf {
    home.join("gateway.json")
}

/// What `<home>/gateway.json` holds, and whether the gateway may save over it.
///
/// A missing file starts empty. One that can't be read or parsed is never saved over: it is moved
/// aside to `gateway.json.damaged-<seconds since the epoch>` for repair and the gateway starts
/// empty, or, when even that fails, the gateway keeps nothing it changes ([`Gateway::save`] is off).
pub(super) fn load_saved(home: &Path) -> (Saved, bool) {
    let path = saved_path(home);
    let why = match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(saved) => return (saved, true),
            Err(e) => e.to_string(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Saved::default(), true),
        Err(e) => e.to_string(),
    };
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default();
    let aside = home.join(format!("gateway.json.damaged-{stamp}"));
    // A hard link, so a damaged file moved aside in the same second is never replaced.
    match std::fs::hard_link(&path, &aside).and_then(|()| std::fs::remove_file(&path)) {
        Ok(()) => {
            tracing::error!("can't read {} ({why}); moved it to {} and started with no saved connections or rules", path.display(), aside.display());
            (Saved::default(), true)
        }
        Err(e) => {
            tracing::error!("can't read {} ({why}) or move it aside ({e}); nothing this gateway changes will be saved", path.display());
            (Saved::default(), false)
        }
    }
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

    /// Writes a snapshot [`save`](Self::save) took, unless a newer one is already written (it
    /// holds this one's changes too) or the file holds the same text. Returns once the file holds
    /// this snapshot or a newer one, or the write failed (logged).
    pub(crate) fn write(&self, save: Option<PendingSave>) {
        let Some(save) = save else { return };
        let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        if save.seq <= written.seq {
            return;
        }
        if written.text.as_deref() != Some(save.text.as_str()) {
            let path = saved_path(&self.home);
            if let Err(e) = std::fs::create_dir_all(&self.home).and_then(|()| mirage_core::os::write_atomic(&path, save.text.as_bytes())) {
                tracing::error!("can't save {}: {e}", path.display());
                return;
            }
        }
        *written = Written { seq: save.seq, text: Some(save.text) };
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
}
