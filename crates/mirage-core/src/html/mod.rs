//! HTML as Python's `html.parser` tokenizer feeding Beautiful Soup's tree builder reads it,
//! Beautiful Soup's serializer, and the CSS selectors environments use for patches.
//!
//! Not `html5ever`: an HTML5 parser builds a different tree on real pages (no implied `<body>`
//! here, unclosed tags nest, whitespace-only text collapses), which changes both the rendered
//! Markdown and a patched page's HTML.

mod entities;
mod parser;
mod select;
mod serialize;
mod tree;

pub(crate) use entities::WINDOWS_1252;
pub(crate) use parser::unescape;
pub(crate) use select::Selector;
pub(crate) use tree::{AttrValue, Document, NodeData, NodeId, ROOT};

/// Parse `html` as `BeautifulSoup(html, "html.parser")` would.
pub(crate) fn parse(html: &str) -> Document {
    let mut builder = tree::Builder::new();
    parser::parse(html, &mut builder);
    builder.finish()
}
