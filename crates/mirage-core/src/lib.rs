//! The engine's core: the environment model, the recorded web (snapshot), the page renderer, live
//! fetch and search, the [`world::World`] one model browses during a run, the environment
//! [`library`] the Builder and `mirage new` work on, and (feature `preview`) the browser preview.
//!
//! Every module here was ported from the Python version (gone since `ca703cd`) and reproduces what
//! it showed the model, byte for byte where the recorded baseline (`goldens/`) can check it.

pub mod edit;
pub mod environment;
mod html;
pub mod keyless;
pub mod library;
pub mod live;
mod markdown;
#[cfg(feature = "preview")]
pub mod preview;
pub mod py;
pub mod render;
pub mod shipped;
pub mod store;
pub mod tools;
pub mod urls;
pub mod world;

pub use environment::{Environment, EnvironmentError, HistoryTurn, Page, Promoted, Role, VARIANTS, Variant, check, check_environment, check_eval, load_environment, load_environment_with_text};
pub use library::{Environments, LibraryError};
pub use live::{Live, LiveError, Search, SearchProvider, WebLive};
pub use store::{PageRecord, SearchHit, SearchRecord, Snapshot};
pub use world::{RawPage, WebEvent, World};
