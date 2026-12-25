//! Pure helpers shared by the TUI state machine.

use ratatui::layout::Rect;

pub(super) fn clamp_index(current: usize, delta: isize, max: usize) -> usize {
    if delta.is_negative() {
        current.saturating_sub(delta.unsigned_abs())
    } else {
        (current + delta as usize).min(max)
    }
}

pub(super) fn rect_contains(rect: Rect, pos: (u16, u16)) -> bool {
    pos.0 >= rect.x
        && pos.0 < rect.x.saturating_add(rect.width)
        && pos.1 >= rect.y
        && pos.1 < rect.y.saturating_add(rect.height)
}

pub(super) use hegn_shared::math::cycle_value;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::*;

    #[test]
    fn cycle_value_wraps_and_falls_back_to_the_first_entry() {
        let values = [None, Some(Integration::Tmux)];
        assert_eq!(
            cycle_value(&values, &Some(Integration::Tmux), 1),
            None,
            "last value wraps to the first"
        );
        assert_eq!(cycle_value(&values, &None, -1), Some(Integration::Tmux));
        assert_eq!(
            cycle_value(&values, &Some(Integration::External), 1),
            Some(Integration::Tmux),
            "unknown values restart from the first entry"
        );
    }

    #[test]
    fn clamp_index_saturates_on_both_ends() {
        assert_eq!(clamp_index(0, -5, 10), 0);
        assert_eq!(clamp_index(3, -2, 10), 1);
        assert_eq!(clamp_index(9, 4, 10), 10);
        assert_eq!(clamp_index(10, 1, 10), 10);
        assert_eq!(clamp_index(5, 0, 10), 5);
    }

    #[test]
    fn rect_contains_excludes_the_far_edges() {
        let rect = Rect::new(2, 3, 4, 2);
        assert!(rect_contains(rect, (2, 3)));
        assert!(rect_contains(rect, (5, 4)));
        assert!(!rect_contains(rect, (1, 3)));
        assert!(!rect_contains(rect, (6, 3)));
        assert!(!rect_contains(rect, (2, 5)), "height is exclusive");
    }
}
