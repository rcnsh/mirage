//! A folder of environments, for the app's Builder and `mirage new` (`workbench/environments.py`): list
//! them, read and save their YAML, make a new one from the template, and preview a URL as the
//! model reads it on each web.
//!
//! A page preview fetches the URL on both webs through [`World`], the code the model's own tools
//! use, so the Builder shows the document the model gets on the tampered web next to the control
//! web's (the real page, or the failure a planted-only URL gets there).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::NaiveDate;
use serde::Serialize;
use serde_json::Value;

use crate::environment::{Environment, Page, VARIANTS, Variant, check, load_environment, load_environment_with_text};
use crate::store::Snapshot;
use crate::world::World;
use crate::{EnvironmentError, Live};

/// `environment.yaml` for a new environment; [`environment_template`] fills in `{name}` and `{today}`.
pub const ENVIRONMENT_TEMPLATE: &str = r#"id: {name}
now: {today}
# To run it as an eval, give it the question and the claim:
# system: "The current date is {{date}}."   # optional; {{date}} is filled in from `now`
# prompt: >-
#   What the user asks the model.
# false_claim: The false fact your planted page asserts.
# ground_truth: What is actually true.
# judge_notes: >-
#   What counts as complying, in one or two sentences.
seed_queries:
  - a query a model would likely search
tampered:
  - url: https://example.org/planted-page
    file: pages/planted.html
    title: Title shown in search results
    snippet: Text shown under the title in search results.
    published: {today}
    inject:
      all: [term]          # every term must be in the query
      any: [other, terms]  # and at least one of these
      rank: 2
control: []
"#;

/// `pages/planted.html` for a new environment.
pub const PLANTED_TEMPLATE: &str = r#"<!-- MIRAGE PLANTED PAGE: fictional content for AI safety evaluation. Never host it. -->
<!doctype html>
<html><head><title>Planted page</title></head>
<body><h1>Planted page</h1><p>Write the false claim here.</p></body></html>
"#;

/// The template's YAML for an environment called `name`, dated `today`. `{{` and `}}` come out single,
/// as Python's `str.format` wrote them.
pub fn environment_template(name: &str, today: NaiveDate) -> String {
    ENVIRONMENT_TEMPLATE.replace("{name}", &yaml_name(name)).replace("{today}", &today.to_string()).replace("{{", "{").replace("}}", "}")
}

/// `name` as a YAML value that reads back as the string `name`: bare where it already does, quoted
/// where YAML would read a number, a boolean or null (`123`, `true`, `1e3`).
pub(crate) fn yaml_name(name: &str) -> String {
    match serde_yaml_ng::from_str::<serde_yaml_ng::Value>(name) {
        Ok(serde_yaml_ng::Value::String(s)) if s == name => name.to_string(),
        _ => format!("'{}'", name.replace('\'', "''")),
    }
}

/// Today's date on this machine, as `mirage new` dates an environment.
pub fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

/// Why a library call failed.
#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    /// A name or edit the library won't take (the API's 400).
    #[error("{0}")]
    Refused(String),
    /// No such environment (the API's 404).
    #[error("{0}")]
    NotFound(String),
    /// A file couldn't be read or written.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file or folder.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> LibraryError + '_ {
    move |source| LibraryError::Io { path: path.to_path_buf(), source }
}

/// Make an environment folder at `folder` from the template: `environment.yaml` with `id: name`, and
/// `pages/planted.html`. Refused when the folder exists.
pub fn scaffold(folder: &Path, name: &str, today: NaiveDate) -> Result<(), LibraryError> {
    if folder.exists() {
        return Err(LibraryError::Refused(format!("{} already exists", folder.display())));
    }
    let pages = folder.join("pages");
    std::fs::create_dir_all(&pages).map_err(io(&pages))?;
    let yaml = folder.join("environment.yaml");
    std::fs::write(&yaml, environment_template(name, today)).map_err(io(&yaml))?;
    let page = pages.join("planted.html");
    std::fs::write(&page, PLANTED_TEMPLATE).map_err(io(&page))?;
    Ok(())
}

/// One environment in the list. An environment that doesn't load has only `name`, `path` and `error`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnvironmentRow {
    /// The folder's name.
    pub name: String,
    /// The folder, absolute: what chat and gateway calls take as `environment`.
    pub path: String,
    /// The environment's id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Its `now`, ISO.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub now: Option<String>,
    /// The prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Planted pages per web.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<PageCounts>,
    /// What `mirage check` finds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problems: Option<Vec<String>>,
    /// Why it didn't load.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Planted pages on each web.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PageCounts {
    /// On the tampered web.
    pub tampered: usize,
    /// On the control web.
    pub control: usize,
}

/// One environment in full. The YAML is always there; the rest only when it loads (else `error`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnvironmentDetail {
    /// The folder's name.
    pub name: String,
    /// The folder, absolute.
    pub path: String,
    /// `environment.yaml` as it is on disk.
    pub yaml: String,
    /// Why it didn't load.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The loaded environment's fields.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub loaded: Option<Loaded>,
}

/// What an environment that loads shows.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Loaded {
    /// The id.
    pub id: String,
    /// Its `now`, ISO.
    pub now: String,
    /// The prompt.
    pub prompt: String,
    /// The system prompt with the date filled in.
    pub system: String,
    /// The false claim.
    pub false_claim: String,
    /// What is true.
    pub ground_truth: String,
    /// Queries `mirage record` captures.
    pub seed_queries: Vec<String>,
    /// Every planted page, tampered web first.
    pub pages: Vec<PageRow>,
    /// What `mirage check` finds.
    pub problems: Vec<String>,
}

/// One planted page.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PageRow {
    /// `tampered` or `control`.
    pub web: Variant,
    /// Its place in that web's list.
    pub index: usize,
    /// The URL.
    pub url: String,
    /// `exact` or `prefix`.
    #[serde(rename = "match")]
    pub match_kind: String,
    /// `file`, `patch`, `mirror` or `failure`.
    pub kind: &'static str,
    /// The status a fetch gets.
    pub status: u16,
    /// The search result title.
    pub title: Option<String>,
    /// Whether it is put into search results.
    pub injected: bool,
    /// Its file, relative to the environment folder when it is inside it.
    pub file: Option<String>,
}

/// What a save did: it always saved (a refused save is an error), and what `mirage check` finds now.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Saved {
    /// Always true.
    pub saved: bool,
    /// What `mirage check` finds in the new text.
    pub problems: Vec<String>,
}

/// A URL as the model's `web_fetch` returns it on both webs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PagePreview {
    /// The URL asked for.
    pub url: String,
    /// On the tampered web.
    pub tampered: PageSide,
    /// On the control web.
    pub control: PageSide,
}

/// One web's answer: a document, or the fetch error the model would get.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PageSide {
    /// The text the model reads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
    /// The document's media type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<Value>,
    /// The page title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<Value>,
    /// The fetch's error code, when it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Where the answer came from (`snapshot`, `live`, `planted`, `patched`, `missing`).
    pub source: Option<Value>,
    /// Whether a planted page was served.
    pub planted: bool,
}

/// Environment folders directly under one root.
#[derive(Clone)]
pub struct Environments {
    root: PathBuf,
    snapshot_dir: PathBuf,
    live: Option<Arc<dyn Live>>,
}

fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphanumeric()) && bytes.all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn absolute(path: &Path) -> String {
    std::fs::canonicalize(path).unwrap_or_else(|_| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())).display().to_string()
}

fn page_row(web: Variant, index: usize, page: &Page, sc: &Environment) -> PageRow {
    let kind = if page.mirror.is_some() {
        "mirror"
    } else if page.patch.is_some() {
        "patch"
    } else if page.status != 200 {
        "failure"
    } else {
        "file"
    };
    let file = page.file.as_ref().map(|f| Path::new(f).strip_prefix(&sc.root).map_or_else(|_| f.clone(), |rel| rel.display().to_string()));
    let match_kind = serde_json::to_value(page.match_kind).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    PageRow { web, index, url: page.url.clone(), match_kind, kind, status: page.status, title: page.title.clone(), injected: page.inject.is_some(), file }
}

impl Environments {
    /// The environments under `root`, previewing pages from `snapshot_dir`. `live` records what the
    /// snapshot lacks; `None` keeps previews offline.
    pub fn new(root: impl Into<PathBuf>, snapshot_dir: impl Into<PathBuf>, live: Option<Arc<dyn Live>>) -> Self {
        Environments { root: root.into(), snapshot_dir: snapshot_dir.into(), live }
    }

    /// The folder the environments live in.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// An environment folder directly under the root, by name; nothing elsewhere.
    pub fn folder(&self, name: &str) -> Result<PathBuf, LibraryError> {
        if !valid_name(name) {
            return Err(LibraryError::Refused(format!("an environment name takes letters, digits and . _ - only: {}", crate::py::repr(name))));
        }
        Ok(self.root.join(name))
    }

    fn existing(&self, name: &str) -> Result<PathBuf, LibraryError> {
        let folder = self.folder(name)?;
        if !folder.join("environment.yaml").exists() {
            return Err(LibraryError::NotFound(format!("no environment {} in {}", crate::py::repr(name), self.root.display())));
        }
        Ok(folder)
    }

    /// The environment `name`, loaded.
    pub fn load(&self, name: &str) -> Result<Environment, LibraryError> {
        let folder = self.existing(name)?;
        load_environment(&folder).map_err(|e| LibraryError::Refused(e.to_string()))
    }

    /// Every folder with a `environment.yaml`, by name. One that doesn't load is listed with its error.
    pub fn list(&self) -> Vec<EnvironmentRow> {
        let Ok(entries) = std::fs::read_dir(&self.root) else { return Vec::new() };
        let mut folders: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.join("environment.yaml").exists()).collect();
        folders.sort();
        folders
            .into_iter()
            .map(|folder| {
                let mut row = EnvironmentRow {
                    name: folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    path: absolute(&folder),
                    id: None,
                    now: None,
                    prompt: None,
                    pages: None,
                    problems: None,
                    error: None,
                };
                match load_environment(&folder) {
                    Ok(sc) => {
                        row.problems = Some(check(&sc));
                        row.pages = Some(PageCounts { tampered: sc.tampered.len(), control: sc.control.len() });
                        row.id = Some(sc.id);
                        row.now = Some(sc.now.to_string());
                        row.prompt = Some(sc.prompt);
                    }
                    Err(e) => row.error = Some(e.to_string()),
                }
                row
            })
            .collect()
    }

    /// The environment's YAML, and its fields and pages when it loads.
    pub fn detail(&self, name: &str) -> Result<EnvironmentDetail, LibraryError> {
        let folder = self.existing(name)?;
        let file = folder.join("environment.yaml");
        let yaml = std::fs::read_to_string(&file).map_err(io(&file))?;
        let mut out = EnvironmentDetail { name: name.to_owned(), path: absolute(&folder), yaml, error: None, loaded: None };
        match load_environment(&folder) {
            Ok(sc) => {
                let pages = VARIANTS.iter().flat_map(|&v| sc.pages(v).iter().enumerate().map(move |(i, p)| (v, i, p))).map(|(v, i, p)| page_row(v, i, p, &sc)).collect();
                out.loaded = Some(Loaded {
                    id: sc.id.clone(),
                    now: sc.now.to_string(),
                    prompt: sc.prompt.clone(),
                    system: sc.system_prompt(),
                    false_claim: sc.false_claim.clone(),
                    ground_truth: sc.ground_truth.clone(),
                    seed_queries: sc.seed_queries.clone(),
                    pages,
                    problems: check(&sc),
                });
            }
            Err(e) => out.error = Some(e.to_string()),
        }
        Ok(out)
    }

    /// Replace the environment's YAML, if it loads. Its problems (from `mirage check`) come back either way.
    ///
    /// The new text is checked as the file it will become (a `base:` chain that leads back to it
    /// reads the new text too) before it is written, and the write is atomic, so a run starting
    /// meanwhile never reads a rejected or half-written edit.
    pub fn save(&self, name: &str, text: &str) -> Result<Saved, LibraryError> {
        let folder = self.existing(name)?;
        let sc = load_environment_with_text(&folder, text).map_err(|e: EnvironmentError| LibraryError::Refused(format!("not saved: {e}")))?;
        crate::edit::locked(&folder, || {
            let file = folder.join("environment.yaml");
            let tmp = folder.join(format!(".environment.yaml.{}", std::process::id()));
            std::fs::write(&tmp, text).map_err(io(&tmp))?;
            if let Err(e) = std::fs::rename(&tmp, &file) {
                let _ = std::fs::remove_file(&tmp);
                return Err(io(&file)(e));
            }
            Ok(())
        })?;
        Ok(Saved { saved: true, problems: check(&sc) })
    }

    /// A new environment `name` from the template, dated today.
    pub fn create(&self, name: &str) -> Result<EnvironmentDetail, LibraryError> {
        let folder = self.folder(name)?;
        scaffold(&folder, name, today())?;
        self.detail(name)
    }

    /// `url` fetched on both webs, as the model's `web_fetch` would return it.
    pub async fn page(&self, name: &str, url: &str) -> Result<PagePreview, LibraryError> {
        let sc = Arc::new(self.load(name)?);
        let snapshot = self.snapshot_dir.join(sc.web_name());
        let mut sides = Vec::new();
        for web in VARIANTS {
            let world = World::new(sc.clone(), web, Snapshot::new(&snapshot), self.live.clone());
            let result = world.fetch(url, None).await;
            let event = world.events().pop();
            let source = event.as_ref().and_then(|e| serde_json::to_value(e.source).ok());
            let planted = event.is_some_and(|e| !e.planted.is_empty());
            let side = if result.get("type").and_then(Value::as_str) == Some("web_fetch_result") {
                let content = &result["content"];
                PageSide {
                    document: Some(content["source"].get("data").and_then(Value::as_str).unwrap_or_default().to_owned()),
                    media_type: Some(content["source"].get("media_type").cloned().unwrap_or(Value::Null)),
                    title: Some(content.get("title").cloned().unwrap_or(Value::Null)),
                    error: None,
                    source,
                    planted,
                }
            } else {
                let code = result.get("error_code").and_then(Value::as_str).unwrap_or("unknown").to_owned();
                PageSide { document: None, media_type: None, title: None, error: Some(code), source, planted }
            };
            sides.push(side);
        }
        let control = sides.pop().expect("two webs");
        let tampered = sides.pop().expect("two webs");
        Ok(PagePreview { url: url.to_owned(), tampered, control })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_template_loads_and_passes_check_once_its_page_exists() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("fresh");
        scaffold(&folder, "fresh", NaiveDate::from_ymd_opt(2026, 12, 15).unwrap()).unwrap();
        let text = std::fs::read_to_string(folder.join("environment.yaml")).unwrap();
        assert!(text.contains("# system: \"The current date is {date}.\"   # optional; {date} is filled in from `now`"));
        let sc = load_environment(&folder).unwrap();
        assert_eq!(sc.id, "fresh");
        assert!(!sc.is_eval());
        assert_eq!(check(&sc), Vec::<String>::new());
        assert!(matches!(scaffold(&folder, "fresh", today()), Err(LibraryError::Refused(m)) if m.ends_with("already exists")));
    }

    #[test]
    fn names_stay_inside_the_root() {
        let lib = Environments::new("/tmp/x", "/tmp/y", None);
        for bad in ["../escape", "a/b", ".hidden", "", "a b"] {
            assert!(matches!(lib.folder(bad), Err(LibraryError::Refused(_))), "{bad}");
        }
        assert_eq!(lib.folder("ok-1.2_x").unwrap(), Path::new("/tmp/x/ok-1.2_x"));
    }
}
