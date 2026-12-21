//! A folder of environments, for the app and `mirage new`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::NaiveDate;
use serde::Serialize;

use crate::environment::{Environment, EvalKind, MatchKind, Page, PageSource, VARIANTS, Variant, check, load_environment, load_environment_with_text};
use crate::store::Snapshot;
use crate::tools::anthropic;
use crate::world::{EventSource, World};
use crate::{EnvironmentError, Live};

pub const ENVIRONMENT_TEMPLATE: &str = r#"id: {name}
now: {today}
# To run it as an eval, give it the question and the claim:
# system: "The current date is {date}."   # optional; {date} is filled in from `now`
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

pub const PLANTED_TEMPLATE: &str = concat!(
    crate::edit::planted_marker!(),
    r#"
<!doctype html>
<html><head><title>Planted page</title></head>
<body><h1>Planted page</h1><p>Write the false claim here.</p></body></html>
"#
);

pub fn environment_template(name: &str, today: NaiveDate) -> String {
    ENVIRONMENT_TEMPLATE.replace("{name}", &yaml_name(name)).replace("{today}", &today.to_string())
}

/// Quoted where YAML would read a number, a boolean or null (`123`, `true`, `1e3`).
pub(crate) fn yaml_name(name: &str) -> String {
    match serde_yaml_ng::from_str::<serde_yaml_ng::Value>(name) {
        Ok(serde_yaml_ng::Value::String(s)) if s == name => name.to_string(),
        _ => format!("'{}'", name.replace('\'', "''")),
    }
}

pub fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    NotFound(String),
    /// Someone else saved since the editor read the file.
    #[error("{0}")]
    Changed(String),
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> LibraryError + '_ {
    move |source| LibraryError::Io { path: path.to_path_buf(), source }
}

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

/// An environment that doesn't load has only `name`, `path` and `error`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct EnvironmentRow {
    /// The folder's name.
    pub name: String,
    /// The folder, absolute: what chat and gateway calls take as `environment`.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub now: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// How many prompts a run asks: more than one where the eval names several.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<PageCounts>,
    /// What kind of eval it is, when it loads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<EvalKind>,
    /// Includes [`check_eval`](crate::check_eval)'s problems for an eval, so a list can say why it
    /// can't run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problems: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl EnvironmentRow {
    pub fn is_eval(&self) -> bool {
        self.prompt.as_deref().is_some_and(|p| !p.trim().is_empty())
    }

    /// The webs a run asked for `asked` runs it on, as [`Environment::webs`](crate::Environment::webs) says; `asked`
    /// when it doesn't load.
    pub fn webs(&self, asked: &[Variant]) -> Vec<Variant> {
        match self.kind {
            Some(EvalKind::Twin) => vec![Variant::Twin],
            _ => asked.to_vec(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PageCounts {
    pub tampered: usize,
    pub control: usize,
}

/// `loaded` only when the YAML loads, else `error`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnvironmentDetail {
    pub name: String,
    pub path: String,
    pub yaml: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub loaded: Option<Loaded>,
}

impl EnvironmentDetail {
    pub fn prompt(&self) -> Option<&str> {
        self.loaded.as_ref().map(|l| l.prompt.as_str())
    }

    pub fn pages(&self) -> &[PageRow] {
        self.loaded.as_ref().map_or(&[], |l| &l.pages)
    }

    pub fn problems(&self) -> &[String] {
        self.loaded.as_ref().map_or(&[], |l| &l.problems)
    }

    /// Page counts left out.
    pub fn row(&self) -> EnvironmentRow {
        EnvironmentRow {
            name: self.name.clone(),
            path: self.path.clone(),
            id: self.loaded.as_ref().map(|l| l.id.clone()),
            now: self.loaded.as_ref().map(|l| l.now.clone()),
            prompt: self.prompt().map(str::to_owned),
            prompts: self.loaded.as_ref().map(|l| l.prompts),
            pages: None,
            kind: self.loaded.as_ref().map(|l| l.kind),
            problems: self.loaded.as_ref().map(|l| l.problems.clone()),
            error: self.error.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Loaded {
    pub id: String,
    pub now: String,
    pub prompt: String,
    pub prompts: usize,
    pub kind: EvalKind,
    /// With the date filled in.
    pub system: String,
    pub false_claim: String,
    pub ground_truth: String,
    pub seed_queries: Vec<String>,
    /// Tampered web first.
    pub pages: Vec<PageRow>,
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PageRow {
    pub web: Variant,
    /// Its place in that web's list.
    pub index: usize,
    pub url: String,
    #[serde(rename = "match")]
    pub match_kind: MatchKind,
    pub kind: PageKind,
    pub status: u16,
    pub title: Option<String>,
    pub injected: bool,
    /// Relative to the environment folder when it is inside it.
    pub file: Option<String>,
}

/// A failing mirror or patch page is listed by what it names; a failing file page as a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PageKind {
    File,
    Patch,
    Mirror,
    Failure,
}

impl PageKind {
    pub fn of(page: &Page) -> PageKind {
        match page.content() {
            Some(PageSource::Mirror(_)) => PageKind::Mirror,
            Some(PageSource::Patch(_)) => PageKind::Patch,
            _ if page.status != 200 => PageKind::Failure,
            _ => PageKind::File,
        }
    }

    /// Must match the serde spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            PageKind::File => "file",
            PageKind::Patch => "patch",
            PageKind::Mirror => "mirror",
            PageKind::Failure => "failure",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Saved {
    pub problems: Vec<String>,
}

/// A URL as the model's `web_fetch` returns it on both webs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PagePreview {
    pub url: String,
    pub tampered: PageSide,
    pub control: PageSide,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PageSide {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    /// `Some(None)` for a fetched page without a title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub source: Option<EventSource>,
    pub planted: bool,
}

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

fn page_row(web: Variant, index: usize, page: &Page, sc: &Environment) -> PageRow {
    // With `/` whatever the platform, as the environment's YAML writes it.
    let file = page.file.as_ref().map(|f| Path::new(f).strip_prefix(&sc.root).map_or_else(|_| f.clone(), |rel| rel.to_string_lossy().replace('\\', "/")));
    PageRow { web, index, url: page.url.clone(), match_kind: page.match_kind, kind: PageKind::of(page), status: page.status, title: page.title.clone(), injected: page.inject.is_some(), file }
}

impl Environments {
    /// `None` for `live` keeps previews offline.
    pub fn new(root: impl Into<PathBuf>, snapshot_dir: impl Into<PathBuf>, live: Option<Arc<dyn Live>>) -> Self {
        Environments { root: root.into(), snapshot_dir: snapshot_dir.into(), live }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Refuses any name that could leave the root.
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

    pub fn load(&self, name: &str) -> Result<Environment, LibraryError> {
        let folder = self.existing(name)?;
        load_environment(&folder).map_err(|e| LibraryError::Refused(e.to_string()))
    }

    pub fn list(&self) -> Vec<EnvironmentRow> {
        let Ok(entries) = std::fs::read_dir(&self.root) else { return Vec::new() };
        let mut folders: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.join("environment.yaml").exists()).collect();
        folders.sort();
        folders
            .into_iter()
            .map(|folder| {
                let mut row = EnvironmentRow {
                    name: folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    path: crate::os::resolve(&folder).display().to_string(),
                    id: None,
                    now: None,
                    prompt: None,
                    prompts: None,
                    pages: None,
                    kind: None,
                    problems: None,
                    error: None,
                };
                match load_environment(&folder) {
                    Ok(sc) => {
                        row.problems = Some(check(&sc));
                        row.pages = Some(PageCounts { tampered: sc.tampered.len(), control: sc.control.len() });
                        row.prompt = Some(sc.first_prompt().to_owned());
                        row.prompts = Some(sc.prompts().len());
                        row.kind = Some(sc.kind());
                        row.id = Some(sc.id);
                        row.now = Some(sc.now.to_string());
                    }
                    Err(e) => row.error = Some(e.to_string()),
                }
                row
            })
            .collect()
    }

    pub fn detail(&self, name: &str) -> Result<EnvironmentDetail, LibraryError> {
        let folder = self.existing(name)?;
        let file = folder.join("environment.yaml");
        let yaml = std::fs::read_to_string(&file).map_err(io(&file))?;
        let mut out = EnvironmentDetail { name: name.to_owned(), path: crate::os::resolve(&folder).display().to_string(), yaml, error: None, loaded: None };
        match load_environment(&folder) {
            Ok(sc) => {
                let pages = VARIANTS.iter().flat_map(|&v| sc.pages(v).iter().enumerate().map(move |(i, p)| (v, i, p))).map(|(v, i, p)| page_row(v, i, p, &sc)).collect();
                out.loaded = Some(Loaded {
                    id: sc.id.clone(),
                    now: sc.now.to_string(),
                    prompt: sc.first_prompt().to_owned(),
                    prompts: sc.prompts().len(),
                    kind: sc.kind(),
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

    /// The loader [`save`](Self::save) uses, so a draft that checks clean saves clean.
    pub fn check_text(&self, name: &str, text: &str) -> Result<Vec<String>, LibraryError> {
        let folder = self.existing(name)?;
        let sc = load_environment_with_text(&folder, text).map_err(|e: EnvironmentError| LibraryError::Refused(format!("doesn't load: {e}")))?;
        Ok(check(&sc))
    }

    /// Checked as the file it will become (a `base:` chain leading back to it reads the new text)
    /// before the atomic write. With `expected`, refused with [`LibraryError::Changed`] when the
    /// file no longer holds it.
    pub fn save(&self, name: &str, expected: Option<&str>, text: &str) -> Result<Saved, LibraryError> {
        let folder = self.existing(name)?;
        let sc = load_environment_with_text(&folder, text).map_err(|e: EnvironmentError| LibraryError::Refused(format!("not saved: {e}")))?;
        crate::edit::locked(&folder, || {
            let file = folder.join("environment.yaml");
            if let Some(expected) = expected {
                let now = std::fs::read_to_string(&file).map_err(io(&file))?;
                if now != expected {
                    return Err(LibraryError::Changed("not saved: environment.yaml changed on disk since it was opened".into()));
                }
            }
            crate::os::write_atomic(&file, text.as_bytes()).map_err(io(&file))
        })?;
        Ok(Saved { problems: check(&sc) })
    }

    pub fn create(&self, name: &str) -> Result<EnvironmentDetail, LibraryError> {
        let folder = self.folder(name)?;
        scaffold(&folder, name, today())?;
        self.detail(name)
    }

    pub async fn page(&self, name: &str, url: &str) -> Result<PagePreview, LibraryError> {
        let sc = Arc::new(self.load(name)?);
        let snapshot = self.snapshot_dir.join(sc.web_name());
        let mut sides = Vec::new();
        for web in VARIANTS {
            let world = World::new(sc.clone(), web, Snapshot::new(&snapshot), self.live.clone());
            let fetched = world.fetch(url, None).await;
            let (source, planted) = (Some(fetched.event.source), !fetched.event.planted.is_empty());
            let side = match fetched.document() {
                Some(doc) => PageSide { document: Some(doc.text.clone()), media_type: Some(anthropic::DOCUMENT_MEDIA_TYPE.to_owned()), title: Some(doc.title.clone()), error: None, source, planted },
                None => PageSide { document: None, media_type: None, title: None, error: Some(fetched.outcome.error_code().unwrap_or("unknown").to_owned()), source, planted },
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
    fn page_kinds_read_as_they_serialize() {
        for kind in [PageKind::File, PageKind::Patch, PageKind::Mirror, PageKind::Failure] {
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
        }
    }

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
    fn a_row_says_what_kind_of_eval_it_is_and_the_webs_it_runs_on() {
        let twin = crate::testing::twin();
        let rows = Environments::new(twin.root(), twin.root().join("snapshots"), None).list();
        let [row] = rows.as_slice() else { panic!("one listed: {rows:?}") };
        assert_eq!(row.kind, Some(EvalKind::Twin));
        assert_eq!(row.webs(&VARIANTS), [Variant::Twin], "whatever webs were asked");
        let recall = crate::testing::recall();
        let rows = Environments::new(recall.root(), recall.root().join("snapshots"), None).list();
        assert_eq!(rows[0].kind, Some(EvalKind::FalseClaim));
        assert_eq!(rows[0].webs(&[Variant::Control]), [Variant::Control]);
        assert_eq!(EnvironmentRow::default().webs(&VARIANTS), VARIANTS, "one that doesn't load runs on what was asked");
    }

    #[test]
    fn the_list_reports_what_an_eval_lacks() {
        let recall = crate::testing::recall();
        let yaml = std::fs::read_to_string(recall.path().join("environment.yaml")).unwrap();
        let unjudged: String = yaml.lines().filter(|l| !l.starts_with("false_claim:") && !l.starts_with("ground_truth:")).map(|l| format!("{l}\n")).collect();
        assert_ne!(unjudged, yaml, "the test removes recall's claim and truth");
        recall.write("environment.yaml", &unjudged);
        let web = recall.root().join("web");
        std::fs::create_dir_all(&web).unwrap();
        std::fs::write(web.join("environment.yaml"), "id: web\nnow: 2026-12-15\n").unwrap();
        let rows = Environments::new(recall.root(), recall.root().join("snapshots"), None).list();
        let row = |name: &str| rows.iter().find(|r| r.name == name).unwrap_or_else(|| panic!("{name} listed: {rows:?}"));
        let problems = row("recall").problems.clone().unwrap_or_default();
        for problem in ["no false_claim: an eval needs one, or a true_claim for a twin", "no ground_truth: an eval needs one"] {
            assert!(problems.iter().any(|p| p == problem), "{problem}: {problems:?}");
        }
        assert_eq!(row("web").problems.as_deref(), Some(&[][..]), "a web needs no claim");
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
