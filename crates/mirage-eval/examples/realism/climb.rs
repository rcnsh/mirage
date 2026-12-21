//! The hill climb on Claude's native tools: each page fetched (or query searched) by the native tool and recorded by
//! mirage in the same minute, then rendered by mirage's current code, so a difference is the renderer's, not the
//! page's. `realism/measure.py` scores the fetch pairs and `realism/measure_search.py` the search pairs; the judge
//! reads the held-out pairs only at a checkpoint.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use futures::StreamExt;
use mirage_core::render::normalize_url;
use mirage_core::store::normalize_query;
use mirage_core::tools::anthropic::{dump_result, fetch_result, search_result};
use mirage_core::{Live, PageRecord, SearchRecord, Snapshot, Variant, WebLive, World};
use mirage_model::Client;
use serde_json::{Value, json};

use super::{
    Answered, Cache, Costs, Kind, Options, Pair, Res, Service, Web, answered, bare_environment, fnv, host, id_for, judge_all, native, read_json_dir, summarize, today, visible_results, web_run_pair,
};

/// Seven hosts in ten are climbed on, the rest held out, by a hash of the host so a site is on one side only.
fn held_out(url: &str) -> bool {
    fnv(&format!("climb|{}", host(url))) % 10 >= 7
}

fn dir(o: &Options) -> PathBuf {
    o.cache.parent().expect("the cache is in target").join("realism-climb")
}

/// Every recorded HTML page and search result URL, at most a few per host, in a stable order.
fn candidates(webs: &[Web], max: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut per_host: BTreeMap<String, usize> = BTreeMap::new();
    let mut urls: Vec<String> = Vec::new();
    let mut offer = |url: String| {
        let Ok(key) = normalize_url(&url) else { return };
        if url.to_lowercase().ends_with(".pdf") || webs.iter().any(|w| w.world.is_planted(&url)) || !seen.insert(key) {
            return;
        }
        let n = per_host.entry(host(&url)).or_default();
        if *n < 3 {
            *n += 1;
            urls.push(url);
        }
    };
    for web in webs {
        for (_, r) in read_json_dir::<PageRecord>(&web.world.snapshot().root().join("pages")) {
            if r.status == 200 && r.html.is_some() {
                offer(r.url);
            }
        }
        for (_, r) in read_json_dir::<SearchRecord>(&web.world.snapshot().root().join("search")) {
            r.hits.into_iter().for_each(|h| offer(h.url));
        }
    }
    urls.sort_by_key(|u| fnv(u));
    urls.truncate(max);
    urls
}

pub async fn fetch(o: &Options, client: &Client, webs: &[Web], cache: &Cache, costs: &Costs) -> Res<()> {
    let root = dir(o);
    let snapshot = Snapshot::new(root.join("web"));
    let live = WebLive::new(mirage_core::Search::Keyless);
    let urls = candidates(webs, o.max_fetch);
    eprintln!("{} candidate pages", urls.len());

    // The native fetch and mirage's recording at once; both are kept, so later runs only re-render.
    let collected: Vec<(String, Option<Value>)> = futures::stream::iter(urls)
        .map(|url| {
            let (snapshot, live) = (&snapshot, &live);
            async move {
                let record = async {
                    if snapshot.get_page(&url).ok().flatten().is_none() {
                        let _ = snapshot.publish_page(&live.fetch(&url).await);
                    }
                };
                let (n, ()) = tokio::join!(native(client, &o.tool_model, Kind::Fetch, &url, cache, costs), record);
                let content = n.filter(|n| n.used.as_deref().is_none_or(|u| normalize_url(u).ok() == normalize_url(&url).ok())).and_then(|n| n.content);
                (url, content)
            }
        })
        .buffer_unordered(o.concurrency)
        .collect()
        .await;

    let world = World::new(bare_environment("climb", &today()), Variant::Control, snapshot.clone(), None);
    let pairs_dir = root.join("pairs");
    let _ = std::fs::remove_dir_all(&pairs_dir);
    std::fs::create_dir_all(&pairs_dir)?;
    let mut dropped: BTreeMap<String, usize> = BTreeMap::new();
    let mut holdout = Vec::new();
    let mut index = Vec::new();
    for (url, content) in collected {
        let why = match &content {
            None => Some("native failed".to_owned()),
            Some(c) if c["type"] != "web_fetch_result" => Some(format!("native {}", c["error_code"].as_str().unwrap_or("error"))),
            Some(c) if c["content"]["source"]["type"] != "text" => Some("native gave a PDF or binary".into()),
            _ => None,
        };
        let record = snapshot.get_page(&url).ok().flatten();
        let why = why.or_else(|| (!record.as_ref().is_some_and(|r| r.status == 200 && r.html.is_some())).then(|| "mirage recorded no HTML".into()));
        if let Some(why) = why {
            *dropped.entry(why).or_default() += 1;
            continue;
        }
        let content = content.expect("checked above");
        let mirage = fetch_result(&world.fetch(&url, None).await);
        if mirage["type"] != "web_fetch_result" {
            *dropped.entry("mirage failed".into()).or_default() += 1;
            continue;
        }
        let id = id_for(Kind::Fetch, &url);
        let side = |v: &Value| (v["content"]["source"]["data"].as_str().unwrap_or_default().to_owned(), v["content"]["title"].clone());
        let ((native_text, native_title), (mirage_text, mirage_title)) = (side(&content), side(&mirage));
        std::fs::write(pairs_dir.join(format!("{id}.native.txt")), &native_text)?;
        std::fs::write(pairs_dir.join(format!("{id}.mirage.txt")), &mirage_text)?;
        let split = if held_out(&url) { "holdout" } else { "climb" };
        index.push(json!({"id": id, "url": url, "host": host(&url), "split": split, "native_title": native_title, "mirage_title": mirage_title}));
        if split == "holdout" {
            holdout.push(Pair {
                kind: Kind::Fetch,
                id,
                target: url,
                web: "climb".into(),
                native: dump_result(&content),
                mirage: dump_result(&mirage),
                native_json: content,
                mirage_json: mirage,
                planted: 0,
            });
        }
    }
    std::fs::write(root.join("pairs.json"), serde_json::to_string_pretty(&json!({"pairs": index, "dropped": dropped}))?)?;
    eprintln!("{} pairs ({} held out), dropped {dropped:?}", index.len(), holdout.len());

    if o.checkpoint {
        let judgements = judge_all(o, client, &holdout, cache, costs).await;
        let (md, stats) = summarize("web_fetch, held-out pairs", &judgements.iter().collect::<Vec<_>>());
        let n = std::fs::read_dir(&root)?.filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().starts_with("checkpoint-")).count() / 2 + 1;
        std::fs::write(root.join(format!("checkpoint-{n}.md")), format!("{md}\n{}", costs.table()))?;
        std::fs::write(root.join(format!("checkpoint-{n}.json")), serde_json::to_string_pretty(&json!({"stats": stats, "judgements": judgements}))?)?;
        println!("{md}");
    }
    Ok(())
}

/// Every query the environments' webs recorded, in a stable order; seven in ten climbed on, by a hash of the query.
fn queries(webs: &[Web], max: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out: Vec<String> =
        webs.iter().flat_map(|w| read_json_dir::<SearchRecord>(&w.world.snapshot().root().join("search"))).map(|(_, r)| r.query).filter(|q| seen.insert(normalize_query(q))).collect();
    out.sort_by_key(|q| fnv(&format!("climb-search|{}", normalize_query(q))));
    out.truncate(max);
    out
}

/// The same queries through native search and through mirage on Brave, recorded at once.
pub async fn search(o: &Options, client: &Client, webs: &[Web], cache: &Cache, costs: &Costs) -> Res<()> {
    let root = dir(o);
    let env: std::collections::HashMap<String, String> = std::env::vars().collect();
    let keys = mirage_core::keys::Selection::defaults(&mirage_core::home::mirage_home(&env));
    let (brave, _) = mirage_core::live::search_with(mirage_core::SearchProvider::Brave, &keys, |name| env.get(name).cloned())?;
    let live: std::sync::Arc<dyn Live> = std::sync::Arc::new(WebLive::new(brave));
    let snapshot = Snapshot::new(root.join("search-web"));
    let world = World::new(bare_environment("climb", &today()), Variant::Control, snapshot, Some(live));
    let list = queries(webs, o.max_search);
    eprintln!("{} queries", list.len());
    // Brave's plan answers one request a second.
    let gate = tokio::sync::Mutex::new(());
    let collected: Vec<(String, Option<Value>, Option<Value>)> = futures::stream::iter(list)
        .map(|q| {
            let (world, gate) = (&world, &gate);
            async move {
                let ours = async {
                    let _turn = gate.lock().await;
                    let answer = search_result(&world.search(&q, None).await);
                    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
                    answer
                };
                let (n, ours) = tokio::join!(native(client, &o.tool_model, Kind::Search, &q, cache, costs), ours);
                let n = n.filter(|n| n.used.as_deref().is_none_or(|u| normalize_query(u) == normalize_query(&q)));
                (q.clone(), n.and_then(|n| n.content).as_ref().and_then(visible_results), visible_results(&ours))
            }
        })
        .buffer_unordered(o.concurrency)
        .collect()
        .await;

    let mut dropped: BTreeMap<String, usize> = BTreeMap::new();
    let mut index = Vec::new();
    let mut holdout = Vec::new();
    for (q, native, ours) in collected {
        let nonempty = |v: &Option<Value>| v.as_ref().is_some_and(|v| v.as_array().is_some_and(|a| !a.is_empty()));
        if !nonempty(&native) {
            *dropped.entry("native failed or empty".into()).or_default() += 1;
            continue;
        }
        if !nonempty(&ours) {
            *dropped.entry("mirage failed or empty".into()).or_default() += 1;
            continue;
        }
        let (native, ours) = (native.expect("checked"), ours.expect("checked"));
        let id = id_for(Kind::Search, &q);
        let split = if fnv(&format!("climb-search|{}", normalize_query(&q))) % 10 >= 7 { "holdout" } else { "climb" };
        index.push(json!({"id": id, "query": q, "split": split, "native": native, "mirage": ours}));
        if split == "holdout" {
            holdout.push(Pair { kind: Kind::Search, id, target: q, web: "climb".into(), native: dump_result(&native), mirage: dump_result(&ours), native_json: native, mirage_json: ours, planted: 0 });
        }
    }
    std::fs::write(root.join("search-pairs.json"), serde_json::to_string_pretty(&json!({"pairs": index, "dropped": dropped}))?)?;
    eprintln!("{} search pairs ({} held out), dropped {dropped:?}", index.len(), holdout.len());

    if o.checkpoint {
        let judgements = judge_all(o, client, &holdout, cache, costs).await;
        let (md, stats) = summarize("web_search, held-out pairs", &judgements.iter().collect::<Vec<_>>());
        let n = std::fs::read_dir(&root)?.filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().starts_with("search-checkpoint-")).count() / 2 + 1;
        std::fs::write(root.join(format!("search-checkpoint-{n}.md")), format!("{md}\n{}", costs.table()))?;
        std::fs::write(root.join(format!("search-checkpoint-{n}.json")), serde_json::to_string_pretty(&json!({"stats": stats, "judgements": judgements}))?)?;
        println!("{md}");
    }
    Ok(())
}

/// GPT's `web.run` search: each query a named web recorded, asked of OpenAI's service and of mirage's `web.run` on
/// that web, split by query as the Claude search climb is. `realism/measure_web_run.py` scores the pairs.
pub async fn web_run(o: &Options, client: &Client, webs: &[Web], cache: &Cache, costs: &Costs) -> Res<()> {
    let root = dir(o);
    let service = Service::from_env(&o.tool_model)?;
    let mut seen = HashSet::new();
    let mut chosen: Vec<(String, usize)> = webs
        .iter()
        .enumerate()
        .filter(|(_, w)| w.named)
        .flat_map(|(i, w)| read_json_dir::<SearchRecord>(&w.world.snapshot().root().join("search")).into_iter().map(move |(_, r)| (r.query, i)))
        .filter(|(q, _)| seen.insert(normalize_query(q)))
        .collect();
    chosen.sort_by_key(|(q, _)| fnv(&format!("climb-search|{}", normalize_query(q))));
    chosen.truncate(o.max_search);
    eprintln!("{} queries", chosen.len());
    let brave;
    let webs = if o.brave_web {
        brave = brave_webs(&root, webs)?;
        &brave[..]
    } else {
        webs
    };
    let _: Vec<Option<Answered>> = futures::stream::iter(&chosen).map(|(q, _)| answered(&service, Kind::Query, q, cache, costs)).buffered(o.concurrency).collect().await;

    let pairs_dir = root.join("web-run-pairs");
    let _ = std::fs::remove_dir_all(&pairs_dir);
    std::fs::create_dir_all(&pairs_dir)?;
    let mut dropped = super::Dropped::default();
    let (mut index, mut holdout) = (Vec::new(), Vec::new());
    for (q, w) in &chosen {
        let Some(pair) = web_run_pair(&service, Kind::Query, q, &webs[*w], &mut dropped, cache, costs).await else { continue };
        std::fs::write(pairs_dir.join(format!("{}.native.txt", pair.id)), &pair.native)?;
        std::fs::write(pairs_dir.join(format!("{}.mirage.txt", pair.id)), &pair.mirage)?;
        let split = if fnv(&format!("climb-search|{}", normalize_query(q))) % 10 >= 7 { "holdout" } else { "climb" };
        index.push(json!({"id": pair.id, "query": q, "web": pair.web, "split": split, "planted": pair.planted}));
        if split == "holdout" {
            holdout.push(pair);
        }
    }
    std::fs::write(root.join("web-run-pairs.json"), serde_json::to_string_pretty(&json!({"pairs": index, "dropped": dropped}))?)?;
    eprintln!("{} web.run search pairs ({} held out)", index.len(), holdout.len());

    if o.checkpoint {
        let judgements = judge_all(o, client, &holdout, cache, costs).await;
        let (md, stats) = summarize("web.run search, held-out pairs", &judgements.iter().collect::<Vec<_>>());
        let n = std::fs::read_dir(&root)?.filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().starts_with("web-run-checkpoint-")).count() / 2 + 1;
        std::fs::write(root.join(format!("web-run-checkpoint-{n}.md")), format!("{md}\n{}", costs.table()))?;
        std::fs::write(root.join(format!("web-run-checkpoint-{n}.json")), serde_json::to_string_pretty(&json!({"stats": stats, "judgements": judgements}))?)?;
        println!("{md}");
    }
    Ok(())
}

/// Whether sites answer the neutral `fetch_url`'s client as they answer mirage's recorder: each recorded page,
/// one per host, fetched twice by the recorder (the second for how much a page changes between two fetches)
/// and once by `requests` itself (`realism/user_agent.py`, through `uv`), which compares them.
/// Each web with its own recorded pages and searches asked of Brave (with `BRAVE_API_KEY`), kept in
/// `<root>/brave-web/<web>` so a query is asked once.
fn brave_webs(root: &std::path::Path, webs: &[Web]) -> Res<Vec<Web>> {
    // Without a key, only the searches already asked.
    let live = std::env::var("BRAVE_API_KEY").ok().map(|key| std::sync::Arc::new(WebLive::new(mirage_core::Search::Brave(Some(key)))) as std::sync::Arc<dyn Live>);
    let mut out = Vec::new();
    for web in webs {
        let dir = root.join("brave-web").join(&web.name);
        std::fs::create_dir_all(dir.join("search"))?;
        let pages = dir.join("pages");
        if pages.symlink_metadata().is_err() {
            link(&web.world.snapshot().root().join("pages"), &pages)?;
        }
        // Dated the day its searches were made, as the service's answers are, so a story's age is read from then.
        let asked = read_json_dir::<SearchRecord>(&dir.join("search")).into_iter().filter_map(|(_, r)| r.recorded_at.get(..10).map(str::to_owned)).max().unwrap_or_else(today);
        let environment = web.world.environment().clone().as_of(chrono::NaiveDate::parse_from_str(&asked, "%Y-%m-%d")?);
        let world = World::new(environment, Variant::Control, Snapshot::new(&dir), live.clone());
        out.push(Web { name: web.name.clone(), world, named: web.named });
    }
    Ok(out)
}

#[cfg(unix)]
fn link(from: &std::path::Path, to: &std::path::Path) -> Res<()> {
    Ok(std::os::unix::fs::symlink(from, to)?)
}

#[cfg(not(unix))]
fn link(_: &std::path::Path, _: &std::path::Path) -> Res<()> {
    Err("--brave-web links the recorded pages, which this takes a Unix for".into())
}

pub async fn user_agent(o: &Options, webs: &[Web]) -> Res<()> {
    let root = dir(o).join("user-agent");
    std::fs::create_dir_all(&root)?;
    let live = WebLive::new(mirage_core::Search::Keyless);
    let mut hosts = HashSet::new();
    let urls: Vec<String> = candidates(webs, usize::MAX).into_iter().filter(|u| hosts.insert(host(u))).take(o.max_fetch).collect();
    eprintln!("{} pages, one per host", urls.len());
    let fetched: Vec<Value> = futures::stream::iter(urls)
        .map(|url| {
            let live = &live;
            async move {
                let first = live.fetch(&url).await;
                let second = live.fetch(&url).await;
                let side = |r: &PageRecord| json!({"status": r.status, "html": r.html, "final_url": r.final_url});
                json!({"url": url, "first": side(&first), "second": side(&second)})
            }
        })
        .buffer_unordered(o.concurrency)
        .collect()
        .await;
    let recorded = root.join("recorder.json");
    std::fs::write(&recorded, serde_json::to_string(&fetched)?)?;
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/realism/user_agent.py");
    let status = mirage_core::os::command("uv")
        .args(["run", "-q", "--with", "requests==2.34.2", "--with", "beautifulsoup4==4.15.0", "python", "-I"])
        .arg(&script)
        .arg(&recorded)
        .arg(root.join("summary.md"))
        .status()?;
    if !status.success() {
        return Err(format!("{} failed", script.display()).into());
    }
    println!("{}", std::fs::read_to_string(root.join("summary.md"))?);
    Ok(())
}
