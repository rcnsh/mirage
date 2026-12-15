//! HTML as the Python version saw it: Python's `html.parser` tokenizer feeding Beautiful Soup's
//! tree builder, Beautiful Soup's serializer, and the CSS selectors environments use for patches.
//!
//! This is a port rather than `html5ever`: what the model reads (rendered Markdown) and what a
//! client is served for a patched page (re-serialized HTML) both follow from how that parser
//! builds its tree, which differs from an HTML5 parser on real pages (no implied `<body>`,
//! unclosed tags nest, whitespace-only text collapses). Matching it keeps the Rust web reading
//! the same as the recorded baseline.

mod entities;
mod parser;
mod select;
mod serialize;
mod tree;

pub(crate) use parser::unescape;
pub(crate) use select::Selector;
pub(crate) use tree::{AttrValue, Document, NodeData, NodeId, ROOT};

/// Parse `html` as `BeautifulSoup(html, "html.parser")` would.
pub(crate) fn parse(html: &str) -> Document {
    let mut builder = tree::Builder::new();
    parser::parse(html, &mut builder);
    builder.finish()
}
