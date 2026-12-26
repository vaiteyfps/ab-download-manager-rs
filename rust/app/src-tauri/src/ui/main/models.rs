//! Keeping the lists that the window shows up to date.

use slint::{Model, VecModel};
use std::collections::HashSet;
use std::hash::Hash;

/// If more rows than this have come, gone or moved, the list is made anew. Otherwise they are changed one
/// by one, and the view stays where it is: a click hits what is under the mouse.
const MAX_STEPS: usize = 24;

/// Bring a list that a window shows up to date. Only what changed is drawn again.
pub(super) fn update<T: Clone + PartialEq + 'static>(shown: &VecModel<T>, items: Vec<T>) {
    while shown.row_count() > items.len() {
        shown.remove(shown.row_count() - 1);
    }
    for (index, item) in items.into_iter().enumerate() {
        match shown.row_data(index) {
            None => shown.push(item),
            Some(old) if old != item => shown.set_row_data(index, item),
            Some(_) => {}
        }
    }
}

/// The same for rows that belong to something: they move with it, so that a row never seems to
/// change when only another one came in above it.
pub(super) fn update_rows<K: Copy + Eq + Hash, T: Clone + PartialEq + 'static>(
    shown: &VecModel<T>,
    keys: &mut Vec<K>,
    new_keys: Vec<K>,
    items: Vec<T>,
) {
    if keys.is_empty() || new_keys.is_empty() || steps(keys, &new_keys) > MAX_STEPS {
        shown.set_vec(items);
        *keys = new_keys;
        return;
    }
    let wanted: HashSet<K> = new_keys.iter().copied().collect();
    for index in (0..keys.len()).rev() {
        if keys.get(index).is_some_and(|key| !wanted.contains(key)) {
            keys.remove(index);
            shown.remove(index);
        }
    }
    for (index, (key, item)) in new_keys.into_iter().zip(items).enumerate() {
        if keys.get(index) != Some(&key) {
            // The row that is here goes further down. That is one step, and not one for each row above
            // its new place.
            if keys.get(index + 1) == Some(&key) {
                keys.remove(index);
                shown.remove(index);
                if shown.row_data(index).as_ref() != Some(&item) {
                    shown.set_row_data(index, item);
                }
                continue;
            }
            if let Some(from) = keys.iter().position(|old| *old == key) {
                keys.remove(from);
                shown.remove(from);
            }
            keys.insert(index, key);
            shown.insert(index, item);
        } else if shown.row_data(index).as_ref() != Some(&item) {
            shown.set_row_data(index, item);
        }
    }
}

/// How many rows have come, gone or moved between the old order and the new one.
fn steps<K: Copy + Eq + Hash>(old: &[K], new: &[K]) -> usize {
    if old == new {
        return 0;
    }
    let (before, after): (HashSet<K>, HashSet<K>) = (old.iter().copied().collect(), new.iter().copied().collect());
    let gone = old.iter().filter(|key| !after.contains(key)).count();
    // The rows that are still there, without those that were found further up already.
    let rest: Vec<&K> = old.iter().filter(|key| after.contains(key)).collect();
    let mut rest = rest.as_slice();
    let mut moved: HashSet<K> = HashSet::new();
    let mut come = 0;
    for key in new {
        while let [first, others @ ..] = rest
            && moved.contains(first)
        {
            rest = others;
        }
        match rest {
            [first, others @ ..] if *first == key => {
                rest = others;
                continue;
            }
            // Only the row above it has gone further down.
            [first, second, others @ ..] if *second == key => {
                moved.insert(**first);
                rest = others;
                continue;
            }
            _ => {}
        }
        if before.contains(key) {
            moved.insert(*key);
        } else {
            come += 1;
        }
    }
    gone + come + moved.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_has_changed_counts() {
        let long: Vec<u64> = (0..5000).collect();
        let with = |change: fn(&mut Vec<u64>)| {
            let mut new = long.clone();
            change(&mut new);
            steps(&long, &new)
        };
        assert_eq!(steps(&long, &long), 0);
        assert_eq!(with(|new| new.insert(0, 9999)), 1, "a new download at the top does not change the others");
        assert_eq!(with(|new| new.retain(|key| *key != 7)), 1);
        assert_eq!(with(|new| new.rotate_right(1)), 1, "the last one has moved to the top");
        assert_eq!(with(|new| new.rotate_left(1)), 1, "the first one has moved to the end");
        assert_eq!(with(|new| new.swap(3, 4)), 1);
        assert!(with(|new| new.reverse()) > 24);
    }

    #[test]
    fn rows_move_with_what_they_belong_to() {
        let shown = VecModel::<String>::default();
        let mut keys: Vec<u64> = Vec::new();
        let mut show = |new: &[u64], suffix: &str| {
            update_rows(&shown, &mut keys, new.to_vec(), new.iter().map(|key| format!("{key}{suffix}")).collect());
            assert_eq!(keys, new);
            shown.iter().collect::<Vec<_>>().join(" ")
        };
        assert_eq!(show(&[1, 2, 3], ""), "1 2 3");
        assert_eq!(show(&[4, 1, 2, 3], ""), "4 1 2 3");
        assert_eq!(show(&[4, 3, 2], "x"), "4x 3x 2x");
        assert_eq!(show(&[5, 2, 4, 3, 6], "x"), "5x 2x 4x 3x 6x");
        assert_eq!(show(&[2, 4, 3, 6, 5], "y"), "2y 4y 3y 6y 5y", "the first one has moved to the end");
        let many: Vec<u64> = (0..100).rev().collect();
        assert!(show(&many, "").starts_with("99 98 "));
        assert_eq!(show(&[], ""), "");
    }

    #[test]
    fn lists_are_updated_in_place() {
        let shown = VecModel::from(vec![1, 2, 3]);
        for items in [vec![1, 5, 3], vec![1], vec![7, 8, 9, 10], vec![]] {
            update(&shown, items.clone());
            assert_eq!(shown.iter().collect::<Vec<_>>(), items);
        }
    }
}
