use crate::buffer::BufferEntry;
use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LayoutHop {
    pub from: u8,
    pub target: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LayoutCtx {
    pub current: u8,
    pub count: usize,
}

impl LayoutCtx {
    pub fn hop(&self) -> Result<LayoutHop, ConversionError> {
        if self.count < 2 || usize::from(self.current) >= self.count {
            return Err(ConversionError::Layouts {
                current: self.current,
                count: self.count,
            });
        }
        let target = ((usize::from(self.current) + 1) % self.count) as u8;
        Ok(LayoutHop {
            from: self.current,
            target,
        })
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ConversionPlan {
    pub erase: usize,
    pub hop: LayoutHop,
    pub replay: Vec<BufferEntry>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ConversionError {
    Empty,
    Layouts { current: u8, count: usize },
}

impl fmt::Display for ConversionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "nothing to convert: trailing word is empty"),
            Self::Layouts { count: 0, .. } => {
                write!(
                    f,
                    "no keyboard layouts configured: conversion needs at least two"
                )
            }
            Self::Layouts { count: 1, .. } => {
                write!(f, "only 1 layout configured: conversion needs at least two")
            }
            Self::Layouts { current, count } => write!(
                f,
                "layout {current} is outside the configured layouts ({count} total): refusing"
            ),
        }
    }
}

impl std::error::Error for ConversionError {}

pub fn plan_conversion(
    entries: &[BufferEntry],
    ctx: LayoutCtx,
) -> Result<ConversionPlan, ConversionError> {
    if entries.is_empty() {
        return Err(ConversionError::Empty);
    }
    Ok(ConversionPlan {
        erase: entries.len(),
        hop: ctx.hop()?,
        replay: entries.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(current: u8, count: usize) -> LayoutCtx {
        LayoutCtx { current, count }
    }

    fn entry(scancode: u16) -> BufferEntry {
        BufferEntry {
            scancode,
            shift: false,
        }
    }

    fn word() -> Vec<BufferEntry> {
        [34, 35, 32, 48, 49, 20].map(entry).to_vec()
    }

    #[test]
    fn word_plans_erase_replay_and_next_index() {
        let plan = plan_conversion(&word(), ctx(0, 2)).unwrap();
        assert_eq!(plan.erase, 6);
        assert_eq!((plan.hop.from, plan.hop.target), (0, 1));
        assert_eq!(plan.replay, word());
    }

    #[test]
    fn two_layouts_toggle_back() {
        let plan = plan_conversion(&word(), ctx(1, 2)).unwrap();
        assert_eq!((plan.hop.from, plan.hop.target), (1, 0));
    }

    #[test]
    fn four_layouts_cycle_and_wrap() {
        for (current, target) in [(0, 1), (1, 2), (2, 3), (3, 0)] {
            let plan = plan_conversion(&word(), ctx(current, 4)).unwrap();
            assert_eq!((plan.hop.from, plan.hop.target), (current, target));
        }
    }

    #[test]
    fn phrase_slice_plans_too() {
        let phrase = [30, 31, 57, 32].map(entry).to_vec();
        let plan = plan_conversion(&phrase, ctx(0, 2)).unwrap();
        assert_eq!(plan.erase, 4);
        assert_eq!(plan.replay, phrase);
    }

    #[test]
    fn empty_word_is_refused() {
        assert_eq!(plan_conversion(&[], ctx(0, 2)), Err(ConversionError::Empty));
    }

    #[test]
    fn short_single_entry_word_converts() {
        let one = [30].map(entry).to_vec();
        let plan = plan_conversion(&one, ctx(0, 2)).unwrap();
        assert_eq!(plan.erase, 1);
    }

    #[test]
    fn single_layout_setup_is_refused() {
        let error = plan_conversion(&word(), ctx(0, 1)).unwrap_err();
        assert_eq!(
            error,
            ConversionError::Layouts {
                current: 0,
                count: 1
            }
        );
        assert!(error.to_string().contains("only 1 layout"), "{error}");
    }

    #[test]
    fn no_layouts_setup_is_refused() {
        let error = plan_conversion(&word(), ctx(0, 0)).unwrap_err();
        assert_eq!(
            error,
            ConversionError::Layouts {
                current: 0,
                count: 0
            }
        );
        assert!(error.to_string().contains("no keyboard layouts"), "{error}");
    }

    #[test]
    fn out_of_range_current_index_is_refused() {
        let error = plan_conversion(&word(), ctx(5, 2)).unwrap_err();
        assert_eq!(
            error,
            ConversionError::Layouts {
                current: 5,
                count: 2
            }
        );
        assert!(error.to_string().contains("layout 5"), "{error}");
    }
}
