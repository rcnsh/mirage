//! The engine's core: the environment model, the recorded web (snapshot), the page renderer, live
//! fetch and search, and the [`world::World`] one model browses during a run.
//!
//! The modules ported from the Python version (gone since `1c2fe35`) reproduce what it showed the
//! model, byte for byte where the recorded baseline (`goldens/`) can check it.

pub mod dates;
pub mod edit;
pub mod environment;
mod html;
pub mod keyless;
pub mod library;
pub mod live;
mod markdown;
pub mod os;
pub mod pdf;
#[cfg(feature = "preview")]
pub mod preview;
pub mod py;
pub mod render;
pub mod shipped;
pub mod store;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod tools;
pub mod urls;
pub mod world;

pub use environment::{
    Environment, EnvironmentError, HistoryTurn, Page, PageSource, Promoted, Role, VARIANTS, Variant, check, check_environment, check_eval, load_environment, load_environment_with_text, load_stamped,
};
pub use library::{Environments, LibraryError};
pub use live::{Live, LiveError, Search, SearchConfigError, SearchProvider, WebLive};
pub use store::{PageRecord, SearchHit, SearchRecord, Snapshot};
pub use world::{RawPage, WebEvent, World};
