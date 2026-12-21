//! The engine's core: the environment model, the recorded web (snapshot), the page renderer, live
//! fetch and search, and the [`world::World`] one model browses during a run.

pub mod dates;
pub mod edit;
pub mod environment;
pub mod home;
mod html;
pub mod keyless;
pub mod keys;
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
    Environment, EnvironmentError, EvalKind, HistoryCall, HistoryTurn, Page, PageSource, Promoted, Prompt, Role, VARIANTS, Variant, check, check_environment, check_eval, is_prompt_name,
    load_environment, load_environment_with_text, load_stamped,
};
pub use library::{Environments, LibraryError};
pub use live::{Live, LiveError, Search, SearchConfigError, SearchProvider, WebLive};
pub use store::{BraveResult, Fetcher, PageRecord, SearchHit, SearchRecord, Sent, Snapshot, Unanswered, WebDigest};
pub use world::{FetchFailure, RawPage, WebEvent, World};
