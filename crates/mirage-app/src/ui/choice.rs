//! Choices a segmented control offers, held as values rather than the index Rune's control
//! reports: a type lists its options once ([`Choice::ALL`], in the order the control shows them)
//! and labels each, and [`segmented`] and [`Choice::at`] translate to and from the index.

use mirage_core::{VARIANTS, Variant};
use rune_kit::SegmentedControl;

pub trait Choice: Copy + PartialEq + 'static {
    const ALL: &'static [Self];

    fn label(self) -> &'static str;

    fn index(self) -> usize {
        Self::ALL.iter().position(|c| *c == self).expect("every choice is in ALL")
    }

    /// The control only reports indices it was given.
    fn at(index: usize) -> Self {
        Self::ALL[index.min(Self::ALL.len() - 1)]
    }
}

pub fn segmented<C: Choice>(selected: C) -> SegmentedControl {
    let labels: Vec<&str> = C::ALL.iter().map(|c| c.label()).collect();
    SegmentedControl::new(&labels, Some(selected.index()))
}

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
