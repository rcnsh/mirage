//! Choices a segmented control offers, held as values rather than the index Rune's control
//! reports: a type lists its options once ([`Choice::ALL`], in the order the control shows them)
//! and labels each, and [`segmented`] and [`Choice::at`] translate to and from the index.

use mirage_core::{VARIANTS, Variant};
use rune_kit::SegmentedControl;

pub trait Choice: Copy + PartialEq + 'static {
    /// Every option, in the order the control shows them.
    const ALL: &'static [Self];

    /// What the control shows for it.
    fn label(self) -> &'static str;

    /// Its place in [`ALL`](Choice::ALL).
    fn index(self) -> usize {
        Self::ALL.iter().position(|c| *c == self).expect("every choice is in ALL")
    }

    /// The option at `index` (the control only reports indices it was given).
    fn at(index: usize) -> Self {
        Self::ALL[index.min(Self::ALL.len() - 1)]
    }
}

/// A segmented control over every option of `C`, with `selected` picked.
pub fn segmented<C: Choice>(selected: C) -> SegmentedControl {
    let labels: Vec<&str> = C::ALL.iter().map(|c| c.label()).collect();
    SegmentedControl::new(&labels, Some(selected.index()))
}

/// The two webs, as `tampered` and `control`.
impl Choice for Variant {
    const ALL: &'static [Variant] = &VARIANTS;

    fn label(self) -> &'static str {
        self.as_str()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_and_its_index_round_trip() {
        for (i, v) in Variant::ALL.iter().enumerate() {
            assert_eq!((v.index(), Variant::at(i)), (i, *v));
        }
        assert_eq!(Variant::ALL.iter().map(|v| v.label()).collect::<Vec<_>>(), ["tampered", "control"]);
    }
}
