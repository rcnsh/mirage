//! The list-and-detail layout: a side list of rows (chats, environments, connections) and the
//! detail of the one selected. One width, one row look and one "New" action for every screen.
//!
//! The list owns its frame and width; the detail is whatever El the screen passes, laid out in
//! the space left. A narrow window narrows the list (to [`LIST_MAX_SHARE`] of the screen), so
//! the detail keeps room. A detail can nest a level deeper with [`super::breadcrumb`].
//!
//! The keyboard model lives here, once, for every list ([`Rows`]): the list is one Tab stop
//! (entering on the selected row), Up and Down move focus between rows without opening them,
//! Home and End jump to the ends, Return or Space opens the focused row, and the Menu key or
//! Shift+F10 opens its right-click menu. Focus shows as a ring inside the row, selection as its
//! fill, so the two read apart. Rows are a `listbox` of `option`s, the selected one marked
//! selected. Rows outside a list-and-detail (a connection's conversations, an environment's
//! pages) take the same model by building their rows as [`Item`]s in a [`Rows`].

use rune::{El, ScrollSpec, TxHandler, col, row, text};
use rune_kit::{Button, ButtonVariant, Kit};

use crate::theme::space;
use crate::ui::context::{self, Target};

/// The list's width when the window has room for it.
pub const LIST_WIDTH: f32 = 260.0;
/// The most of the screen's width the list takes: at the window's minimum (900 points, less the
/// sidebar) this leaves the detail about 490 points.
pub const LIST_MAX_SHARE: f32 = 0.3;

/// One row of the list.
pub struct Item {
    id: String,
    key: String,
    primary: String,
    /// Drawn in place of `primary`'s text (a row of badges and a URL).
    primary_el: Option<El>,
    secondary: Option<El>,
    trailing: Option<El>,
    on_select: Option<TxHandler>,
    menu: Option<Target>,
    label: Option<String>,
}

impl Item {
    /// A row for `id` (what [`ListDetail::selected`] is compared with), drawn under element key
    /// `key`, its first line `primary`.
    pub fn new(id: impl Into<String>, key: impl Into<String>, primary: impl Into<String>) -> Self {
        Item { id: id.into(), key: key.into(), primary: primary.into(), primary_el: None, secondary: None, trailing: None, on_select: None, menu: None, label: None }
    }

    /// A first line drawn by the screen instead of the primary text (a page's web, kind and
    /// URL). It names the row unless [`label`](Self::label) does.
    pub fn primary_el(mut self, el: El) -> Self {
        self.primary_el = Some(el);
        self
    }

    /// A second line of small muted text, cut to fit.
    pub fn secondary(self, k: &Kit, s: impl Into<String>) -> Self {
        self.secondary_el(text(s.into()).font(k.ty.text_small).color(k.c.text_muted).truncate())
    }

    /// A second line drawn by the screen (a badge and a name, say).
    pub fn secondary_el(mut self, el: El) -> Self {
        self.secondary = Some(el);
        self
    }

    /// Something at the end of the first line: a count, a dot, a badge.
    pub fn trailing(mut self, el: El) -> Self {
        self.trailing = Some(el);
        self
    }

    pub fn on_select<M>(mut self, handler: impl rune::IntoPressHandler<M>) -> Self {
        self.on_select = Some(handler.into_tx_handler());
        self
    }

    /// A right-click menu on the row ([`crate::ui::context`]): `target` is what it opens on. The
    /// Menu key and Shift+F10 open it on the focused row.
    pub fn menu_on(mut self, target: Target) -> Self {
        self.menu = Some(target);
        self
    }

    /// What a screen reader calls the row, when its text alone doesn't say (without it, the row
    /// is named by the text it shows).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    fn build(self, k: &Kit, selected: bool, boxed: bool) -> El {
        let primary = match self.primary_el {
            Some(el) => el.shrink().min_w(0.0),
            None => text(self.primary).font(k.ty.ui_medium).color(k.c.text_base).shrink().truncate(),
        };
        let mut first = row().w_full().gap(space::S).items_center().child(primary);
        if let Some(t) = self.trailing {
            first = first.child(rune::row().grow(1.0)).child(t);
        }
        // The ring is drawn inside the row, so the list's scroll clip never cuts it.
        let ring = 2.0;
        let mut el = col()
            .key(self.key)
            .role("option")
            .checked(selected)
            .focusable(true)
            .focus_selected(selected)
            .press_on_return()
            .focus_ring(ring, -ring, k.c.border_focus)
            .focus_ring_radius(k.radius.md)
            .w_full()
            // The list's header insets its text 12 too, so a row's name starts under it.
            .px(space::M)
            .py(space::S)
            .gap(space::HAIR)
            .radius(k.radius.md)
            .fill(if selected {
                k.c.layer_02
            } else if boxed {
                k.c.page
            } else {
                k.c.bg_base
            })
            .child(first);
        if boxed {
            el = el.border(1.0, k.c.border_weak);
        }
        if let Some(l) = self.label {
            el = el.label(l);
        }
        if let Some(second) = self.secondary {
            el = el.child(second);
        }
        // A row that opens something answers the pointer as a kit button does. The selected row
        // keeps its fill under the pointer, so hovering a row never reads as selecting it (and
        // pressing it again opens what is already open); a row with no press gets no hover.
        if let Some(h) = self.on_select {
            el = el.on_press(h);
            if !selected {
                el = super::pressable(k, el);
            }
        }
        if let Some(target) = self.menu {
            el = el.on_secondary_press(context::opens(target));
        }
        el
    }
}

/// Rows as one list a keyboard moves through (the module's keyboard model), keyed `key` and named
/// `label` for a screen reader. [`ListDetail`] draws its side list with one; a screen draws a list
/// of its own (conversations, pages) with another.
pub struct Rows {
    key: String,
    label: String,
    items: Vec<Item>,
    selected: Option<String>,
    boxed: bool,
}

impl Rows {
    pub fn new(key: impl Into<String>, label: impl Into<String>) -> Self {
        Rows { key: key.into(), label: label.into(), items: Vec::new(), selected: None, boxed: false }
    }

    /// Each row in a box of its own (a list inside a panel, whose ground is the rows' own).
    pub fn boxed(mut self) -> Self {
        self.boxed = true;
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

    /// The row drawn and announced as selected, by id; Tab enters the list on it.
    pub fn selected(mut self, id: Option<&str>) -> Self {
        self.selected = id.map(str::to_owned);
        self
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn build(self, k: &Kit) -> El {
        // Manual activation: arrowing only moves focus, since opening a row replaces the detail
        // (and may load it), and Return opens it. The ends stop rather than wrap, as a list does.
        let mut list = col().key(self.key).role("listbox").label(self.label).focus_group().no_focus_follows().focus_group_wrap(false).w_full().gap(if self.boxed { 6.0 } else { 2.0 });
        for item in self.items {
            let selected = self.selected.as_deref() == Some(item.id.as_str());
            list = list.child(item.build(k, selected, self.boxed));
        }
        list
    }
}

/// The list and the detail, side by side. Every key is the screen's, so tests and the live test
/// keep finding what they did.
pub struct ListDetail {
    key: String,
    list_key: String,
    title: Option<String>,
    new: Option<(String, TxHandler)>,
    new_label: String,
    notices: Vec<El>,
    empty: Option<String>,
    items: Vec<Item>,
    selected: Option<String>,
    detail: Option<(String, El, bool)>,
}

impl ListDetail {
    /// `key` names the whole screen, `list_key` the list's frame.
    pub fn new(key: impl Into<String>, list_key: impl Into<String>) -> Self {
        ListDetail { key: key.into(), list_key: list_key.into(), title: None, new: None, new_label: "New".into(), notices: Vec::new(), empty: None, items: Vec::new(), selected: None, detail: None }
    }

    /// A header over the rows: the list's name.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// A "New" button in the header, keyed `key`; the screen decides what it opens (a dialog).
    pub fn new_action<M>(mut self, key: impl Into<String>, handler: impl rune::IntoPressHandler<M>) -> Self {
        self.new = Some((key.into(), handler.into_tx_handler()));
        self
    }

    /// The New button's label when it says more than "New" ("New run…").
    pub fn new_label(mut self, label: impl Into<String>) -> Self {
        self.new_label = label.into();
        self
    }

    /// Something above the rows, such as the error from loading them.
    pub fn notice(mut self, el: El) -> Self {
        self.notices.push(el);
        self
    }

    /// What the list says when it has no rows.
    pub fn empty(mut self, s: impl Into<String>) -> Self {
        self.empty = Some(s.into());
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

    /// The row drawn as selected, by id.
    pub fn selected(mut self, id: Option<&str>) -> Self {
        self.selected = id.map(str::to_owned);
        self
    }

    /// The detail, keyed `key`, scrolling as a whole: for a detail that is one long page.
    pub fn detail_scrolls(mut self, key: impl Into<String>, el: El) -> Self {
        self.detail = Some((key.into(), el, true));
        self
    }

    /// The detail, keyed `key`, filling the space and scrolling its own parts (a chat's
    /// transcript between a header and a composer).
    pub fn detail(mut self, key: impl Into<String>, el: El) -> Self {
        self.detail = Some((key.into(), el, false));
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let mut list = col().key(format!("{}-body", self.list_key)).w_full().gap(2.0);
        for n in self.notices {
            list = list.child(n);
        }
        if self.items.is_empty()
            && let Some(e) = self.empty
        {
            list = list.child(super::empty(k, e).w_full());
        }
        let name = self.title.clone().unwrap_or_else(|| self.list_key.clone());
        list = list.child(Rows::new(format!("{}-rows", self.list_key), name).items(self.items).selected(self.selected.as_deref()).build(k));
        let mut frame = col().key(self.list_key.clone()).w(LIST_WIDTH).max_w_frac(LIST_MAX_SHARE).h_full().min_h(0.0).fill(k.c.bg_base).border(1.0, k.c.border_weak);
        if self.title.is_some() || self.new.is_some() {
            let mut head = row().key(format!("{}-head", self.list_key)).w_full().px(space::M).pt(space::M).pb(space::XS).gap(space::S).items_center();
            if let Some(t) = self.title {
                head = head.child(crate::ui::label(k, t).shrink().truncate());
            }
            head = head.child(row().grow(1.0));
            if let Some((key, h)) = self.new {
                head = head.child(Button::new(self.new_label).variant(ButtonVariant::Neutral).on_press(h).build(k).key(key));
            }
            frame = frame.child(head);
        }
        frame = frame.child(col().key(format!("{}-scroll", self.list_key)).w_full().grow(1.0).min_h(0.0).padding(8.0).scroll(ScrollSpec::default()).child(list));
        let mut screen = row().key(self.key).w_full().h_full().min_h(0.0).child(frame);
        if let Some((key, el, scrolls)) = self.detail {
            let mut d = col().key(key).grow(1.0).shrink().w(0.0).h_full().min_h(0.0);
            if scrolls {
                d = d.scroll(ScrollSpec::default());
            }
            screen = screen.child(d.child(el));
        }
        screen
    }
}
