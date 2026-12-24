//! A screen with a list. Its items sit in the sidebar under the screen's row ([`ListDetail::nested`]),
//! and the main column ([`ListDetail::build`]) is the open one, or with none open the list view: a
//! table of them all under a tools row.
//!
//! The keyboard model for every list lives here ([`Rows`]): the list is one Tab stop entering on the
//! selected row, arrows move focus without opening, Return or Space opens, the Menu key or Shift+F10
//! opens its menu. Focus shows as a ring inside the row, selection as its fill, so the two read apart.

use rune::{El, ScrollSpec, TxHandler, col, row, text};
use rune_kit::Kit;

use crate::theme::{size, space};
use crate::ui::context::{self, Target};

/// How a row is drawn: nested in the sidebar, a line of the list view's table, or a row of a list
/// inside a screen, its second line under its first.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Nested,
    Line,
    Stacked,
}

/// A column of a list view: what its head says, and how wide it is.
pub struct Column {
    head: String,
    width: Width,
    end: bool,
}

#[derive(Clone, Copy)]
enum Width {
    Share(f32, f32),
    Fixed(f32),
}

impl Column {
    /// A share of the room the fixed columns leave, never under `min`.
    pub fn share(head: &str, share: f32, min: f32) -> Column {
        Column { head: head.to_owned(), width: Width::Share(share, min), end: false }
    }

    /// As wide as `width` while there is room, narrower in a small window.
    pub fn fixed(head: &str, width: f32) -> Column {
        Column { head: head.to_owned(), width: Width::Fixed(width), end: false }
    }

    /// Set against the column's end, as a number is.
    pub fn end(mut self) -> Column {
        self.end = true;
        self
    }

    fn cell(&self, el: El) -> El {
        let cell = match self.width {
            Width::Share(share, min) => row().grow(share).shrink().w(0.0).min_w(min),
            Width::Fixed(width) => row().w(width).shrink().min_w(0.0),
        };
        let cell = if self.end { cell.justify_end() } else { cell };
        cell.items_center().child(el.shrink().min_w(0.0))
    }
}

/// The room at a list view row's end for an item's [`mark`](Item::mark).
const MARK: f32 = 16.0;
const COLUMN_GAP: f32 = 14.0;

pub struct Item {
    id: String,
    key: String,
    primary: String,
    primary_el: Option<El>,
    cells: Vec<El>,
    secondary: Option<El>,
    trailing: Option<El>,
    mark: Option<(El, String)>,
    on_select: Option<TxHandler>,
    menu: Option<Target>,
    label: Option<String>,
}

impl Item {
    /// `id` is what [`ListDetail::selected`] is compared with.
    pub fn new(id: impl Into<String>, key: impl Into<String>, primary: impl Into<String>) -> Self {
        Item { id: id.into(), key: key.into(), primary: primary.into(), primary_el: None, cells: Vec::new(), secondary: None, trailing: None, mark: None, on_select: None, menu: None, label: None }
    }

    /// It names the row unless [`label`](Self::label) does.
    pub fn primary_el(mut self, el: El) -> Self {
        self.primary_el = Some(el);
        self
    }

    /// What the list view shows in each column after the first ([`ListDetail::columns`]), in order.
    pub fn cells(mut self, cells: impl IntoIterator<Item = El>) -> Self {
        self.cells = cells.into_iter().collect();
        self
    }

    pub fn secondary(self, k: &Kit, s: impl Into<String>) -> Self {
        self.secondary_el(text(s.into()).font(k.ty.ui).color(k.c.text_muted).truncate())
    }

    pub fn secondary_el(mut self, el: El) -> Self {
        self.secondary = Some(el);
        self
    }

    /// What sits at the row's end. Wrapped in [`reveal`](crate::ui::reveal) with the row's key, it
    /// shows only under the pointer or the keyboard.
    pub fn trailing(mut self, el: El) -> Self {
        self.trailing = Some(el);
        self
    }

    /// The small state mark at the row's end (a spinner, a bad dot), in the sidebar and in a list
    /// view with [columns](ListDetail::columns). `says` is what it means, which names the row after
    /// its own name.
    pub fn mark(mut self, el: El, says: impl Into<String>) -> Self {
        self.mark = Some((el, says.into()));
        self
    }

    pub fn on_select<M>(mut self, handler: impl rune::IntoPressHandler<M>) -> Self {
        self.on_select = Some(handler.into_tx_handler());
        self
    }

    /// The Menu key and Shift+F10 open it on the focused row.
    pub fn menu_on(mut self, target: Target) -> Self {
        self.menu = Some(target);
        self
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    fn build(self, k: &Kit, selected: bool, form: Form, columns: Option<&[Column]>) -> El {
        let name = if selected || form != Form::Nested { k.ty.ui_medium } else { k.ty.ui };
        let ink = if selected || form != Form::Nested { k.c.text_base } else { k.c.text_muted };
        let mut label = self.label;
        if form == Form::Nested
            && label.is_none()
            && let Some((_, says)) = &self.mark
        {
            label = Some(format!("{}, {says}", self.primary));
        }
        let primary = match self.primary_el {
            Some(el) => el.shrink().min_w(0.0),
            None => text(self.primary).font(name).color(ink).shrink().truncate(),
        };
        // The ring is drawn inside the row, so a scroll clip never cuts it.
        let ring = 2.0;
        let base = match form {
            Form::Stacked if self.secondary.is_some() => col().py(6.0).gap(space::HAIR),
            Form::Stacked => col().h(size::ROW).justify_center(),
            Form::Line | Form::Nested => row().h(size::ROW).gap(if form == Form::Line { COLUMN_GAP } else { space::S }).items_center(),
        };
        let mut el = base
            .key(if form == Form::Line { format!("list-{}", self.key) } else { self.key })
            .role("option")
            .checked(selected)
            .focusable(true)
            .focus_selected(selected)
            .press_on_return()
            .focus_ring(ring, -ring, k.c.border_focus)
            .focus_ring_radius(k.radius.md)
            .w_full()
            .px(space::S)
            .radius(k.radius.md)
            .hover_group()
            .fill(if selected { k.c.layer_02 } else { k.c.bg_base });
        el = match form {
            Form::Nested => el.child(primary.grow(1.0)).children(self.mark.map(|(m, _)| row().w(size::ICON).center().child(m).a11y_hidden())),
            Form::Line if columns.is_some() => {
                let mut cells = std::iter::once(primary).chain(self.cells);
                let row = columns.into_iter().flatten().fold(el, |row, column| row.child(column.cell(cells.next().unwrap_or_else(rune::el))));
                // The row is named by its cells, so the mark says its own words after them.
                row.child(rune::row().w(MARK).center().children(self.mark.map(|(m, says)| rune::row().role("img").label(says).child(m.a11y_hidden()))))
            }
            Form::Line => {
                let second = self.secondary.unwrap_or_else(rune::el);
                // The trailing words sit inside the second column, so a row with them keeps its
                // columns under the heads.
                let second = row().grow(2.0).shrink().w(0.0).gap(space::S).items_center().child(row().grow(1.0).shrink().min_w(0.0).child(second)).children(self.trailing);
                el.child(row().grow(3.0).shrink().w(0.0).child(primary)).child(second)
            }
            Form::Stacked => {
                let mut first = row().w_full().gap(space::S).items_center().child(primary);
                if let Some(t) = self.trailing {
                    first = first.child(rune::row().grow(1.0)).child(t);
                }
                el.child(first).children(self.secondary)
            }
        };
        if let Some(l) = label {
            el = el.label(l);
        }
        // A row that opens something answers the pointer. The selected row keeps its fill under the
        // pointer, so hovering a row never reads as selecting it (and pressing it again opens what
        // is already open); a row with no press gets no hover.
        if let Some(h) = self.on_select {
            el = el.on_press(h);
            if !selected {
                el = k.interactive_with(el, k.c.layer_01, k.c.layer_03);
            }
        }
        if let Some(target) = self.menu {
            el = el.on_secondary_press(context::opens(target));
        }
        el
    }
}

pub struct Rows {
    key: String,
    label: String,
    items: Vec<Item>,
    selected: Option<String>,
    form: Form,
    columns: Option<Vec<Column>>,
}

impl Rows {
    pub fn new(key: impl Into<String>, label: impl Into<String>) -> Self {
        Rows { key: key.into(), label: label.into(), items: Vec::new(), selected: None, form: Form::Stacked, columns: None }
    }

    pub fn item(mut self, item: Item) -> Self {
        self.items.push(item);
        self
    }

    pub fn items(mut self, items: impl IntoIterator<Item = Item>) -> Self {
        self.items.extend(items);
        self
    }

    /// Tab enters the list on it.
    pub fn selected(mut self, id: Option<&str>) -> Self {
        self.selected = id.map(str::to_owned);
        self
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn build(self, k: &Kit) -> El {
        // Manual activation: arrowing only moves focus, since opening a row replaces what the main
        // column shows (and may load it), and Return opens it. The ends stop rather than wrap, as a
        // list does.
        let two_lines = self.items.iter().any(|i| i.secondary.is_some());
        let mut list = col().key(self.key).role("listbox").label(self.label).focus_group().no_focus_follows().focus_group_wrap(false).w_full().gap(match self.form {
            Form::Nested => 1.0,
            Form::Stacked if two_lines => space::HAIR,
            Form::Line | Form::Stacked => 0.0,
        });
        for item in self.items {
            let selected = self.selected.as_deref() == Some(item.id.as_str());
            list = list.child(item.build(k, selected, self.form, self.columns.as_deref()));
        }
        list
    }
}

/// Every key is the screen's, so tests and the live test keep finding what they did.
pub struct ListDetail {
    key: String,
    list_key: String,
    title: String,
    heads: Option<[String; 2]>,
    columns: Option<Vec<Column>>,
    new: Option<(String, TxHandler)>,
    new_label: String,
    notices: Vec<El>,
    empty: Option<[String; 2]>,
    items: Vec<Item>,
    selected: Option<String>,
    detail: Option<(String, El, bool)>,
}

impl ListDetail {
    /// `title` is what the items are, in the plural: "Chats".
    pub fn new(key: impl Into<String>, list_key: impl Into<String>, title: impl Into<String>) -> Self {
        ListDetail {
            key: key.into(),
            list_key: list_key.into(),
            title: title.into(),
            heads: None,
            columns: None,
            new: None,
            new_label: "New".into(),
            notices: Vec::new(),
            empty: None,
            items: Vec::new(),
            selected: None,
            detail: None,
        }
    }

    /// What the list view's two columns hold: an item's name and its second line.
    pub fn heads(mut self, primary: &str, secondary: &str) -> Self {
        self.heads = Some([primary.to_owned(), secondary.to_owned()]);
        self
    }

    /// The list view as a table: an item's name under the first column, its [cells](Item::cells)
    /// under the rest. It takes the place of [`heads`](Self::heads).
    pub fn columns(mut self, columns: impl IntoIterator<Item = Column>) -> Self {
        self.columns = Some(columns.into_iter().collect());
        self
    }

    /// The list view's primary action, keyed `key`.
    pub fn new_action<M>(mut self, key: impl Into<String>, label: impl Into<String>, handler: impl rune::IntoPressHandler<M>) -> Self {
        self.new = Some((key.into(), handler.into_tx_handler()));
        self.new_label = label.into();
        self
    }

    /// A line above whatever the main column shows.
    pub fn notice(mut self, el: El) -> Self {
        self.notices.push(el);
        self
    }

    /// What the list view says with no items: a heading and a sentence.
    pub fn empty(mut self, title: &str, about: &str) -> Self {
        self.empty = Some([title.to_owned(), about.to_owned()]);
        self
    }

    pub fn item(mut self, item: Item) -> Self {
        self.items.push(item);
        self
    }

    pub fn items(mut self, items: impl IntoIterator<Item = Item>) -> Self {
        self.items.extend(items);
        self
    }

    pub fn selected(mut self, id: Option<&str>) -> Self {
        self.selected = id.map(str::to_owned);
        self
    }

    /// The open item, scrolling as a whole: one long page. Without a detail the main column is the
    /// list view.
    pub fn detail_scrolls(mut self, key: impl Into<String>, el: El) -> Self {
        self.detail = Some((key.into(), el, true));
        self
    }

    /// The open item, scrolling its own parts (a chat's transcript between a header and a composer).
    pub fn detail(mut self, key: impl Into<String>, el: El) -> Self {
        self.detail = Some((key.into(), el, false));
        self
    }

    /// The items for the sidebar, behind a guide line under the screen's row. `k` is the sidebar's kit.
    pub fn nested(self, k: &Kit) -> Option<El> {
        if self.items.is_empty() {
            return None;
        }
        let rows = Rows { key: format!("{}-rows", self.list_key), label: self.title, items: self.items, selected: self.selected, form: Form::Nested, columns: None };
        Some(col().key(self.list_key).w_full().pl(15.0).pt(1.0).pb(space::XS).child(col().w_full().pl(space::S).border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_base).child(rows.build(k))))
    }

    /// The main column.
    pub fn build(self, k: &Kit) -> El {
        let mut screen = col().key(self.key).w_full().h_full().min_h(0.0);
        if !self.notices.is_empty() {
            screen = screen.child(col().w_full().px(size::INSET).pb(space::S).gap(space::S).children(self.notices));
        }
        if let Some((key, el, scrolls)) = self.detail {
            let mut d = col().key(key).w_full().grow(1.0).min_h(0.0);
            if scrolls {
                d = d.scroll(ScrollSpec::default());
            }
            return screen.child(d.child(el));
        }
        let n = self.items.len();
        let noun = self.title.to_lowercase();
        let count = if n == 1 { format!("1 {}", noun.strip_suffix('s').unwrap_or(&noun)) } else { format!("{n} {noun}") };
        let mut tools = super::tools(k).child(super::faint(k, count).key(format!("{}-count", self.list_key)).grow(1.0).shrink().truncate());
        let new = self.new.map(|(key, h)| super::button::primary(self.new_label.clone()).on_press(h).build(k).key(key));
        let body = if n == 0 {
            let [title, about] = self.empty.unwrap_or_else(|| [format!("No {noun} yet"), String::new()]);
            col().w_full().px(space::S).child(super::empty_state(k, &format!("{}-empty", self.list_key), &title, &about, new))
        } else {
            tools = tools.children(new);
            let mut table = col().w_full();
            let name = |s: String| text(s).font(crate::theme::head(k)).color(k.c.text_faint).truncate();
            let heads = match (&self.columns, self.heads) {
                (Some(columns), _) => Some(columns.iter().fold(row(), |heads, column| heads.child(column.cell(name(column.head.clone())))).child(row().w(MARK))),
                (None, Some([primary, secondary])) => {
                    let head = |s: String, share: f32| row().grow(share).shrink().w(0.0).child(name(s));
                    Some(row().child(head(primary, 3.0)).child(head(secondary, 2.0)))
                }
                (None, None) => None,
            };
            if let Some(heads) = heads {
                // The rows' fills run 8 past the text on each side; the hairline stops with the text.
                let heads = heads.w_full().h(size::ROW).gap(COLUMN_GAP).items_center();
                table = table.child(col().key(format!("{}-heads", self.list_key)).w_full().px(space::S).fill(k.c.bg_base).sticky_top(0.0).child(heads).child(super::rule(k)));
            }
            let rows = Rows { key: format!("{}-table", self.list_key), label: self.title, items: self.items, selected: None, form: Form::Line, columns: self.columns };
            table.child(col().w_full().pt(space::XS).child(rows.build(k)))
        };
        // Rows inset their text 8, so a row's name starts on the content's inset.
        let inset = size::INSET - space::S;
        screen.child(tools).child(col().key(format!("{}-view", self.list_key)).w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(col().w_full().px(inset).pb(space::XXL).child(body)))
    }
}
