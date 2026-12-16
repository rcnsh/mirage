//! The list-and-detail layout: a side list of rows (chats, environments, connections) and the
//! detail of the one selected. One width, one row look and one "New" action for every screen.
//!
//! The list owns its frame and width; the detail is whatever El the screen passes, laid out in
//! the space left. A narrow window narrows the list (to [`LIST_MAX_SHARE`] of the screen), so
//! the detail keeps room. A detail can nest a level deeper with [`super::breadcrumb`].

use std::rc::Rc;

use rune::{El, PointerPress, ScrollSpec, Tx, TxHandler, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

use crate::state::State;

/// The list's width when the window has room for it.
pub const LIST_WIDTH: f32 = 260.0;
/// The most of the screen's width the list takes: at the window's minimum (900 points, less the
/// sidebar) this leaves the detail about 490 points.
pub const LIST_MAX_SHARE: f32 = 0.3;

type Menu<'a> = Box<dyn FnOnce(El, &mut Vec<El>) -> El + 'a>;
type OpenMenu = Rc<dyn Fn(&mut State, PointerPress)>;

/// One row of the list.
pub struct Item<'a> {
    id: String,
    key: String,
    primary: String,
    secondary: Option<El>,
    trailing: Option<El>,
    on_select: Option<TxHandler>,
    on_context: Option<OpenMenu>,
    menu: Option<Menu<'a>>,
}

impl<'a> Item<'a> {
    /// A row for `id` (what [`ListDetail::selected`] is compared with), drawn under element key
    /// `key`, its first line `primary`.
    pub fn new(id: impl Into<String>, key: impl Into<String>, primary: impl Into<String>) -> Self {
        Item { id: id.into(), key: key.into(), primary: primary.into(), secondary: None, trailing: None, on_select: None, on_context: None, menu: None }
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

    /// A right-click menu drawn by [`crate::ui::context`]: `target` is what it opens on.
    pub fn menu_on(mut self, target: crate::ui::context::Target) -> Self {
        self.on_context = Some(Rc::new(move |s: &mut State, p: PointerPress| s.menu = Some((target.clone(), p))));
        self
    }

    /// A right-click menu: `open` records where it opened (the screen's menu state), and `wrap`
    /// builds the menu around the row (`rune_kit::context_menu(…, row, point)…build(k, layer)`).
    pub fn context_menu(mut self, open: impl Fn(&mut State, PointerPress) + 'static, wrap: impl FnOnce(El, &mut Vec<El>) -> El + 'a) -> Self {
        self.on_context = Some(Rc::new(open));
        self.menu = Some(Box::new(wrap));
        self
    }

    fn build(self, k: &Kit, layer: &mut Vec<El>, selected: bool) -> El {
        let mut first = row().w_full().gap(6.0).items_center().child(text(self.primary).font(k.ty.ui_medium).color(k.c.text_base).shrink().truncate());
        if let Some(t) = self.trailing {
            first = first.child(rune::row().grow(1.0)).child(t);
        }
        let mut el = col().key(self.key).w_full().px(10.0).py(8.0).gap(3.0).radius(k.radius.md).fill(if selected { k.c.layer_02 } else { k.c.bg_base }).child(first);
        if let Some(second) = self.secondary {
            el = el.child(second);
        }
        if let Some(h) = self.on_select {
            el = el.on_press(h);
        }
        if let Some(open) = self.on_context {
            el = el.on_secondary_press(move |s: &mut State, p: PointerPress, _: &mut Tx| open(s, p));
        }
        match self.menu {
            Some(wrap) => wrap(el, layer),
            None => el,
        }
    }
}

/// The list and the detail, side by side. Every key is the screen's, so tests and the live test
/// keep finding what they did.
pub struct ListDetail<'a> {
    key: String,
    list_key: String,
    title: Option<String>,
    new: Option<(String, TxHandler)>,
    new_label: String,
    notices: Vec<El>,
    empty: Option<String>,
    items: Vec<Item<'a>>,
    selected: Option<String>,
    detail: Option<(String, El, bool)>,
}

impl<'a> ListDetail<'a> {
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

    pub fn item(mut self, item: Item<'a>) -> Self {
        self.items.push(item);
        self
    }

    pub fn items(mut self, items: impl IntoIterator<Item = Item<'a>>) -> Self {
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

    pub fn build(self, k: &Kit, layer: &mut Vec<El>) -> El {
        let mut list = col().key(format!("{}-rows", self.list_key)).w_full().gap(2.0);
        for n in self.notices {
            list = list.child(n);
        }
        if self.items.is_empty()
            && let Some(e) = self.empty
        {
            list = list.child(text(e).font(k.ty.text_small).color(k.c.text_faint).wrap().w_full());
        }
        for item in self.items {
            let selected = self.selected.as_deref() == Some(item.id.as_str());
            list = list.child(item.build(k, layer, selected));
        }
        let mut frame = col().key(self.list_key.clone()).w(LIST_WIDTH).max_w_frac(LIST_MAX_SHARE).h_full().min_h(0.0).fill(k.c.bg_base).border(1.0, k.c.border_weak);
        if self.title.is_some() || self.new.is_some() {
            let mut head = row().key(format!("{}-head", self.list_key)).w_full().px(12.0).pt(10.0).pb(4.0).gap(8.0).items_center();
            if let Some(t) = self.title {
                head = head.child(text(t).font(k.ty.small_medium).color(k.c.text_muted).shrink().truncate());
            }
            head = head.child(row().grow(1.0));
            if let Some((key, h)) = self.new {
                head = head.child(Button::new(self.new_label).variant(ButtonVariant::Neutral).control_size(ControlSize::Small).on_press(h).build(k).key(key));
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
