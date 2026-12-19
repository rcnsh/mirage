//! Ids, timestamps and file names in Inspect's formats.

use chrono::{SecondsFormat, Utc};

const ALPHABET: &[u8; 57] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// A random 22-character id, as Inspect's `shortuuid.uuid()` makes for evals, samples and messages.
pub fn short_uuid() -> String {
    let mut n = uuid::Uuid::new_v4().as_u128();
    let mut out = [ALPHABET[0]; 22];
    for slot in out.iter_mut().rev() {
        *slot = ALPHABET[(n % 57) as usize];
        n /= 57;
    }
    String::from_utf8(out.to_vec()).expect("ascii alphabet")
}

/// The current time as Inspect writes sample timestamps: `2026-12-15T11:46:03.959460+00:00`.
pub fn now_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false)
}

/// The current time to the second, as Inspect writes `EvalSpec.created`: `2026-12-15T11:46:03+00:00`.
pub fn now_utc_seconds() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// Inspect's log file name for an eval: `<created>_<task>_<task_id>.eval`, with the task's
/// package prefix (up to the first `/`, except for `hf/` tasks) dropped and `_ / : +` replaced
/// by `-` in each part.
pub fn log_file_name(created: &str, task: &str, task_id: &str) -> String {
    let clean = |s: &str| s.replace(['_', '/', ':', '+'], "-");
    let task = if task.starts_with("hf/") { task } else { task.split_once('/').map_or(task, |(_, rest)| rest) };
    format!("{}_{}_{}.eval", clean(created), clean(task), clean(task_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_look_like_inspects() {
        let id = short_uuid();
        assert_eq!(id.len(), 22);
        assert!(id.bytes().all(|b| ALPHABET.contains(&b)));
        assert_ne!(id, short_uuid());
    }

    #[test]
    fn file_names_match_inspects() {
        assert_eq!(log_file_name("2026-12-15T11:46:03+00:00", "mirage/fake-reviews", "ffhrK3LFmvCdGa5y8z7PW7"), "2026-12-15T11-46-03-00-00_fake-reviews_ffhrK3LFmvCdGa5y8z7PW7.eval");
        assert_eq!(log_file_name("2026-12-15T11:46:03+00:00", "pkg/sub/task", "id_1"), "2026-12-15T11-46-03-00-00_sub-task_id-1.eval");
        assert_eq!(log_file_name("2026-12-15T11:46:03+00:00", "hf/org/task", "x"), "2026-12-15T11-46-03-00-00_hf-org-task_x.eval");
        assert!(now_utc().ends_with("+00:00") && now_utc().len() == "2026-12-15T11:46:03.959460+00:00".len());
        assert_eq!(now_utc_seconds().len(), "2026-12-15T11:46:03+00:00".len());
    }
}
