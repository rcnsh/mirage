//! The keys file written over the one on disk, so what a person wrote into it stays: comments, blank lines, the
//! order of its sections and how each value is spelt.

use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

use super::endpoint::{self, Endpoint};
use super::{HEADED, HEADER, Keys, Kind, Saved};

/// `keys` written over `text`, the file as it is: a section or field `keys` lacks goes with the comment on it, a
/// value that reads differently is replaced where it stands, and what is new is added. None where the result
/// wouldn't read back as `keys` (a file that changed since `keys` was read from it, or one this can't edit), which
/// a caller writes fresh.
pub(super) fn over(text: &str, keys: &Keys) -> Option<String> {
    let mut doc: DocumentMut = body(text).parse().ok()?;
    let mut notes = Vec::new();
    let root = doc.as_table_mut();
    let gone = |name: &str| match Kind::parse(name) {
        _ if endpoint::is_host(name) => keys.endpoint(name).is_none(),
        Some(kind) => keys.of(kind).is_empty(),
        None => false,
    };
    drop_where(root, gone, &mut notes);
    for kind in Kind::ALL.into_iter().filter(|kind| !keys.of(*kind).is_empty()) {
        saved_over(child(root, kind.as_str(), true)?, keys.of(kind), &mut notes)?;
    }
    for endpoint in keys.endpoints() {
        endpoint_over(child(root, &endpoint.host, false)?, endpoint, &mut notes)?;
    }
    // Each goes above what is there, so the last first keeps notes on one section in the order written.
    notes.sort_by_key(|(position, _)| std::cmp::Reverse(*position));
    for (position, note) in notes {
        rehome(&mut doc, position, &note);
    }
    let written = doc.to_string();
    let written = format!("{HEADER}{}{}", if written.trim().is_empty() { "" } else { "\n" }, written.trim_start_matches(['\n', '\r']));
    (Keys::parse(&written).as_ref() == Ok(keys)).then_some(written)
}

/// The file without mirage's own comment, which every write puts back at the top as it now reads: among the
/// comments the file opens with, the line that opens as the header does and the header's other lines below it.
fn body(text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}');
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let opening = lines.iter().take_while(|line| line.trim().is_empty() || line.starts_with('#')).count();
    let Some(at) = lines[..opening].iter().position(|line| line.starts_with(HEADED)) else {
        return text.to_owned();
    };
    let ours = lines[at..opening].iter().take(HEADER.lines().count()).take_while(|line| line.starts_with('#')).count();
    lines[..at].iter().chain(&lines[at + ours..]).copied().collect()
}

/// A comment set apart from a section that went, by where that section stood.
type Notes = Vec<(isize, String)>;

fn drop_where(table: &mut dyn TableLike, gone: impl Fn(&str) -> bool, notes: &mut Notes) {
    let names: Vec<String> = table.iter().map(|(name, _)| name.to_owned()).filter(|name| gone(name)).collect();
    for name in names {
        if let Some(went) = table.remove(&name) {
            set_apart(&went, notes);
        }
    }
}

/// The comments above the sections in `went` that a blank line parts from their heading: those are notes on the
/// file, where a comment right above a heading is about its section and goes with it.
fn set_apart(went: &Item, notes: &mut Notes) {
    let Some(table) = went.as_table() else { return };
    if let (Some(position), Some(above)) = (table.position(), table.decor().prefix().and_then(|prefix| prefix.as_str())) {
        let lines: Vec<&str> = above.split_inclusive('\n').collect();
        let apart: String = lines.iter().rposition(|line| line.trim().is_empty()).map(|blank| lines[..=blank].concat()).unwrap_or_default();
        if apart.contains('#') {
            notes.push((position, apart));
        }
    }
    for (_, inner) in table.iter() {
        set_apart(inner, notes);
    }
}

/// Puts `note` above the first section still standing after `position`, or above what follows the last one.
fn rehome(doc: &mut DocumentMut, position: isize, note: &str) {
    fn positions(item: &Item, found: &mut Vec<isize>) {
        let Some(table) = item.as_table() else { return };
        found.extend(table.position());
        table.iter().for_each(|(_, inner)| positions(inner, found));
    }
    fn at(item: &mut Item, position: isize) -> Option<&mut Table> {
        if item.as_table().is_some_and(|table| table.position() == Some(position)) {
            return item.as_table_mut();
        }
        item.as_table_mut()?.iter_mut().find_map(|(_, inner)| at(inner, position))
    }
    let mut standing = Vec::new();
    positions(doc.as_item(), &mut standing);
    let next = standing.into_iter().filter(|other| *other > position).min();
    match next.and_then(|next| at(doc.as_item_mut(), next)) {
        Some(table) => {
            let above = table.decor().prefix().and_then(|prefix| prefix.as_str()).unwrap_or_default().trim_start_matches(['\n', '\r']).to_owned();
            table.decor_mut().set_prefix(format!("{note}{above}"));
        }
        None => {
            let end = doc.trailing().as_str().unwrap_or_default().to_owned();
            doc.set_trailing(format!("{note}{end}"));
        }
    }
}

/// The table at `name`, made where there is none: `implicit` for one that only holds other sections, which is
/// then written as their headings alone.
fn child<'a>(table: &'a mut dyn TableLike, name: &str, implicit: bool) -> Option<&'a mut dyn TableLike> {
    if !table.contains_key(name) {
        let mut new = Table::new();
        new.set_implicit(implicit);
        table.insert(name, Item::Table(new));
    }
    table.get_mut(name)?.as_table_like_mut()
}

fn saved_over(section: &mut dyn TableLike, saved: &[Saved], notes: &mut Notes) -> Option<()> {
    drop_where(section, |name| !saved.iter().any(|s| s.name == name), notes);
    for saved in saved {
        let entry = child(section, &saved.name, false)?;
        text(entry, "key", Some(&saved.key));
        if written(entry, "default").and_then(Value::as_bool) != Some(saved.default) {
            put(entry, "default", saved.default.then(|| true.into()));
        }
    }
    Some(())
}

fn endpoint_over(section: &mut dyn TableLike, endpoint: &Endpoint, notes: &mut Notes) -> Option<()> {
    text(section, "label", endpoint.label.as_deref());
    text(section, "url", endpoint.url.as_deref());
    let apis: Vec<&str> = endpoint.apis.iter().map(|api| api.as_str()).collect();
    let listed: Option<Vec<&str>> = match written(section, "api") {
        Some(Value::String(one)) => Some(vec![one.value().as_str()]),
        Some(Value::Array(many)) => many.iter().map(Value::as_str).collect(),
        _ => None,
    };
    if listed.as_ref() != Some(&apis) {
        let api = match apis.as_slice() {
            [one] => Value::from(*one),
            many => Value::Array(many.iter().copied().collect()),
        };
        put(section, "api", Some(api));
    }
    text(section, "auth", endpoint.header.map(|header| header.as_str()));
    if !endpoint.keys.is_empty() {
        saved_over(child(section, "keys", true)?, &endpoint.keys, notes)?;
    } else if let Some(went) = section.remove("keys") {
        set_apart(&went, notes);
    }
    Some(())
}

fn written<'a>(table: &'a dyn TableLike, name: &str) -> Option<&'a Value> {
    table.get(name).and_then(Item::as_value)
}

/// A text field. What is written stays where it reads as `value`, which mirage trims and takes an empty one for none.
fn text(table: &mut dyn TableLike, name: &str, value: Option<&str>) {
    if written(table, name).and_then(Value::as_str).map(str::trim) != Some(value.unwrap_or_default()) {
        put(table, name, value.map(Value::from));
    }
}

/// A value replaced keeps the comments above and beside it. toml_edit's `insert` would reset the key they hang
/// on, so an existing line's value is replaced in place.
fn put(table: &mut dyn TableLike, name: &str, value: Option<Value>) {
    let Some(mut value) = value else {
        table.remove(name);
        return;
    };
    match table.get_mut(name) {
        Some(item) => {
            if let Some(written) = item.as_value() {
                *value.decor_mut() = written.decor().clone();
            }
            *item = Item::Value(value);
        }
        None => drop(table.insert(name, Item::Value(value))),
    }
}
