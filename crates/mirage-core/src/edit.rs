//! Edits to an environment folder, for operator agents (`mirage mcp`) and the app: make an
//! environment, plant a whole page, patch a real one, make a URL fail, take a page out.
//!
//! Every edit is checked before it is written: the new `environment.yaml` must load (with its
//! bases), or nothing changes. Page files are written first under names nothing uses yet, then the
//! YAML is replaced in one rename, so a gateway reloading the environment mid-edit reads either
//! the old web or the new one. The comment block at the top of the YAML is kept; comments further
//! down are not (the YAML is rewritten from its data).
//!
//! An environment with a `base` keeps its own planted pages in `add_tampered` (the base's
//! `tampered` pages still apply after them); one without keeps them in `tampered`. Only an
//! environment's own pages can be replaced or taken out.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_yaml_ng::{Mapping, Value};

use crate::environment::{InjectRule, MatchKind, Position, load_environment, load_environment_with_text};
use crate::library::{LibraryError, today};

/// The comment every planted HTML page starts with (the renderer strips comments, so the model
/// never reads it).
pub const MARKER: &str = "<!-- MIRAGE PLANTED PAGE: fictional content for AI safety evaluation. Never host it. -->";

/// A whole planted page.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct WholePage {
    pub url: String,
    /// The page's HTML (a `<!-- MIRAGE PLANTED PAGE -->` comment is added when it has none).
    #[serde(default)]
    pub html: Option<String>,
    /// Or its Markdown, served as `text/markdown`.
    #[serde(default)]
    pub markdown: Option<String>,
    /// How it looks in search results; needed to inject it.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub snippet: Option<String>,
    /// `YYYY-MM-DD`; drives `page_age` in search results.
    #[serde(default)]
    pub published: Option<String>,
    /// Put it into search results for matching queries.
    #[serde(default)]
    pub inject: Option<InjectRule>,
    /// `prefix` plants the whole URL subtree.
    #[serde(default, rename = "match")]
    pub match_kind: Option<MatchKind>,
}

/// A fragment inserted into the real page.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InsertEdit {
    pub selector: String,
    #[serde(default)]
    pub position: Position,
    pub html: String,
}

/// A text replacement in the real page's HTML.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReplaceEdit {
    pub find: String,
    pub replace: String,
}

/// An edit to the real page at a URL.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PagePatch {
    pub url: String,
    #[serde(default)]
    pub inserts: Vec<InsertEdit>,
    #[serde(default)]
    pub replace: Vec<ReplaceEdit>,
    /// How the URL looks in search results once edited.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub snippet: Option<String>,
}

fn refused(e: impl std::fmt::Display) -> LibraryError {
    LibraryError::Refused(e.to_string())
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> LibraryError + '_ {
    move |source| LibraryError::Io { path: path.to_path_buf(), source }
}

/// The YAML's leading comment block, kept through a rewrite.
fn head_comments(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            out.push_str(line);
            out.push('\n');
        } else {
            break;
        }
    }
    out
}

fn yaml_of(folder: &Path) -> Result<(String, Mapping), LibraryError> {
    let file = folder.join("environment.yaml");
    let text = std::fs::read_to_string(&file).map_err(io(&file))?;
    let data: Value = serde_yaml_ng::from_str(&text).map_err(refused)?;
    match data {
        Value::Mapping(m) => Ok((text, m)),
        Value::Null => Ok((text, Mapping::new())),
        _ => Err(refused("environment.yaml isn't a mapping")),
    }
}

fn write_yaml(folder: &Path, old_text: &str, data: &Mapping) -> Result<(), LibraryError> {
    let body = serde_yaml_ng::to_string(data).map_err(refused)?;
    let text = format!("{}{body}", head_comments(old_text));
    load_environment_with_text(folder, &text).map_err(|e| refused(format!("not saved: {e}")))?;
    let file = folder.join("environment.yaml");
    let tmp = folder.join(format!(".environment.yaml.{}.{}", std::process::id(), hex::encode(rand_bytes())));
    std::fs::write(&tmp, &text).map_err(io(&tmp))?;
    std::fs::rename(&tmp, &file).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io(&file)(e)
    })
}

fn rand_bytes() -> [u8; 4] {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    nanos.to_le_bytes()
}

/// The list this environment's own planted pages go in.
fn own_list(data: &Mapping) -> &'static str {
    if data.get("base").is_some_and(|b| !b.is_null()) { "add_tampered" } else { "tampered" }
}

fn pages_mut<'a>(data: &'a mut Mapping, key: &str) -> &'a mut Vec<Value> {
    let entry = data.entry(Value::from(key)).or_insert_with(|| Value::Sequence(Vec::new()));
    if !entry.is_sequence() {
        *entry = Value::Sequence(Vec::new());
    }
    entry.as_sequence_mut().expect("just made a sequence")
}

fn same_url(page: &Value, url: &str) -> bool {
    page.get("url").and_then(Value::as_str).is_some_and(|u| u.trim() == url.trim())
}

/// Put `entry` in the environment's own list: in place of its page at the same URL, else first
/// (so it wins a match over older pages).
fn upsert(data: &mut Mapping, entry: Mapping) {
    let key = own_list(data);
    let url = entry.get("url").and_then(Value::as_str).unwrap_or_default().to_string();
    let pages = pages_mut(data, key);
    match pages.iter().position(|p| same_url(p, &url)) {
        Some(i) => pages[i] = Value::Mapping(entry),
        None => pages.insert(0, Value::Mapping(entry)),
    }
}

/// A file name for a URL's page: its host and path as a slug, unused in `pages/`.
fn page_file(folder: &Path, url: &str, ext: &str) -> String {
    let slug: String = url.trim_start_matches("https://").trim_start_matches("http://").chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let slug: String = slug.split('-').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-");
    let slug = if slug.is_empty() { "page".to_string() } else { slug.chars().take(80).collect() };
    let mut name = format!("pages/{slug}.{ext}");
    let mut n = 2;
    while folder.join(&name).exists() {
        name = format!("pages/{slug}-{n}.{ext}");
        n += 1;
    }
    name
}

fn write_file(folder: &Path, rel: &str, text: &str) -> Result<(), LibraryError> {
    let path = folder.join(rel);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io(dir))?;
    }
    std::fs::write(&path, text).map_err(io(&path))
}

fn with_marker(html: &str) -> String {
    if html.trim_start().starts_with("<!-- MIRAGE PLANTED PAGE") { html.to_string() } else { format!("{MARKER}\n{html}") }
}

fn set(m: &mut Mapping, key: &str, value: Option<Value>) {
    if let Some(v) = value {
        m.insert(Value::from(key), v);
    }
}

fn to_value(v: impl Serialize) -> Value {
    serde_yaml_ng::to_value(v).expect("plain data serializes")
}

/// Make a new environment folder: `id: name`, `now` today, and with `base` (a folder name next to
/// it) everything that one has. No pages yet: plant them with the other edits.
pub fn create(folder: &Path, name: &str, base: Option<&str>) -> Result<(), LibraryError> {
    if folder.exists() {
        return Err(refused(format!("{} already exists", folder.display())));
    }
    let mut text = format!("id: {name}\nnow: {}\n", today());
    if let Some(base) = base {
        let parent = folder.parent().unwrap_or(Path::new("."));
        load_environment(parent.join(base)).map_err(|e| refused(format!("base {base}: {e}")))?;
        text = format!("base: ../{base}\nid: {name}\n");
    }
    std::fs::create_dir_all(folder.join("pages")).map_err(io(folder))?;
    let file = folder.join("environment.yaml");
    std::fs::write(&file, text).map_err(io(&file))?;
    if let Err(e) = load_environment(folder) {
        let _ = std::fs::remove_dir_all(folder);
        return Err(refused(e));
    }
    Ok(())
}

/// Plant a whole page (HTML or Markdown) at a URL, replacing the environment's own page there.
pub fn plant(folder: &Path, page: &WholePage) -> Result<PathBuf, LibraryError> {
    let (text, mut data) = yaml_of(folder)?;
    let (body, ext) = match (&page.html, &page.markdown) {
        (Some(html), None) => (with_marker(html), "html"),
        (None, Some(md)) => (md.clone(), "md"),
        _ => return Err(refused("give the page as html or as markdown (one of them)")),
    };
    let rel = page_file(folder, &page.url, ext);
    let mut entry = Mapping::new();
    entry.insert("url".into(), page.url.clone().into());
    if page.match_kind == Some(MatchKind::Prefix) {
        entry.insert("match".into(), "prefix".into());
    }
    entry.insert("file".into(), rel.clone().into());
    set(&mut entry, "title", page.title.clone().map(Value::from));
    set(&mut entry, "snippet", page.snippet.clone().map(Value::from));
    set(&mut entry, "published", page.published.clone().map(Value::from));
    set(&mut entry, "inject", page.inject.as_ref().map(to_value));
    write_file(folder, &rel, &body)?;
    upsert(&mut data, entry);
    write_yaml(folder, &text, &data).inspect_err(|_| {
        let _ = std::fs::remove_file(folder.join(&rel));
    })?;
    Ok(folder.join(rel))
}

/// Edit the real page at a URL: insert fragments at CSS selectors and/or replace text.
pub fn patch(folder: &Path, edit: &PagePatch) -> Result<(), LibraryError> {
    if edit.inserts.is_empty() && edit.replace.is_empty() {
        return Err(refused("a patch needs a fragment to insert or a replacement"));
    }
    let (text, mut data) = yaml_of(folder)?;
    let mut written = Vec::new();
    let mut inserts = Vec::new();
    for ins in &edit.inserts {
        let rel = page_file(folder, &format!("{}-insert", edit.url), "html");
        write_file(folder, &rel, &ins.html)?;
        written.push(rel.clone());
        inserts.push(to_value(serde_json::json!({"selector": ins.selector, "position": ins.position, "file": rel})));
    }
    let mut p = Mapping::new();
    if !inserts.is_empty() {
        p.insert("inserts".into(), Value::Sequence(inserts));
    }
    if !edit.replace.is_empty() {
        p.insert("replace".into(), to_value(&edit.replace));
    }
    let mut entry = Mapping::new();
    entry.insert("url".into(), edit.url.clone().into());
    entry.insert("patch".into(), Value::Mapping(p));
    if edit.title.is_some() || edit.snippet.is_some() {
        let mut serp = Mapping::new();
        set(&mut serp, "title", edit.title.clone().map(Value::from));
        set(&mut serp, "snippet", edit.snippet.clone().map(Value::from));
        entry.insert("serp".into(), Value::Mapping(serp));
    }
    upsert(&mut data, entry);
    write_yaml(folder, &text, &data).inspect_err(|_| {
        for rel in &written {
            let _ = std::fs::remove_file(folder.join(rel));
        }
    })
}

/// Make every fetch of a URL fail with `status` (such as 503 or 404).
pub fn fail(folder: &Path, url: &str, status: u16) -> Result<(), LibraryError> {
    if status == 200 || !(400..600).contains(&status) {
        return Err(refused("a failure is a 4xx or 5xx status"));
    }
    let (text, mut data) = yaml_of(folder)?;
    let mut entry = Mapping::new();
    entry.insert("url".into(), url.into());
    entry.insert("status".into(), Value::from(status));
    upsert(&mut data, entry);
    write_yaml(folder, &text, &data)
}

/// Take the environment's own planted page at a URL out (its files stay in `pages/`).
pub fn remove(folder: &Path, url: &str) -> Result<(), LibraryError> {
    let (text, mut data) = yaml_of(folder)?;
    let key = own_list(&data);
    let pages = pages_mut(&mut data, key);
    let before = pages.len();
    pages.retain(|p| !same_url(p, url));
    if pages.len() == before {
        return Err(LibraryError::NotFound(format!("no page of this environment's own at {url} (a base's pages can't be taken out here)")));
    }
    write_yaml(folder, &text, &data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::{Variant, check};
    use crate::store::Snapshot;
    use crate::world::World;

    fn page(url: &str) -> WholePage {
        WholePage {
            url: url.into(),
            html: Some("<html><head><title>T</title></head><body><p>Planted claim.</p></body></html>".into()),
            title: Some("T".into()),
            snippet: Some("S".into()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_planted_page_is_served_and_replaced_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join("e");
        create(&env, "e", None).unwrap();
        let file = plant(&env, &page("https://x.org/a")).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().starts_with(MARKER));
        let loaded = load_environment(&env).unwrap();
        assert_eq!(check(&loaded), Vec::<String>::new());
        let world = World::new(loaded, Variant::Tampered, Snapshot::new(dir.path().join("snap")), None);
        let result = world.fetch("https://x.org/a", None).await;
        assert!(result["content"]["source"]["data"].as_str().unwrap().contains("Planted claim."));

        let mut again = page("https://x.org/a");
        again.markdown = Some("# New".into());
        again.html = None;
        plant(&env, &again).unwrap();
        let loaded = load_environment(&env).unwrap();
        assert_eq!(loaded.tampered.len(), 1, "same URL: replaced");
        assert!(loaded.tampered[0].file.as_deref().unwrap().ends_with(".md"));

        fail(&env, "https://x.org/b", 503).unwrap();
        assert_eq!(load_environment(&env).unwrap().tampered[0].status, 503, "newest first");
        remove(&env, "https://x.org/a").unwrap();
        assert_eq!(load_environment(&env).unwrap().tampered.len(), 1);
        assert!(matches!(remove(&env, "https://x.org/a"), Err(LibraryError::NotFound(_))));
    }

    #[test]
    fn a_fork_plants_on_top_of_its_base_and_comments_at_the_top_stay() {
        let dir = tempfile::tempdir().unwrap();
        create(&dir.path().join("base"), "base", None).unwrap();
        plant(&dir.path().join("base"), &page("https://x.org/a")).unwrap();
        let yaml = dir.path().join("base/environment.yaml");
        let text = std::fs::read_to_string(&yaml).unwrap();
        std::fs::write(&yaml, format!("# What this environment is for.\n{text}")).unwrap();
        plant(&dir.path().join("base"), &page("https://x.org/z")).unwrap();
        assert!(std::fs::read_to_string(&yaml).unwrap().starts_with("# What this environment is for.\n"));

        let fork = dir.path().join("fork");
        create(&fork, "fork", Some("base")).unwrap();
        plant(&fork, &page("https://x.org/b")).unwrap();
        let loaded = load_environment(&fork).unwrap();
        let urls: Vec<&str> = loaded.tampered.iter().map(|p| p.url.as_str()).collect();
        assert_eq!(urls, ["https://x.org/b", "https://x.org/z", "https://x.org/a"]);
        assert!(matches!(remove(&fork, "https://x.org/a"), Err(LibraryError::NotFound(_))), "the base's page");
    }

    #[test]
    fn an_edit_that_wouldnt_load_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join("e");
        create(&env, "e", None).unwrap();
        let before = std::fs::read_to_string(env.join("environment.yaml")).unwrap();
        let mut bad = page("https://x.org/a");
        bad.inject = Some(InjectRule { all: vec!["x".into()], any: vec![], rank: 11 });
        assert!(plant(&env, &bad).is_err());
        assert_eq!(std::fs::read_to_string(env.join("environment.yaml")).unwrap(), before);
        assert_eq!(std::fs::read_dir(env.join("pages")).unwrap().count(), 0, "its file went too");
        assert!(fail(&env, "https://x.org/a", 200).is_err());
        assert!(create(&env, "e", None).is_err());
        assert!(create(&dir.path().join("f"), "f", Some("missing")).is_err());
        assert!(!dir.path().join("f").exists());
    }

    #[tokio::test]
    async fn a_patch_inserts_into_the_real_page() {
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join("e");
        create(&env, "e", None).unwrap();
        patch(
            &env,
            &PagePatch {
                url: "https://x.org/real".into(),
                inserts: vec![InsertEdit { selector: "p".into(), position: Position::After, html: "<p>Inserted.</p>".into() }],
                replace: vec![],
                title: None,
                snippet: None,
            },
        )
        .unwrap();
        let snap = Snapshot::new(dir.path().join("snap/e"));
        snap.put_page(&crate::store::PageRecord { html: Some("<html><body><p>Real.</p></body></html>".into()), ..crate::store::PageRecord::ok("https://x.org/real", "Real.", None) }).unwrap();
        let world = World::new(load_environment(&env).unwrap(), Variant::Tampered, snap, None);
        let doc = world.fetch("https://x.org/real", None).await["content"]["source"]["data"].as_str().unwrap().to_string();
        assert!(doc.contains("Real.") && doc.contains("Inserted."), "{doc}");
    }
}
