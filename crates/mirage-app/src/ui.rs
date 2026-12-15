//! Small view helpers every screen uses.

use rune::{El, col, el, row, text};
use rune_kit::{Badge, BadgeVariant, Callout, Kit};

pub fn title(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.body_medium).color(k.c.text_base)
}

pub fn label(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.small_medium).color(k.c.text_muted)
}

pub fn muted(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui).color(k.c.text_muted)
}

pub fn faint(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.text_small).color(k.c.text_faint)
}

pub fn body(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.ui).color(k.c.text_base).wrap()
}

pub fn mono(k: &Kit, s: impl Into<String>) -> El {
    text(s.into()).font(k.ty.mono).color(k.c.text_base)
}

/// A bordered panel.
pub fn panel(k: &Kit) -> El {
    col().w_full().padding(12.0).gap(8.0).radius(k.radius.md).fill(k.c.bg_base).border(1.0, k.c.border_weak)
}

/// A failed action's message.
pub fn error(k: &Kit, msg: &str) -> El {
    Callout::danger().description(sentence(msg)).build(k)
}

/// `s` cut to `n` characters, marked with an ellipsis when cut.
pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(n).collect();
    out.push('…');
    out
}

/// `msg` with its first letter capitalised: messages are often built as "rename failed: …".
pub fn sentence(msg: &str) -> String {
    let mut chars = msg.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

pub fn warning(k: &Kit, msg: &str) -> El {
    Callout::warning().description(msg.to_owned()).build(k)
}

pub fn ok(k: &Kit, msg: &str) -> El {
    Callout::success().description(msg.to_owned()).build(k)
}

pub fn web_badge(k: &Kit, web: &str) -> El {
    let variant = match web {
        "tampered" => BadgeVariant::Warning,
        "control" => BadgeVariant::Success,
        _ => BadgeVariant::Neutral,
    };
    Badge::new(web.to_owned()).variant(variant).build(k)
}

pub fn badge(k: &Kit, s: impl Into<String>, variant: BadgeVariant) -> El {
    Badge::new(s.into()).variant(variant).build(k)
}

pub fn dot(color: rune::Color) -> El {
    el().size(8.0, 8.0).radius(4.0).fill(color)
}

/// `label: value` on one line.
pub fn pair(k: &Kit, label: &str, value: impl Into<String>) -> El {
    row()
        .gap(8.0)
        .items_center()
        .child(text(label.to_owned()).font(k.ty.ui).color(k.c.text_muted).w(96.0))
        .child(text(value.into()).font(k.ty.ui).color(k.c.text_base).selectable(true).shrink().truncate())
}

pub fn spacer() -> El {
    row().grow(1.0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn clip_marks_cut_text() {
        assert_eq!(super::clip("abcdef", 3), "abc…");
        assert_eq!(super::clip("abc", 3), "abc");
    }
}
