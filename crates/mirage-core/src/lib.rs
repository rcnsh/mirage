//! The engine's core: the scenario model, the recorded web (snapshot), the page renderer, live
//! fetch and search, the [`world::World`] one model browses during a run, the scenario
//! [`library`] the Builder and `mirage new` work on, and (feature `preview`) the browser preview.
//!
//! Every module here was ported from the Python version (gone since `ca703cd`) and reproduces what
//! it showed the model, byte for byte where the recorded baseline (`goldens/`) can check it.

mod html;
pub mod keyless;
pub mod library;
pub mod live;
mod markdown;
#[cfg(feature = "preview")]
pub mod preview;
pub mod py;
pub mod render;
pub mod scenario;
pub mod store;
pub mod tools;
pub mod urls;
pub mod world;

pub use library::{LibraryError, Scenarios};
pub use live::{Live, LiveError, Search, SearchProvider, WebLive};
pub use scenario::{Page, Scenario, ScenarioError, VARIANTS, Variant, check_scenario, load_scenario, load_scenario_with_text};
pub use store::{PageRecord, SearchHit, SearchRecord, Snapshot};
pub use world::{RawPage, WebEvent, World};
