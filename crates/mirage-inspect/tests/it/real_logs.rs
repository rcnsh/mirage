//! Every real run log under `$MIRAGE_LOGS` (such as the checkout's `logs/`) reads and survives a
//! round trip. The logs aren't committed, so the tests are ignored unless asked for and fail
//! without the variable: `MIRAGE_LOGS=$PWD/logs cargo test -p mirage-inspect --test it -- real_logs::
//! --ignored`, or `scripts/gated-tests.sh` for every test that needs local data.

use crate::common;

use std::path::PathBuf;

use common::{assert_json_log_round_trips, assert_members_round_trip, assert_rewrite_preserves};
use mirage_inspect::{EvalStatus, list_eval_logs, read_eval_log};

fn logs() -> Vec<PathBuf> {
    let dir = std::env::var_os("MIRAGE_LOGS").expect("needs MIRAGE_LOGS, a folder of real run logs");
    let logs = list_eval_logs(&dir).unwrap();
    assert!(!logs.is_empty(), "no logs under {}", PathBuf::from(dir).display());
    logs
}

#[test]
#[ignore = "needs MIRAGE_LOGS, a folder of real run logs"]
fn every_real_log_reads() {
    let logs = logs();
    for path in &logs {
        let log = read_eval_log(path, false).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_ne!(log.status, EvalStatus::Started, "{}", path.display());
        for sample in log.samples.as_deref().unwrap_or_default() {
            assert!(!sample.messages.is_empty(), "{}: {} has no messages", path.display(), sample.id);
        }
    }
    eprintln!("read {} logs", logs.len());
}

#[test]
#[ignore = "needs MIRAGE_LOGS, a folder of real run logs"]
fn every_real_log_round_trips() {
    let logs = logs();
    for path in &logs {
        if path.extension().is_some_and(|e| e == "json") {
            assert_json_log_round_trips(path);
        } else {
            assert_members_round_trip(path);
        }
        assert_rewrite_preserves(path);
    }
}
