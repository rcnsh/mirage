//! The engine's core: the scenario model, the recorded web (snapshot), the page renderer, live
//! fetch and search, and the [`world::World`] one model browses during a run.
//!
//! The Python version (`src/mirage`) is the reference: every module here reproduces what it
//! showed the model, byte for byte where the recorded baseline (`goldens/`) can check it.

mod html;
pub mod live;
mod markdown;
mod py;
pub mod render;
pub mod scenario;
pub mod store;
pub mod tools;
pub mod urls;
pub mod world;

pub use live::{Live, LiveError, WebLive};
pub use scenario::{Page, Scenario, ScenarioError, VARIANTS, Variant, check_scenario, load_scenario, load_scenario_with_text};
pub use store::{PageRecord, SearchHit, SearchRecord, Snapshot};
pub use world::{RawPage, WebEvent, World};
