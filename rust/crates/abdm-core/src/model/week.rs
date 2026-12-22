//! Days of the week, for schedules.

use serde::{Deserialize, Serialize};

/// Minutes in a day; times of day are counted in minutes after midnight.
pub(super) const MINUTES_PER_DAY: u32 = 24 * 60;

/// The day before `weekday` (0 = Monday ... 6 = Sunday).
pub(super) fn day_before(weekday: u8) -> u8 {
    (weekday + 6) % 7
}

/// A set of weekdays, 0 = Monday ... 6 = Sunday. Saved as a list of these numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<u8>", into = "Vec<u8>")]
pub struct Weekdays(u8);

impl Weekdays {
    /// The whole week.
    pub const ALL: Self = Self(0b111_1111);

    /// Whether `weekday` is one of them.
    pub fn contains(self, weekday: u8) -> bool {
        weekday < 7 && self.0 & (1 << weekday) != 0
    }

    /// Whether no day is chosen.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The days, from Monday on.
    pub fn iter(self) -> impl Iterator<Item = u8> {
        (0..7).filter(move |day| self.contains(*day))
    }
}

impl FromIterator<u8> for Weekdays {
    /// Numbers that are not a weekday are left out.
    fn from_iter<I: IntoIterator<Item = u8>>(days: I) -> Self {
        Self(days.into_iter().filter(|day| *day < 7).fold(0, |set, day| set | 1 << day))
    }
}

impl From<Vec<u8>> for Weekdays {
    fn from(days: Vec<u8>) -> Self {
        days.into_iter().collect()
    }
}

impl From<Weekdays> for Vec<u8> {
    fn from(days: Weekdays) -> Self {
        days.iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_as_a_list_of_numbers() {
        let days: Weekdays = serde_json::from_str("[5, 0, 9, 5]").unwrap();
        assert!(days.contains(0) && days.contains(5) && !days.contains(1) && !days.contains(9));
        assert_eq!(serde_json::to_string(&days).unwrap(), "[0,5]");
        assert_eq!(serde_json::to_string(&Weekdays::ALL).unwrap(), "[0,1,2,3,4,5,6]");
        assert!(serde_json::from_str::<Weekdays>("[]").unwrap().is_empty());
        assert_eq!((day_before(0), day_before(6)), (6, 5));
    }
}
