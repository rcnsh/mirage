//! Choices a segmented control offers, held as values rather than the index Rune's control
//! reports: a type lists its options once ([`Choice::ALL`], in the order the control shows them)
//! and labels each, and [`segmented`] and [`Choice::at`] translate to and from the index.

use mirage_core::{VARIANTS, Variant};
use mirage_model::Profile;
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

/// A run's or chat's web tools: Automatic settles each model's ([`mirage_eval::Routed::settle`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProfilePick {
    #[default]
    Automatic,
    Native,
    Neutral,
}

impl ProfilePick {
    pub fn profile(self) -> Option<Profile> {
        match self {
            ProfilePick::Automatic => None,
            ProfilePick::Native => Some(Profile::Native),
            ProfilePick::Neutral => Some(Profile::Neutral),
        }
    }

    pub fn of(profile: Option<Profile>) -> ProfilePick {
        match profile {
            None => ProfilePick::Automatic,
            Some(Profile::Native) => ProfilePick::Native,
            Some(Profile::Neutral) => ProfilePick::Neutral,
        }
    }
}

impl Choice for ProfilePick {
    const ALL: &'static [ProfilePick] = &[ProfilePick::Automatic, ProfilePick::Native, ProfilePick::Neutral];

    fn label(self) -> &'static str {
        match self {
            ProfilePick::Automatic => "Automatic",
            ProfilePick::Native => "Native",
            ProfilePick::Neutral => "Neutral",
        }
    }
}

impl Choice for Variant {
    const ALL: &'static [Variant] = &VARIANTS;

    fn label(self) -> &'static str {
        match self {
            Variant::Tampered => "Tampered",
            Variant::Control => "Control",
            Variant::Twin => "Twin",
        }
    }
}
