//! The environments mirage ships with, copied into a user's own library.
//!
//! The app reads and writes environments only in its library (`~/.mirage/environments`), never
//! in the repo checkout it may run from. The repo's `environments/` set is built into the app and
//! copied in: on first run, and on later versions for environments that are new or that the user
//! hasn't changed. One the user changed or deleted stays as they left it.
//!
//! `.shipped.json` in the library remembers, for each shipped environment, the digest of the
//! files last copied in. A folder whose files still have that digest is untouched, so a newer
//! shipped version may replace it; a name in the record with no folder was deleted on purpose.
//!
//! Each environment is checked and replaced holding its edit lock (beside the folder, so it
//! outlasts the swap), so an edit in progress finishes first and the check then sees it. The
//! record is saved after every copy, so a failure on a later environment doesn't forget the
//! earlier ones. Two syncs (two app starts) take turns on `.shipped.lock`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The record of what was copied in, in the library folder.
pub const RECORD: &str = ".shipped.json";

/// One shipped environment: its folder name and its files, by path relative to the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShippedEnvironment {
    pub name: String,
    pub files: BTreeMap<PathBuf, Vec<u8>>,
}

impl ShippedEnvironment {
    /// The digest of its files, as [`folder_digest`] would find them once copied.
    pub fn digest(&self) -> String {
        digest(self.files.iter().map(|(p, b)| (p.clone(), b.as_slice())))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Copied in for the first time.
    pub added: Vec<String>,
    /// Replaced by a newer shipped version (the user hadn't changed it).
    pub updated: Vec<String>,
    /// Left alone: changed by the user, deleted by the user, or a folder of theirs with the same name.
    pub kept: Vec<String>,
}

fn digest<'a>(files: impl Iterator<Item = (PathBuf, &'a [u8])>) -> String {
    let mut files: Vec<(String, &[u8])> = files.map(|(p, b)| (p.to_string_lossy().replace('\\', "/"), b)).collect();
    files.sort();
    let mut h = Sha256::new();
    for (path, bytes) in files {
        h.update((path.len() as u64).to_le_bytes());
        h.update(path.as_bytes());
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    hex::encode(h.finalize())
}

/// Every file under `folder`, by relative path, skipping hidden files and folders (an editor's
/// or mirage's own temporary files).
pub fn folder_files(folder: &Path) -> std::io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(folder).unwrap_or(&path).to_path_buf();
                out.insert(rel, std::fs::read(&path)?);
            }
        }
    }
    Ok(out)
}

/// The digest of a folder's files: the same files under the same relative paths give the same digest.
pub fn folder_digest(folder: &Path) -> std::io::Result<String> {
    let files = folder_files(folder)?;
    Ok(digest(files.iter().map(|(p, b)| (p.clone(), b.as_slice()))))
}

fn write_folder(target: &Path, env: &ShippedEnvironment) -> std::io::Result<()> {
    let parent = target.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let tmp = tempfile::Builder::new().prefix(&format!(".{}.", env.name)).tempdir_in(parent)?;
    for (rel, bytes) in &env.files {
        let path = tmp.path().join(rel);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, bytes)?;
    }
    if !target.exists() {
        return std::fs::rename(tmp.keep(), target);
    }
    // Hidden files don't count toward the digest, so an update keeps them.
    copy_hidden(target, tmp.path(), false)?;
    // Move the old folder aside, put the new one in, and only then delete the old one, so a
    // failure part-way leaves the user's folder where it was.
    let aside = tempfile::Builder::new().prefix(&format!(".{}.old.", env.name)).tempdir_in(parent)?;
    let old = aside.path().join("old");
    std::fs::rename(target, &old)?;
    if let Err(e) = std::fs::rename(tmp.path(), target) {
        std::fs::rename(&old, target)?;
        return Err(e);
    }
    Ok(())
}

/// Copy what's hidden under `from` (anything with a component starting with `.`) to the same
/// place under `to`, leaving whatever `to` already has.
fn copy_hidden(from: &Path, to: &Path, hidden: bool) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let hidden = hidden || entry.file_name().to_string_lossy().starts_with('.');
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_hidden(&entry.path(), &dest, hidden)?;
        } else if hidden && !dest.exists() {
            std::fs::create_dir_all(to)?;
            std::fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

fn read_record(root: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(root.join(RECORD)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn write_record(root: &Path, record: &BTreeMap<String, String>) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(record).map_err(std::io::Error::other)?;
    let tmp = root.join(format!("{RECORD}.{}", std::process::id()));
    std::fs::write(&tmp, text + "\n")?;
    std::fs::rename(tmp, root.join(RECORD))
}

/// Copy the shipped environments into the library at `root`, keeping what the user changed.
pub fn sync(root: &Path, shipped: &[ShippedEnvironment]) -> std::io::Result<SyncReport> {
    std::fs::create_dir_all(root)?;
    let sync_lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(root.join(".shipped.lock"))?;
    sync_lock.lock()?;
    let mut record = read_record(root);
    let mut report = SyncReport::default();
    for env in shipped {
        let target = root.join(&env.name);
        let _edits = crate::edit::lock_environment(&target)?;
        let before = record.clone();
        let new = env.digest();
        let current = if target.exists() { Some(folder_digest(&target)?) } else { None };
        let copied = record.get(&env.name).cloned();
        let fresh = match (&copied, &current) {
            // Never copied, and the name is free.
            (None, None) => Some(&mut report.added),
            // A folder of the user's that happens to be the shipped one already.
            (None, Some(cur)) if *cur == new => {
                record.insert(env.name.clone(), new.clone());
                None
            }
            // Untouched since it was copied, and a newer version ships.
            (Some(old), Some(cur)) if cur == old && *cur != new => Some(&mut report.updated),
            (Some(old), Some(cur)) if cur == old => None,
            _ => {
                report.kept.push(env.name.clone());
                None
            }
        };
        if let Some(list) = fresh {
            write_folder(&target, env)?;
            record.insert(env.name.clone(), new);
            list.push(env.name.clone());
        }
        if record != before {
            write_record(root, &record)?;
        }
    }
    write_record(root, &record)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str, yaml: &str) -> ShippedEnvironment {
        ShippedEnvironment { name: name.into(), files: BTreeMap::from([(PathBuf::from("environment.yaml"), yaml.as_bytes().to_vec()), (PathBuf::from("pages/a.html"), b"<p>a</p>".to_vec())]) }
    }

    #[test]
    fn copies_new_updates_untouched_and_keeps_what_the_user_changed_or_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("environments");
        let r = sync(&root, &[env("a", "v1"), env("b", "v1"), env("c", "v1")]).unwrap();
        assert_eq!(r.added, ["a", "b", "c"]);
        assert_eq!(std::fs::read_to_string(root.join("a/pages/a.html")).unwrap(), "<p>a</p>");

        std::fs::write(root.join("b/environment.yaml"), "mine").unwrap();
        std::fs::remove_dir_all(root.join("c")).unwrap();
        let r = sync(&root, &[env("a", "v2"), env("b", "v2"), env("c", "v2"), env("d", "v1")]).unwrap();
        assert_eq!((r.added, r.updated, r.kept), (vec!["d".to_string()], vec!["a".to_string()], vec!["b".to_string(), "c".to_string()]));
        assert_eq!(std::fs::read_to_string(root.join("a/environment.yaml")).unwrap(), "v2");
        assert_eq!(std::fs::read_to_string(root.join("b/environment.yaml")).unwrap(), "mine");
        assert!(!root.join("c").exists());

        // Nothing new: nothing changes.
        let r = sync(&root, &[env("a", "v2"), env("b", "v2"), env("c", "v2"), env("d", "v1")]).unwrap();
        assert!(r.added.is_empty() && r.updated.is_empty());
    }

    #[test]
    fn a_folder_of_the_users_with_the_same_name_stays() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("a/environment.yaml"), "theirs").unwrap();
        let r = sync(dir.path(), &[env("a", "v1")]).unwrap();
        assert_eq!(r.kept, ["a"]);
        assert_eq!(std::fs::read_to_string(dir.path().join("a/environment.yaml")).unwrap(), "theirs");
    }

    #[test]
    fn an_edit_in_progress_finishes_before_an_update_looks_and_then_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        sync(dir.path(), &[env("a", "v1")]).unwrap();
        let folder = dir.path().join("a");
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            let editor = s.spawn(|| {
                crate::edit::locked(&folder, || {
                    locked_tx.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(200)); // the update starts meanwhile
                    std::fs::write(folder.join("environment.yaml"), "edited").unwrap();
                    Ok(())
                })
                .unwrap()
            });
            locked_rx.recv().unwrap();
            let r = sync(dir.path(), &[env("a", "v2")]).unwrap();
            assert_eq!(r.kept, ["a"], "it saw the edit");
            editor.join().unwrap();
        });
        assert_eq!(std::fs::read_to_string(folder.join("environment.yaml")).unwrap(), "edited");
    }

    #[test]
    fn copies_that_succeeded_are_remembered_when_a_later_one_fails() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b"), "a file where a folder should go").unwrap();
        assert!(sync(dir.path(), &[env("a", "v1"), env("b", "v1")]).is_err());
        std::fs::remove_file(dir.path().join("b")).unwrap();
        let r = sync(dir.path(), &[env("a", "v2"), env("b", "v1")]).unwrap();
        assert_eq!((r.added, r.updated), (vec!["b".to_string()], vec!["a".to_string()]), "a was known to be ours, untouched");
    }

    #[test]
    fn hidden_files_dont_count_as_a_change() {
        let dir = tempfile::tempdir().unwrap();
        sync(dir.path(), &[env("a", "v1")]).unwrap();
        std::fs::write(dir.path().join("a/.environment.yaml.123"), "tmp").unwrap();
        std::fs::create_dir_all(dir.path().join("a/pages/.notes")).unwrap();
        std::fs::write(dir.path().join("a/pages/.notes/todo"), "mine").unwrap();
        let r = sync(dir.path(), &[env("a", "v2")]).unwrap();
        assert_eq!(r.updated, ["a"]);
        // The update keeps them, and leaves nothing of its own behind.
        assert_eq!(std::fs::read_to_string(dir.path().join("a/.environment.yaml.123")).unwrap(), "tmp");
        assert_eq!(std::fs::read_to_string(dir.path().join("a/pages/.notes/todo")).unwrap(), "mine");
        // Lock files stay (deleting one another process may hold would break the lock).
        let mut left: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| !n.ends_with(".lock")).collect();
        left.sort();
        assert_eq!(left, [RECORD, "a"]);
    }
}
