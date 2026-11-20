//! Joining any number of sorted inputs on one key: all at once, or two at a
//! time.

use std::slice;

use super::merge::merge_join;

/// Joins any number of inputs sorted by key: for each key every input holds,
/// in key order, calls `emit` with a slice whose `i`-th row is input `i`'s row
/// with that key. With two inputs it emits what [`merge_join`] emits; with
/// none it emits nothing.
///
/// Each input is an iterator over its rows. It takes them by value and walks
/// them where they are.
///
/// It turns like a barber pole: round the inputs, and only ever upward. It
/// holds the largest next key it has seen and moves each input up to it: no
/// smaller key can be in every input. An input that lands on the largest is
/// counted; one past it holds the largest now, and the count starts again.
/// When the count reaches every input, the key joins and all move on a row.
///
/// Every visit moves an input, counts it, or makes its row the largest. A
/// counted input moves by its next visit, and a row is made the largest
/// once, so it compares O(n) keys for `n` rows, with no factor of `k`. Its
/// working memory is O(k).
///
/// Unsorted inputs lose matches, and so does an input that repeats a key;
/// debug builds panic on either.
pub fn multiway_merge_join<K: Ord, V>(
    mut inputs: Vec<slice::Iter<'_, (K, V)>>,
    mut emit: impl FnMut(&[&(K, V)]),
) {
    debug_assert!(
        inputs
            .iter()
            .all(|rows| rows.as_slice().is_sorted_by(|a, b| a.0 < b.0)),
        "an input's keys don't strictly increase"
    );
    let k = inputs.len();
    // Each input is the row it's at and its iterator, over the rows after it.
    // An input with no rows joins to nothing.
    let mut heads = Vec::with_capacity(k);
    for rows in &mut inputs {
        let Some(head) = rows.next() else {
            return;
        };
        heads.push(head);
    }
    // The largest key seen at an input's head, and how many inputs in a row
    // are at it. Any head will do to start: the first input's.
    let Some(&first) = heads.first() else {
        return;
    };
    let mut largest = &first.0;
    let mut at_it = 0;
    for i in (0..k).cycle() {
        // Move input `i` up to the largest: no smaller key is in every input.
        if heads[i].0 < *largest {
            // Once any input runs out, no later key is in all of them.
            let Some(row) = inputs[i].find(|row| row.0 >= *largest) else {
                return;
            };
            heads[i] = row;
        }
        // It lands on the largest, or past it, which makes its key the largest.
        if heads[i].0 == *largest {
            at_it += 1;
        } else {
            largest = &heads[i].0;
            at_it = 1;
        }
        if at_it == k {
            // Every input is at the largest: it joins, and they all move on.
            emit(&heads);
            for (head, rows) in heads.iter_mut().zip(&mut inputs) {
                let Some(next) = rows.next() else {
                    return;
                };
                *head = next;
            }
            at_it = 0;
        }
    }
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
/// If rows are zero-sized and there are more than two inputs: it finds a
/// tuple by where its first row is.
pub fn cascade_merge_join<K: Ord + Clone, V: Clone>(
    inputs: &[&[(K, V)]],
    mut emit: impl FnMut(&[&(K, V)]),
) {
    let (first, second, others) = match inputs {
        [] => return,
        // Nothing to join: every row is a tuple.
        [only] => return only.iter().for_each(|row| emit(&[row])),
        [first, second, others @ ..] => (first, second, others),
    };
    // The result so far, a column per input joined: tuple `t` is row `t` of
    // every column. Each column is in key order, so the first is the result's
    // keys for the next merge. The first join reads its inputs where they are.
    let mut columns = vec![Vec::new(), Vec::new()];
    merge_join(first, second, |l, r| {
        columns[0].push(l.clone());
        columns[1].push(r.clone());
    });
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
    use crate::join::testing::{
        Row, every_matching_tuple, iters, many, order_checks, sorted, tuples, two,
    };
    use crate::test_util::{Counted, comparisons};
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(crate::test_util::config())]

        #[test]
        fn agrees_with_every_matching_tuple(inputs in many()) {
            let inputs: Vec<&[Row]> = inputs.iter().map(Vec::as_slice).collect();
            let joined = tuples(|emit| multiway_merge_join(iters(&inputs), emit));
            prop_assert_eq!(joined, every_matching_tuple(&inputs));
        }

        #[test]
        fn with_two_inputs_it_is_a_merge_join((left, right) in two()) {
            let left = sorted(left);
            let right = sorted(right);
            let joined = tuples(|emit| multiway_merge_join(iters(&[&left, &right]), emit));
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
            for tuple in tuples(|emit| multiway_merge_join(iters(&labelled), emit)) {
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
        multiway_merge_join(iters(&[&rows]), |tuple| merged.push(*tuple[0]));
        cascade_merge_join(&[&rows], |tuple| cascaded.push(*tuple[0]));
        assert_eq!(merged, rows);
        assert_eq!(cascaded, rows);
    }

    #[test]
    fn with_no_inputs_it_emits_nothing() {
        let none: [&[Row]; 0] = [];
        multiway_merge_join(iters(&none), |_| panic!("emitted a tuple of no rows"));
        cascade_merge_join(&none, |_| panic!("emitted a tuple of no rows"));
    }

    #[test]
    fn an_empty_input_joins_to_nothing() {
        let rows: [Row; 3] = [(1, 0), (2, 1), (3, 2)];
        let inputs: [&[Row]; 3] = [&rows, &[], &rows];
        multiway_merge_join(iters(&inputs), |_| panic!("an input had no rows"));
        cascade_merge_join(&inputs, |_| panic!("an input had no rows"));
    }

    /// It stops as soon as one input runs out: the short input's ten keys,
    /// not the long inputs' 65,536, bound the work.
    #[test]
    fn stops_once_any_input_runs_out() {
        let short: Vec<(Counted, ())> = (0..10).map(|i| (Counted(i), ())).collect();
        let long: Vec<(Counted, ())> = (0..65_536).map(|i| (Counted(i), ())).collect();
        let inputs: [&[(Counted, ())]; 3] = [&short, &long, &long];
        let (made, emitted) = comparisons(|| {
            let mut emitted = 0;
            multiway_merge_join(iters(&inputs), |_| emitted += 1);
            emitted
        });
        assert_eq!(emitted, 10);
        let made = made - order_checks(&inputs);
        assert!(made < 200, "{made} comparisons");
    }

    /// Ten keys spread through the middle input: the other two are read up
    /// to the last of them, each row once, and no further.
    #[test]
    fn reads_each_row_it_passes_once() {
        let all: Vec<(Counted, ())> = (0..65_536).map(|i| (Counted(i), ())).collect();
        let ten: Vec<(Counted, ())> = (0..10).map(|i| (Counted(i * 6_553 + 17), ())).collect();
        let inputs: [&[(Counted, ())]; 3] = [&all, &ten, &all];
        let (made, emitted) = comparisons(|| {
            let mut emitted = 0;
            multiway_merge_join(iters(&inputs), |_| emitted += 1);
            emitted
        });
        assert_eq!(emitted, 10);
        // Both long inputs up to the tenth key, 58,994, and little else.
        let made = made - order_checks(&inputs);
        let passed = 2 * 58_995;
        assert!((passed..passed + 100).contains(&made), "{made} comparisons");
    }

    /// When every input has every key, each row costs two comparisons: one
    /// to find it isn't below the largest, and one to find it is the largest.
    #[test]
    fn a_row_every_input_has_costs_two_comparisons() {
        let rows: Vec<(Counted, ())> = (0..1_024).map(|i| (Counted(i), ())).collect();
        let inputs = vec![rows.as_slice(); 64];
        let (made, emitted) = comparisons(|| {
            let mut emitted = 0;
            multiway_merge_join(iters(&inputs), |_| emitted += 1);
            emitted
        });
        assert_eq!(emitted, 1_024);
        assert_eq!(made - order_checks(&inputs), 2 * 64 * 1_024);
    }

    /// Unchecked, the join would emit key 1 once and step every input past
    /// it, losing input 0's second row with that key.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "an input's keys don't strictly increase")]
    fn refuses_a_repeated_key_in_debug_builds() {
        let inputs: [&[Row]; 2] = [&[(1, 0), (1, 1), (2, 2)], &[(1, 16), (2, 17)]];
        multiway_merge_join(iters(&inputs), |_| {});
    }

    /// The first input's 3 is out of order, though the join never compares
    /// it with a neighbour: it stops on 5, steps past it, and walks from 3.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "an input's keys don't strictly increase")]
    fn refuses_an_unsorted_input_in_debug_builds() {
        let inputs: [&[Row]; 2] = [&[(5, 0), (3, 1), (7, 2)], &[(5, 16), (7, 17)]];
        multiway_merge_join(iters(&inputs), |_| {});
    }
}
