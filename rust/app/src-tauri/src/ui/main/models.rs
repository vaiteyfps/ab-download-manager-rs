//! Keeping the lists that the window shows up to date.

use slint::{Model, VecModel};
use std::collections::HashSet;
use std::hash::Hash;

/// More rows than this are not moved one by one.
const MAX_MOVES: usize = 24;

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
    let moves = new_keys.iter().zip(keys.iter()).filter(|(new, old)| new != old).count();
    if keys.is_empty() || new_keys.is_empty() || moves > MAX_MOVES + new_keys.len().abs_diff(keys.len()) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
