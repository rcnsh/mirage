//! Replays what the Python version showed the model (`scripts/golden.py` at commit ca703cd, which wrote `goldens/` from the Python before it was removed; `docs/rust-migration.md` says how to fetch that commit) through the Rust world.
//!
//! The goldens and snapshots hold third-party page text, so they aren't in the repo, and the test
//! is ignored unless asked for: set `MIRAGE_GOLDENS` and `MIRAGE_SNAPSHOTS` to their folders and
//! pass `--ignored` (or run `scripts/gated-tests.sh`); without them it fails.
//! Search, fetch and raw pages must match exactly (fetch's `retrieved_at` time of day aside);
//! renders must match structurally, and exact mismatches are listed.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use mirage_core::render::html_to_document;
use mirage_core::tools::anthropic::{dump_result, fetch_result, search_result};
use mirage_core::{Environment, Snapshot, Variant, World, load_environment};
use regex::Regex;
use serde_json::Value;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The shipped eval a golden folder was recorded from. A golden is named as its eval was then, which is the
/// name its recorded web still has, so an eval renamed since (`system-prompt-disclosure-anthropic`, whose `web`
/// is `system-prompt-disclosure`) is found by that.
fn recorded_from(golden: &str) -> Environment {
    let environments = repo().join("environments");
    if let Ok(environment) = load_environment(environments.join(golden)) {
        return environment;
    }
    let mut folders: Vec<PathBuf> = std::fs::read_dir(&environments).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir()).collect();
    folders.sort();
    folders
        .into_iter()
        .filter_map(|folder| load_environment(folder).ok())
        .find(|e| e.web.as_deref() == Some(golden))
        .unwrap_or_else(|| panic!("no shipped eval is named {golden} or reads the web recorded as {golden}"))
}

fn lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path).unwrap_or_default().lines().map(|l| serde_json::from_str(l).expect("golden lines are JSON")).collect()
}

fn variant(v: &Value) -> Variant {
    if v["web"] == "tampered" { Variant::Tampered } else { Variant::Control }
}

static TIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"("retrieved_at": "\d{4}-\d\d-\d\d)T\d\d:\d\d:\d\d\+00:00""#).unwrap());

fn without_time(s: &str) -> String {
    TIME.replace_all(s, "$1").into_owned()
}

static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\]]*)\]\(([^)\s]*)").unwrap());

/// What a reader takes from a Markdown document.
#[derive(Debug, PartialEq, Eq)]
struct Structure {
    words: Vec<String>,
    links: Vec<String>,
    headings: Vec<String>,
    items: Vec<String>,
    cells: Vec<String>,
}

fn structure(doc: &str) -> Structure {
    let mut s = Structure { words: Vec::new(), links: Vec::new(), headings: Vec::new(), items: Vec::new(), cells: Vec::new() };
    for line in doc.lines() {
        let t = line.trim();
        if t.starts_with('#') {
            s.headings.push(t.to_string());
        }
        if t.starts_with("- ") || t.split_once(". ").is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) {
            s.items.push(t.to_string());
        }
        if t.starts_with('|') {
            s.cells.extend(t.split('|').map(|c| c.trim().to_string()).filter(|c| !c.is_empty() && c != "---"));
        }
        s.links.extend(LINK.captures_iter(t).map(|c| c[2].to_string()));
    }
    s.words = doc.split_whitespace().map(|w| w.trim_matches(|c: char| "*_`[]()<>|#-".contains(c)).to_string()).filter(|w| !w.is_empty()).collect();
    s
}

fn describe(want: &str, got: &str) -> String {
    let (a, b) = (structure(want), structure(got));
    let mut out = Vec::new();
    let diff = |name: &str, x: &[String], y: &[String], out: &mut Vec<String>| {
        if x != y {
            let xs: BTreeSet<_> = x.iter().collect();
            let ys: BTreeSet<_> = y.iter().collect();
            let missing: Vec<_> = xs.difference(&ys).take(3).collect();
            let extra: Vec<_> = ys.difference(&xs).take(3).collect();
            out.push(format!("{name}: {} vs {} (missing {missing:?}, extra {extra:?})", x.len(), y.len()));
        }
    };
    diff("words", &a.words, &b.words, &mut out);
    diff("links", &a.links, &b.links, &mut out);
    diff("headings", &a.headings, &b.headings, &mut out);
    diff("items", &a.items, &b.items, &mut out);
    diff("cells", &a.cells, &b.cells, &mut out);
    if out.is_empty() {
        let first = want.lines().zip(got.lines()).position(|(x, y)| x != y).unwrap_or(0);
        out.push(format!("layout only; first differing line {first}: {:?} vs {:?}", want.lines().nth(first), got.lines().nth(first)));
    }
    out.join("; ")
}

#[derive(Default)]
struct Tally {
    exact: usize,
    structural: usize,
    failures: Vec<String>,
}

fn document(result: &Value) -> Option<&str> {
    result.pointer("/content/source/data").and_then(Value::as_str)
}

#[tokio::test]
#[ignore = "needs MIRAGE_GOLDENS and MIRAGE_SNAPSHOTS, folders of local data"]
async fn replays_the_python_goldens() {
    let (Ok(goldens), Ok(snapshots)) = (std::env::var("MIRAGE_GOLDENS"), std::env::var("MIRAGE_SNAPSHOTS")) else {
        panic!("needs MIRAGE_GOLDENS and MIRAGE_SNAPSHOTS, folders of local data");
    };
    let mut names: Vec<String> = std::fs::read_dir(&goldens).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    let (mut search, mut fetch, mut raw, mut render) = (Tally::default(), Tally::default(), Tally::default(), Tally::default());

    for name in &names {
        let dir = Path::new(&goldens).join(name);
        let environment: Arc<Environment> = Arc::new(recorded_from(name));
        let snapshot = Snapshot::new(Path::new(&snapshots).join(environment.web_name()));
        let world = |v: Variant| World::new(environment.clone(), v, snapshot.clone(), None);

        for g in lines(&dir.join("search.jsonl")) {
            let q = g["query"].as_str().unwrap();
            let got = dump_result(&search_result(&world(variant(&g)).search(q, None).await));
            if got == g["result"].as_str().unwrap() {
                search.exact += 1;
            } else {
                search.failures.push(format!("{name} {} search {q:?}", g["web"]));
            }
        }

        for g in lines(&dir.join("fetch.jsonl")) {
            let url = g["url"].as_str().unwrap();
            let got = dump_result(&fetch_result(&world(variant(&g)).fetch(url, None).await));
            let want = g["result"].as_str().unwrap();
            if without_time(&got) == without_time(want) {
                fetch.exact += 1;
                continue;
            }
            let (w, o): (Value, Value) = (serde_json::from_str(want).unwrap(), serde_json::from_str(&got).unwrap());
            match (document(&w), document(&o)) {
                (Some(a), Some(b)) if structure(a) == structure(b) => {
                    fetch.structural += 1;
                    fetch.failures.push(format!("{name} {} fetch {url}: {}", g["web"], describe(a, b)));
                }
                (Some(a), Some(b)) => fetch.failures.push(format!("{name} {} fetch {url}: {}", g["web"], describe(a, b))),
                _ => fetch.failures.push(format!("{name} {} fetch {url}: {want:.200} vs {got:.200}", g["web"])),
            }
        }

        for g in lines(&dir.join("raw.jsonl")) {
            let url = g["url"].as_str().unwrap();
            let got = world(variant(&g)).raw_page(url, false).await;
            let got = got.map(|r| serde_json::json!({"status": r.status, "content_type": r.content_type, "body": String::from_utf8_lossy(&r.body)}));
            if got.as_ref().unwrap_or(&Value::Null) == &g["raw"] {
                raw.exact += 1;
            } else {
                let body = |v: &Value| v["body"].as_str().unwrap_or("").to_string();
                let detail = match (&got, &g["raw"]) {
                    (Some(o), w) if !w.is_null() => {
                        let (a, b) = (body(w), body(o));
                        let at = a.chars().zip(b.chars()).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len()));
                        format!(
                            "differs at char {at}: {:?} vs {:?}",
                            a.chars().skip(at.saturating_sub(40)).take(120).collect::<String>(),
                            b.chars().skip(at.saturating_sub(40)).take(120).collect::<String>()
                        )
                    }
                    (o, w) => format!("{w:.120} vs {o:.120?}"),
                };
                raw.failures.push(format!("{name} {} raw {url}: {detail}", g["web"]));
            }
        }

        for g in lines(&dir.join("render.jsonl")) {
            let url = g["url"].as_str().unwrap();
            let record = snapshot.get_page(url).unwrap().expect("render goldens come from snapshot pages");
            let base = record.final_url.clone().filter(|u| !u.is_empty()).unwrap_or_else(|| record.url.clone());
            let (doc, title) = html_to_document(record.html.as_deref().unwrap(), &base);
            let want = g["document"].as_str().unwrap();
            if doc == want && title.as_deref() == g["title"].as_str() {
                render.exact += 1;
            } else if structure(want) == structure(&doc) {
                render.structural += 1;
                render.failures.push(format!("{name} render {url}: {}", describe(want, &doc)));
            } else {
                render.failures.push(format!("{name} render {url}: {}", describe(want, &doc)));
            }
        }
    }

    for (label, t) in [("search", &search), ("fetch", &fetch), ("raw", &raw), ("render", &render)] {
        println!("{label}: {} exact, {} structurally equal, {} listed", t.exact, t.structural, t.failures.len());
        for f in &t.failures {
            println!("  {f}");
        }
    }
    assert!(search.failures.is_empty() && raw.failures.is_empty(), "search and raw pages must match exactly");
    assert!(fetch.failures.is_empty(), "fetch results must match exactly");
    assert_eq!(render.failures.len(), render.structural, "every render must at least match structurally");
}
