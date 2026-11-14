//! Joining any number of sorted inputs on one key: all at once, or two at a
//! time.

use super::merge::merge_join;

/// Joins any number of inputs sorted by key: for each key every input holds,
/// in key order, calls `emit` with a slice whose `i`-th row is input `i`'s row
/// with that key. With two inputs it emits what [`merge_join`] emits; with
/// none it emits nothing.
///
/// It is a carousel. It goes round the inputs holding the largest next key it
/// has seen, and moves each input up to that key: no smaller key can be in
/// every input. An input that lands on the largest is counted; one that lands
/// past it holds the largest now, and the count starts again. When the count
/// reaches every input, the key joins and they all move on a row.
///
/// Every visit moves an input at least a row or adds to the count, and a
/// count runs to `k` once for each key joined, so it compares O(n) keys for
/// `n` rows, with no factor of `k`. Its working memory is O(k).
///
/// Unsorted inputs lose matches, and so does an input that repeats a key.
/// Debug builds panic on either, in the rows it moves over.
pub fn multiway_merge_join<K: Ord, V>(inputs: &[&[(K, V)]], mut emit: impl FnMut(&[&(K, V)])) {
    let k = inputs.len();
    let mut rest = inputs.to_vec();
    if k == 0 || rest.iter().any(|rows| rows.is_empty()) {
        return;
    }
    let mut picked = Vec::with_capacity(k);
    // The largest next key seen, and how many inputs in a row are at it.
    let mut largest = &rest[0][0].0;
    let mut at_it = 0;
    for i in (0..k).cycle() {
        // Move input `i` up to the largest: no smaller key is in every input.
        let at = rest[i].iter().position(|row| row.0 >= *largest);
        debug_assert!(
            in_order(&rest[i][..at.map_or(rest[i].len(), |at| at + 1)]),
            "input {i}'s keys don't strictly increase"
        );
        // Once any input runs out, no later key is in all of them.
        let Some(at) = at else {
            return;
        };
        rest[i] = &rest[i][at..];
        // It lands on the largest, or past it, which makes its key the largest.
        let key = &rest[i][0].0;
        if key == largest {
            at_it += 1;
        } else {
            largest = key;
            at_it = 1;
        }
        if at_it == k {
            // Every input is at the largest: it joins, and they all move on.
            picked.clear();
            picked.extend(rest.iter().map(|rows| &rows[0]));
            emit(&picked);
            for (i, rows) in rest.iter_mut().enumerate() {
                debug_assert!(
                    in_order(&rows[..rows.len().min(2)]),
                    "input {i}'s keys don't strictly increase"
                );
                *rows = &rows[1..];
            }
            if rest.iter().any(|rows| rows.is_empty()) {
                return;
            }
            at_it = 0;
        }
    }
}

/// Whether `rows`' keys strictly increase, as a join's inputs have to.
fn in_order<K: Ord, V>(rows: &[(K, V)]) -> bool {
    rows.is_sorted_by(|a, b| a.0 < b.0)
}

/// Joins the inputs the way a left-deep plan of binary merge joins does when
/// it materializes each result, the last one too: the first two, then that
/// result with the third, and so on, copying every row of every tuple it
/// makes and emitting only once every join is done. It emits what
/// [`multiway_merge_join`] emits, in the same order, but how big the
/// intermediate results get depends on the order of `inputs`.
///
/// # Panics
///
/// If rows are zero-sized: it finds a tuple by where its first row is.
pub fn cascade_merge_join<K: Ord + Clone, V: Clone>(
    inputs: &[&[(K, V)]],
    mut emit: impl FnMut(&[&(K, V)]),
) {
    let Some((first, others)) = inputs.split_first() else {
        return;
    };
    // The result so far, a column per input joined: tuple `t` is row `t` of
    // every column. Each column is in key order, so the first is the result's
    // keys for the next merge.
    let mut columns = vec![first.to_vec()];
    for input in others {
        let mut next = vec![Vec::new(); columns.len() + 1];
        merge_join(&columns[0], input, |l, r| {
            // `l` is a row of the first column, so where it sits is its tuple.
            let t = columns[0].element_offset(l).unwrap();
            for (column, next) in columns.iter().zip(&mut next) {
                next.push(column[t].clone());
            }
            next[columns.len()].push(r.clone());
        });
        columns = next;
    }
    let mut picked = Vec::with_capacity(columns.len());
    for t in 0..columns[0].len() {
        picked.clear();
        picked.extend(columns.iter().map(|column| &column[t]));
        emit(&picked);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::join::testing::{Row, every_matching_tuple, many, sorted, tuples, two};
    use crate::test_util::{Counted, comparisons};
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(crate::test_util::config())]

        #[test]
        fn agrees_with_every_matching_tuple(inputs in many()) {
            let inputs: Vec<&[Row]> = inputs.iter().map(Vec::as_slice).collect();
            let joined = tuples(|emit| multiway_merge_join(&inputs, emit));
            prop_assert_eq!(joined, every_matching_tuple(&inputs));
        }

        #[test]
        fn with_two_inputs_it_is_a_merge_join((left, right) in two()) {
            let left = sorted(left);
            let right = sorted(right);
            let joined = tuples(|emit| multiway_merge_join(&[&left, &right], emit));
            let merged = tuples(|emit| merge_join(&left, &right, |l, r| emit(&[l, r])));
            prop_assert_eq!(joined, merged);
        }

        /// Row `i` of every tuple comes from input `i`, whatever order the
        /// inputs' keys run out in.
        #[test]
        fn each_slot_holds_a_row_of_its_own_input(inputs in many()) {
            let labelled: Vec<Vec<Row>> = inputs
                .iter()
                .enumerate()
                .map(|(i, rows)| rows.iter().map(|&(key, _)| (key, i as u8)).collect())
                .collect();
            let labelled: Vec<&[Row]> = labelled.iter().map(Vec::as_slice).collect();
            for tuple in tuples(|emit| multiway_merge_join(&labelled, emit)) {
                for (i, row) in tuple.iter().enumerate() {
                    prop_assert_eq!(usize::from(row.1), i);
                }
            }
        }

        #[test]
        fn the_cascade_agrees_with_every_matching_tuple(inputs in many()) {
            let inputs: Vec<&[Row]> = inputs.iter().map(Vec::as_slice).collect();
            let joined = tuples(|emit| cascade_merge_join(&inputs, emit));
            prop_assert_eq!(joined, every_matching_tuple(&inputs));
        }
    }

    #[test]
    fn with_one_input_it_emits_every_row() {
        let rows = [(1, 'a'), (2, 'b'), (4, 'c')];
        let mut merged = Vec::new();
        let mut cascaded = Vec::new();
        multiway_merge_join(&[&rows], |tuple| merged.push(*tuple[0]));
        cascade_merge_join(&[&rows], |tuple| cascaded.push(*tuple[0]));
        assert_eq!(merged, rows);
        assert_eq!(cascaded, rows);
    }

    #[test]
    fn with_no_inputs_it_emits_nothing() {
        let none: [&[Row]; 0] = [];
        multiway_merge_join(&none, |_| panic!("emitted a tuple of no rows"));
        cascade_merge_join(&none, |_| panic!("emitted a tuple of no rows"));
    }

    #[test]
    fn an_empty_input_joins_to_nothing() {
        let rows: [Row; 3] = [(1, 0), (2, 1), (3, 2)];
        let inputs: [&[Row]; 3] = [&rows, &[], &rows];
        multiway_merge_join(&inputs, |_| panic!("an input had no rows"));
        cascade_merge_join(&inputs, |_| panic!("an input had no rows"));
    }

    /// It stops as soon as one input runs out: the short input's ten keys,
    /// not the long inputs' 65,536, bound the work.
    #[test]
    fn stops_once_any_input_runs_out() {
        let short: Vec<(Counted, ())> = (0..10).map(|i| (Counted(i), ())).collect();
        let long: Vec<(Counted, ())> = (0..65_536).map(|i| (Counted(i), ())).collect();
        let (made, emitted) = comparisons(|| {
            let mut emitted = 0;
            multiway_merge_join(&[&short, &long, &long], |_| emitted += 1);
            emitted
        });
        assert_eq!(emitted, 10);
        assert!(made < 200, "{made} comparisons");
    }

    /// Ten keys spread through the middle input: the other two are read up
    /// to the last of them, each row once, and no further. A debug build
    /// compares each row once more, to check the input's order.
    #[test]
    fn reads_each_row_it_passes_once() {
        let all: Vec<(Counted, ())> = (0..65_536).map(|i| (Counted(i), ())).collect();
        let ten: Vec<(Counted, ())> = (0..10).map(|i| (Counted(i * 6_553 + 17), ())).collect();
        let inputs: [&[(Counted, ())]; 3] = [&all, &ten, &all];
        let (made, emitted) = comparisons(|| {
            let mut emitted = 0;
            multiway_merge_join(&inputs, |_| emitted += 1);
            emitted
        });
        assert_eq!(emitted, 10);
        // Both long inputs up to the tenth key, 58,994, and little else.
        let passed = 2 * 58_995;
        let checked = if cfg!(debug_assertions) { passed } else { 0 };
        assert!(
            (passed..passed + checked + 100).contains(&made),
            "{made} comparisons"
        );
    }

    /// When every input has every key, each row costs two comparisons: one
    /// to find it isn't below the largest, and one to find it is the largest.
    /// A debug build makes a third, to check the input's order.
    #[test]
    fn a_row_every_input_has_costs_two_comparisons() {
        let rows: Vec<(Counted, ())> = (0..1_024).map(|i| (Counted(i), ())).collect();
        let inputs = vec![rows.as_slice(); 64];
        let (made, emitted) = comparisons(|| {
            let mut emitted = 0;
            multiway_merge_join(&inputs, |_| emitted += 1);
            emitted
        });
        assert_eq!(emitted, 1_024);
        let a_row = if cfg!(debug_assertions) { 3 } else { 2 };
        assert!(made <= a_row * 64 * 1_024, "{made} comparisons");
        assert!(made > (a_row - 1) * 64 * 1_024, "{made} comparisons");
    }

    /// Unchecked, the join would step past input 0's second row at key 1 as
    /// if it were a key that can't match.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "input 0's keys don't strictly increase")]
    fn refuses_a_repeated_key_in_debug_builds() {
        let inputs: [&[Row]; 2] = [&[(1, 0), (1, 1)], &[(2, 16)]];
        multiway_merge_join(&inputs, |_| {});
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "input 1's keys don't strictly increase")]
    fn refuses_an_unsorted_input_in_debug_builds() {
        let inputs: [&[Row]; 2] = [&[(1, 0), (2, 1)], &[(1, 2), (0, 3)]];
        multiway_merge_join(&inputs, |_| {});
    }
}
