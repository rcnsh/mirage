//! Copies the shipped environments into the user's library, keeping what the user changed.
//!
//! A folder whose files still have the digest [`RECORD`] holds for it is untouched and may be
//! replaced or removed; a recorded name with no folder was deleted on purpose.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub const RECORD: &str = ".shipped.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShippedEnvironment {
    pub name: String,
    /// By path relative to the folder.
    pub files: BTreeMap<PathBuf, Vec<u8>>,
}

impl ShippedEnvironment {
    /// Equal to [`folder_digest`] of the copy.
    pub fn digest(&self) -> String {
        digest(&self.files)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    /// Changed or deleted by the user, or a folder of theirs with the same name.
    pub kept: Vec<String>,
    pub removed: Vec<String>,
}

fn digest(files: &BTreeMap<PathBuf, Vec<u8>>) -> String {
    let mut files: Vec<(String, &Vec<u8>)> = files.iter().map(|(p, b)| (p.to_string_lossy().replace('\\', "/"), b)).collect();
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

/// Skips hidden files and folders (an editor's or mirage's own temporary files).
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

pub fn folder_digest(folder: &Path) -> std::io::Result<String> {
    Ok(digest(&folder_files(folder)?))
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
    // Old folder aside before the new one goes in, so a failure part-way restores it.
    let aside = tempfile::Builder::new().prefix(&format!(".{}.old.", env.name)).tempdir_in(parent)?;
    let old = aside.path().join("old");
    std::fs::rename(target, &old)?;
    if let Err(e) = std::fs::rename(tmp.path(), target) {
        std::fs::rename(&old, target)?;
        return Err(e);
    }
    Ok(())
}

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

/// One that can't be read is an error, never an empty one: what the user deleted would come back and what they
/// left alone would stop being updated.
fn read_record(root: &Path) -> std::io::Result<BTreeMap<String, String>> {
    let path = root.join(RECORD);
    let read = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        read => read.and_then(|text| Ok(serde_json::from_str(&text)?)),
    };
    read.map_err(|e| {
        let why = format!(
            "can't read {}, the record of which environments Mirage copied here: {e}. Nothing was changed. Fix the file, or delete it to start a new one: the shipped environments you deleted then come back, and older copies stay as they are",
            path.display()
        );
        std::io::Error::new(e.kind(), why)
    })
}

fn write_record(root: &Path, record: &BTreeMap<String, String>) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(record).map_err(std::io::Error::other)?;
    crate::os::write_atomic(&root.join(RECORD), (text + "\n").as_bytes())
}

/// Moved aside in one step, so the library never lists half of it.
fn remove_folder(target: &Path, name: &str) -> std::io::Result<()> {
    let parent = target.parent().unwrap_or(Path::new("."));
    let aside = tempfile::Builder::new().prefix(&format!(".{name}.old.")).tempdir_in(parent)?;
    std::fs::rename(target, aside.path().join("old"))
}

/// The record is a file a user can edit, and a name that leads elsewhere (`..`, a path) must not
/// pick what gets removed.
fn is_folder_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!((parts.next(), parts.next()), (Some(std::path::Component::Normal(part)), None) if part == std::ffi::OsStr::new(name))
}

fn retire(root: &Path, name: &str, copied: &str, report: &mut SyncReport) -> std::io::Result<()> {
    let target = root.join(name);
    if !is_folder_name(name) || !target.is_dir() {
        return Ok(());
    }
    let _edits = crate::edit::lock_environment(&target)?;
    if !target.is_dir() {
        return Ok(());
    }
    if folder_digest(&target)? != copied {
        report.kept.push(name.to_owned());
        return Ok(());
    }
    remove_folder(&target, name)?;
    report.removed.push(name.to_owned());
    Ok(())
}

/// A failed removal leaves its name for the next start and doesn't stop the others.
fn retire_unshipped(root: &Path, shipped: &[ShippedEnvironment], record: &mut BTreeMap<String, String>, report: &mut SyncReport) -> std::io::Result<()> {
    let unshipped: Vec<(String, String)> = record.iter().filter(|(name, _)| !shipped.iter().any(|env| env.name == **name)).map(|(n, d)| (n.clone(), d.clone())).collect();
    let mut failed = None;
    for (name, copied) in unshipped {
        match retire(root, &name, &copied, report) {
            Ok(()) => {
                record.remove(&name);
                write_record(root, record)?;
            }
            Err(e) => failed = failed.or(Some(e)),
        }
    }
    failed.map_or(Ok(()), Err)
}

pub fn sync(root: &Path, shipped: &[ShippedEnvironment]) -> std::io::Result<SyncReport> {
    std::fs::create_dir_all(root)?;
    let sync_lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(root.join(".shipped.lock"))?;
    sync_lock.lock()?;
    let mut record = read_record(root)?;
    let mut report = SyncReport::default();
    for env in shipped {
        let target = root.join(&env.name);
        let _edits = crate::edit::lock_environment(&target)?;
        let before = record.clone();
        let new = env.digest();
        let current = if target.exists() { Some(folder_digest(&target)?) } else { None };
        let copied = record.get(&env.name).cloned();
        let fresh = match (&copied, &current) {
            (None, None) => Some(&mut report.added),
            // A folder of the user's that happens to be the shipped one already.
            (None, Some(cur)) if *cur == new => {
                record.insert(env.name.clone(), new.clone());
                None
            }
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
    retire_unshipped(root, shipped, &mut record, &mut report)?;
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

    /// `a` synced, then synced again to `shipped` while an edit to it is still being written.
    fn synced_during_an_edit(shipped: &[ShippedEnvironment]) -> SyncReport {
        let dir = tempfile::tempdir().unwrap();
        sync(dir.path(), &[env("a", "v1")]).unwrap();
        let folder = dir.path().join("a");
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let report = std::thread::scope(|s| {
            s.spawn(|| {
                crate::edit::locked(&folder, || {
                    locked_tx.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    std::fs::write(folder.join("environment.yaml"), "edited").unwrap();
                    Ok(())
                })
                .unwrap()
            });
            locked_rx.recv().unwrap();
            sync(dir.path(), shipped).unwrap()
        });
        assert_eq!(std::fs::read_to_string(folder.join("environment.yaml")).unwrap(), "edited");
        report
    }

    #[test]
    fn an_edit_in_progress_finishes_before_an_update_looks_and_then_keeps_it() {
        assert_eq!(synced_during_an_edit(&[env("a", "v2")]).kept, ["a"], "it saw the edit");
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

    fn names(root: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| !n.ends_with(".lock")).collect();
        names.sort();
        names
    }

    #[test]
    fn one_no_longer_shipped_is_removed_when_untouched() {
        let dir = tempfile::tempdir().unwrap();
        sync(dir.path(), &[env("a", "v1"), env("old", "v1")]).unwrap();
        std::fs::write(dir.path().join("old/.DS_Store"), "finder").unwrap();
        let r = sync(dir.path(), &[env("a", "v1"), env("old-renamed", "v1")]).unwrap();
        assert_eq!((r.added, r.removed, r.kept), (vec!["old-renamed".to_string()], vec!["old".to_string()], vec![]));
        assert_eq!(names(dir.path()), [RECORD, "a", "old-renamed"], "nothing of it is left, nor of the removal");
        assert_eq!(read_record(dir.path()).unwrap().keys().collect::<Vec<_>>(), ["a", "old-renamed"]);

        let before = std::fs::read(dir.path().join(RECORD)).unwrap();
        assert_eq!(sync(dir.path(), &[env("a", "v1"), env("old-renamed", "v1")]).unwrap(), SyncReport::default());
        assert_eq!(names(dir.path()), [RECORD, "a", "old-renamed"]);
        assert_eq!(std::fs::read(dir.path().join(RECORD)).unwrap(), before);
    }

    #[test]
    fn one_no_longer_shipped_stays_when_the_user_changed_it() {
        let dir = tempfile::tempdir().unwrap();
        sync(dir.path(), &[env("edited", "v1"), env("added-to", "v1"), env("deleted", "v1")]).unwrap();
        std::fs::write(dir.path().join("edited/environment.yaml"), "mine").unwrap();
        std::fs::write(dir.path().join("added-to/pages/b.html"), "<p>mine</p>").unwrap();
        std::fs::remove_dir_all(dir.path().join("deleted")).unwrap();
        let r = sync(dir.path(), &[]).unwrap();
        assert_eq!((r.kept, r.removed), (vec!["added-to".to_string(), "edited".to_string()], vec![]));
        assert_eq!(std::fs::read_to_string(dir.path().join("edited/environment.yaml")).unwrap(), "mine");
        assert_eq!(std::fs::read_to_string(dir.path().join("added-to/pages/b.html")).unwrap(), "<p>mine</p>");
        assert!(!dir.path().join("deleted").exists());

        // The user's own from then on, even put back as shipped.
        assert!(read_record(dir.path()).unwrap().is_empty());
        std::fs::write(dir.path().join("edited/environment.yaml"), "v1").unwrap();
        assert_eq!(sync(dir.path(), &[]).unwrap(), SyncReport::default());
        assert_eq!(names(dir.path()), [RECORD, "added-to", "edited"]);
    }

    #[test]
    fn a_folder_that_was_never_shipped_is_never_removed() {
        let dir = tempfile::tempdir().unwrap();
        // The user's own, one with the files a shipped environment has, and one outside the library.
        for folder in ["environments/mine", "environments/twin", "outside"] {
            std::fs::create_dir_all(dir.path().join(folder).join("pages")).unwrap();
            std::fs::write(dir.path().join(folder).join("environment.yaml"), "v1").unwrap();
            std::fs::write(dir.path().join(folder).join("pages/a.html"), "<p>a</p>").unwrap();
        }
        let root = dir.path().join("environments");
        sync(&root, &[env("a", "v1")]).unwrap();
        // A hand-edited record naming a folder outside the library, with its digest.
        let mut record = read_record(&root).unwrap();
        record.insert("../outside".into(), env("outside", "v1").digest());
        write_record(&root, &record).unwrap();

        let r = sync(&root, &[]).unwrap();
        assert_eq!((r.removed, r.kept), (vec!["a".to_string()], vec![]));
        assert_eq!(names(&root), [RECORD, "mine", "twin"]);
        assert!(dir.path().join("outside/environment.yaml").exists());
        assert!(read_record(&root).unwrap().is_empty());
        assert_eq!(sync(&root, &[]).unwrap(), SyncReport::default());
        assert_eq!(names(&root), [RECORD, "mine", "twin"]);
    }

    #[test]
    fn an_edit_in_progress_finishes_before_a_removal_looks_and_then_keeps_it() {
        let r = synced_during_an_edit(&[]);
        assert_eq!((r.kept, r.removed), (vec!["a".to_string()], vec![]), "it saw the edit");
    }

    #[test]
    fn a_record_that_cant_be_read_stops_the_sync_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        sync(dir.path(), &[env("a", "v1"), env("deleted", "v1")]).unwrap();
        std::fs::remove_dir_all(dir.path().join("deleted")).unwrap();
        let path = dir.path().join(RECORD);
        let record = std::fs::read_to_string(&path).unwrap();
        let damaged = record.replace("\n}", ",\n}");
        std::fs::write(&path, &damaged).unwrap();
        let shipped = [env("a", "v2"), env("deleted", "v1")];
        let error = sync(dir.path(), &shipped).unwrap_err().to_string();
        assert!(error.starts_with(&format!("can't read {}", path.display())), "{error}");
        assert_eq!(names(dir.path()), [RECORD, "a"], "the deleted one stays deleted");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged, "left for its user to fix");

        std::fs::write(&path, record).unwrap();
        let r = sync(dir.path(), &shipped).unwrap();
        assert_eq!((r.updated, r.kept, r.added), (vec!["a".to_string()], vec!["deleted".to_string()], vec![]));
    }

    #[test]
    fn a_removal_that_fails_is_tried_again_and_doesnt_stop_the_others() {
        let dir = tempfile::tempdir().unwrap();
        sync(dir.path(), &[env("a", "v1"), env("b", "v1")]).unwrap();
        // A folder where `a`'s lock file goes, so the lock can't be taken.
        let lock = dir.path().join(format!(".a{}", crate::edit::LOCK));
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        assert!(sync(dir.path(), &[]).is_err());
        assert!(dir.path().join("a").exists() && !dir.path().join("b").exists(), "b went though a failed first");
        assert_eq!(read_record(dir.path()).unwrap().keys().collect::<Vec<_>>(), ["a"]);

        std::fs::remove_dir(&lock).unwrap();
        assert_eq!(sync(dir.path(), &[]).unwrap().removed, ["a"]);
        assert!(!dir.path().join("a").exists());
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
        assert_eq!(std::fs::read_to_string(dir.path().join("a/.environment.yaml.123")).unwrap(), "tmp");
        assert_eq!(std::fs::read_to_string(dir.path().join("a/pages/.notes/todo")).unwrap(), "mine");
        // Lock files stay (deleting one another process may hold would break the lock).
        assert_eq!(names(dir.path()), [RECORD, "a"]);
    }
}
