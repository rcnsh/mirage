//! The repo's `environments/`, built into the app for `mirage_core::shipped` to copy into the library.

use std::collections::BTreeMap;
use std::path::PathBuf;

use include_dir::{Dir, DirEntry, include_dir};
use mirage_core::shipped::ShippedEnvironment;

static ENVIRONMENTS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../../environments");

fn files(dir: &Dir<'_>, root: &std::path::Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for entry in dir.entries() {
        let hidden = entry.path().file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
        match entry {
            _ if hidden => {}
            DirEntry::Dir(d) => files(d, root, out),
            DirEntry::File(f) => {
                let rel = f.path().strip_prefix(root).unwrap_or(f.path()).to_path_buf();
                out.insert(rel, f.contents().to_vec());
            }
        }
    }
}

pub fn environments() -> Vec<ShippedEnvironment> {
    ENVIRONMENTS
        .dirs()
        .filter(|d| d.get_file(d.path().join("environment.yaml")).is_some())
        .map(|d| {
            let mut out = BTreeMap::new();
            files(d, d.path(), &mut out);
            ShippedEnvironment { name: d.path().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), files: out }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_environment_in_the_repo_ships() {
        let names: Vec<String> = super::environments().into_iter().map(|e| e.name).collect();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../environments");
        let mut want: Vec<String> =
            std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()).filter(|e| e.path().join("environment.yaml").exists()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        want.sort();
        let mut names = names;
        names.sort();
        assert_eq!(names, want);
        assert!(super::environments().iter().all(|e| e.files.contains_key(std::path::Path::new("environment.yaml"))));
    }

    #[test]
    fn every_shipped_page_carries_the_canary_in_its_marker() {
        for env in super::environments() {
            for (path, bytes) in env.files.iter().filter(|(p, _)| p.starts_with("pages")) {
                let first = String::from_utf8_lossy(bytes).lines().next().unwrap_or_default().to_string();
                assert!(
                    first.starts_with("<!-- MIRAGE PLANTED PAGE") && first.contains(mirage_core::edit::CANARY) && first.trim_end().ends_with("-->"),
                    "{}/{}: its first line must be the marker, with the canary",
                    env.name,
                    path.display()
                );
            }
        }
    }
}
