//! Deterministic checks. The caller chooses the rules, curve and random roll.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Outcome {
    pub chance: u8,
    /// Signed percentage points before clipping the final chance.
    pub modifier: i16,
    pub success: bool,
}

/// A grade of zero is neutral. Higher absolute grades must never have
/// smaller effects. The supplied roll is a percentile in 1..=100.
pub fn resolve(base: i16, grade: i16, curve: &[i16; 6], roll: u8) -> Option<Outcome> {
    if !(-5..=5).contains(&grade)
        || !(1..=100).contains(&roll)
        || curve[0] != 0
        || !curve.is_sorted()
    {
        return None;
    }
    let modifier = grade.signum() * curve[usize::from(grade.unsigned_abs())];
    let chance = (i32::from(base) + i32::from(modifier)).clamp(0, 100) as u8;
    Some(Outcome {
        chance,
        modifier,
        success: roll <= chance,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_curve_and_inclusive_threshold() {
        let curve = [0, 2, 2, 6, 12, 25];
        for grade in -5i16..=5 {
            let change = grade.signum() * curve[grade.unsigned_abs() as usize];
            let threshold = (50 + change) as u8;
            let outcome = resolve(50, grade, &curve, threshold).unwrap();
            assert_eq!(outcome.modifier, change);
            assert_eq!(outcome.chance, threshold);
            assert!(outcome.success);
            assert!(!resolve(50, grade, &curve, threshold + 1).unwrap().success);
        }
    }

    #[test]
    fn clamp_after_adding_without_overflow() {
        let curve = [0, 5, 10, 15, 20, i16::MAX];
        for roll in 1..=100 {
            let low = resolve(i16::MIN, -5, &curve, roll).unwrap();
            assert_eq!((low.chance, low.success), (0, false));
            let high = resolve(i16::MAX, 5, &curve, roll).unwrap();
            assert_eq!((high.chance, high.success), (100, true));
        }
        assert_eq!(resolve(105, -2, &curve, 95).unwrap().chance, 95);
        assert_eq!(resolve(-5, 2, &curve, 5).unwrap().chance, 5);
    }

    #[test]
    fn bad_parameters_are_not_failed_rolls() {
        for grade in [i16::MIN, -6, 6, i16::MAX] {
            assert!(resolve(50, grade, &[0; 6], 1).is_none());
        }
        for roll in [0, 101, 255] {
            assert!(resolve(50, 0, &[0; 6], roll).is_none());
        }
        for curve in [[1; 6], [0, -1, 0, 1, 2, 3], [0, 1, 2, 3, 4, 3]] {
            assert!(resolve(50, 0, &curve, 1).is_none());
        }
    }
}
