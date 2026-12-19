#[derive(Default)]
pub(super) struct State {
    pub days: i16,
    pub step: i16,
    pub materials: usize,
}
impl State {
    pub fn advance(&mut self, correct: bool, early: bool, choice: bool, independent: bool) {
        if !correct {
            *self = Self::default();
            return;
        }
        if early || !independent {
            return;
        }
        self.days = (self.days + 1).min(2);
        if choice && self.materials < 3 {
            self.days = 1;
        }
        if self.days == 2 {
            self.step = (self.step + 1).min(4);
        }
    }
    pub fn next(&self) -> i64 {
        [1, 3, 7, 14, 30][self.step as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn skill_interval_evidence_is_independent() {
        let mut s = State::default();
        s.advance(true, false, false, true);
        assert_eq!((s.days, s.next()), (1, 1));
        s.advance(true, true, false, true);
        assert_eq!((s.days, s.next()), (1, 1));
        for expected in [3, 7, 14, 30, 30] {
            s.advance(true, false, false, true);
            assert_eq!(s.next(), expected);
        }
        s.advance(false, false, false, false);
        assert_eq!((s.days, s.next()), (0, 1));
    }
    #[test]
    fn recognition_needs_three_distinct_materials() {
        let mut s = State::default();
        for (unique, days) in [(1, 1), (2, 1), (3, 2)] {
            s.materials = unique;
            s.advance(true, false, true, true);
            assert_eq!(s.days, days);
        }
    }
}
#[test]
fn multiselect_tracks_missing_sense_only() {
    use Delta::*;
    assert_eq!((delta(false, true), delta(false, false)), (Keep, Reset));
    assert_eq!(delta(true, true), Advance);
}

#[derive(PartialEq, Debug)]
pub(super) enum Delta {
    Advance,
    Keep,
    Reset,
}
pub(super) fn delta(all_correct: bool, selected: bool) -> Delta {
    if !selected {
        Delta::Reset
    } else if all_correct {
        Delta::Advance
    } else {
        Delta::Keep
    }
}
