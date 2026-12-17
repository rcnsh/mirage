//! The environment library: the app's folder of environments, as the Environments screen reads
//! and edits it.

use mirage_core::Environments;
use mirage_core::library::{EnvironmentDetail, EnvironmentRow, PagePreview, Saved};

use super::{Backend, err};

impl Backend {
    pub(super) fn library(&self) -> Environments {
        let s = self.settings();
        let f = self.folders();
        Environments::new(f.environments, f.snapshots, self.live(s.web.record))
    }

    /// Every environment in the library, by name.
    pub fn environments(&self) -> Vec<EnvironmentRow> {
        self.library().list()
    }

    pub fn environment(&self, name: &str) -> Result<EnvironmentDetail, String> {
        self.library().detail(name).map_err(err)
    }

    /// Saves `yaml` as the environment's file. With `expected` (the YAML the editor started
    /// from), refuses when the file no longer holds it, so an older buffer never overwrites a
    /// newer edit.
    pub fn environment_save(&self, name: &str, expected: Option<&str>, yaml: &str) -> Result<Saved, String> {
        self.library().save(name, expected, yaml).map_err(err)
    }

    /// What `mirage check` finds in `yaml` as the environment's file, without saving it.
    pub fn environment_check(&self, name: &str, yaml: &str) -> Result<Vec<String>, String> {
        self.library().check_text(name, yaml).map_err(err)
    }

    /// A new environment `name` built on `base`: everything it has, with room for pages of its own.
    pub fn environment_fork(&self, base: &str, name: &str) -> Result<EnvironmentDetail, String> {
        let library = self.library();
        let folder = library.folder(name).map_err(err)?;
        mirage_core::edit::create(&folder, name, Some(base)).map_err(err)?;
        library.detail(name).map_err(err)
    }

    pub fn environment_create(&self, name: &str) -> Result<EnvironmentDetail, String> {
        self.library().create(name).map_err(err)
    }

    /// `url` as the model reads it on each web of the environment.
    pub fn environment_page(&self, name: &str, url: &str) -> Result<PagePreview, String> {
        let library = self.library();
        self.block(library.page(name, url))?.map_err(err)
    }
}
