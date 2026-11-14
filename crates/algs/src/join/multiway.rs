//! Joining any number of sorted inputs on one key: all at once with a binary
//! heap, or two at a time.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::merge::merge_join;

/// Rows [`multiway_merge_join`] steps over one at a time before it gallops:
/// the row it wants is usually near.
const STEPS: usize = 8;

/// Joins any number of inputs sorted by key: for each key every input holds,
/// in key order, calls `emit` with a slice whose `i`-th row is input `i`'s row
/// with that key. With two inputs it emits what [`merge_join`] emits; with
/// none it emits nothing.
///
/// It is a k-way merge that skips what can't match. A min-heap of each
/// input's next key says which input is furthest behind in O(log k), and its
/// working memory is O(k). Beside the heap it holds the largest of those
/// keys. No smaller key can be in every input, which settles both of the
/// heap's cases:
///
/// - While the heap's top is below the largest, the top's input can't match
///   until it reaches it. So the input moves straight there, and the heap
///   sifts once however many rows that passes.
/// - When the top is the largest, every input is at that key. It joins, every
///   input moves on a row, and the `k` new keys are made a heap again in
///   O(k), where sifting each in would take O(k log k).
///
/// The heap holds a clone of each input's next key, not a reference to it. A
/// sift compares its way down the heap, and each comparison's outcome picks
/// the next entry to read. Through a reference, every one of those steps
/// reads the entry and then the key it points to; with the key in the entry,
/// it reads the entry alone. So it suits keys that are cheap to clone.
///
/// Unsorted inputs lose matches, and so does an input that repeats a key.
/// Debug builds panic on either, in the rows it moves over one at a time.
pub fn multiway_merge_join<K: Ord + Clone, V>(
    inputs: &[&[(K, V)]],
    mut emit: impl FnMut(&[&(K, V)]),
) {
    let k = inputs.len();
    let mut rest = inputs.to_vec();
    if k == 0 || rest.iter().any(|rows| rows.is_empty()) {
        return;
    }
    let mut picked = Vec::with_capacity(k);
    // Each input's next key and the input it came from, smallest key on top.
    let mut heads: BinaryHeap<_> = rest
        .iter()
        .enumerate()
        .map(|(i, rows)| Reverse((rows[0].0.clone(), i)))
        .collect();
    // The largest of those keys: no smaller key is in every input.
    let mut largest = rest.iter().map(|rows| &rows[0].0).max().unwrap().clone();
    loop {
        let Reverse((smallest, i)) = heads.peek().unwrap();
        if *smallest < largest {
            // Input `i` can't match before `largest`: move it there.
            let i = *i;
            rest[i] = seek(rest[i], &largest, i);
            // Once any input runs out, no later key is in all of them.
            let Some((next, _)) = rest[i].first() else {
                return;
            };
            // It is at `largest` or past it, so its key is the largest now.
            largest = next.clone();
            // Replace the top's key in place: one sift down.
            heads.peek_mut().unwrap().0.0 = next.clone();
            continue;
        }
        // The smallest next key is the largest, so every input is at it.
        picked.clear();
        picked.extend(rest.iter().map(|rows| &rows[0]));
        emit(&picked);
        // Every input moves on a row, and their next keys make a new heap.
        let mut entries = std::mem::take(&mut heads).into_vec();
        for Reverse((key, i)) in &mut entries {
            rest[*i] = &rest[*i][1..];
            let Some((next, _)) = rest[*i].first() else {
                return;
            };
            debug_assert!(next > key, "input {i}'s keys don't strictly increase");
            *key = next.clone();
            if *key > largest {
                largest = key.clone();
            }
        }
        heads = BinaryHeap::from(entries);
    }
}

/// `rows` from the first row whose key is at least `target`: a row at a time
/// for [`STEPS`] rows, then galloping 1, 2, 4, … rows ahead and
/// binary-searching the last stride, as [`leapfrog_join`](super::leapfrog_join)
/// seeks. `input` is which input they are, for a debug build's panic.
fn seek<'a, K: Ord, V>(mut rows: &'a [(K, V)], target: &K, input: usize) -> &'a [(K, V)] {
    for _ in 0..STEPS {
        match rows {
            [(key, _), after @ ..] if key < target => {
                debug_assert!(
                    after.first().is_none_or(|next| next.0 > *key),
                    "input {input}'s keys don't strictly increase"
                );
                rows = after;
            }
            _ => return rows,
        }
    }
    // Every row before `bound / 2` is below `target`, and `rows[bound]`, if
    // there is one, isn't.
    let mut bound = 1;
    while bound < rows.len() && rows[bound].0 < *target {
        bound *= 2;
    }
    let start = bound / 2;
    let end = rows.len().min(bound);
    &rows[start + rows[start..end].partition_point(|row| row.0 < *target)..]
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

    /// Ten keys spread through the middle input: the other two move from one
    /// to the next, and the rows between are galloped over, not read.
    #[test]
    fn skips_what_cant_match() {
        let all: Vec<(Counted, ())> = (0..65_536).map(|i| (Counted(i), ())).collect();
        let ten: Vec<(Counted, ())> = (0..10).map(|i| (Counted(i * 6_553 + 17), ())).collect();
        let inputs: [&[(Counted, ())]; 3] = [&all, &ten, &all];
        let (made, emitted) = comparisons(|| {
            let mut emitted = 0;
            multiway_merge_join(&inputs, |_| emitted += 1);
            emitted
        });
        assert_eq!(emitted, 10);
        assert!(made < 2_000, "{made} comparisons");
    }

    /// When every input has every key there is nothing to skip, and a round
    /// costs a few comparisons an input: making a heap of the next keys, not
    /// sifting each one in.
    #[test]
    fn a_round_every_input_is_in_costs_a_few_comparisons_an_input() {
        let rows: Vec<(Counted, ())> = (0..1_024).map(|i| (Counted(i), ())).collect();
        let inputs = vec![rows.as_slice(); 64];
        let (made, emitted) = comparisons(|| {
            let mut emitted = 0;
            multiway_merge_join(&inputs, |_| emitted += 1);
            emitted
        });
        assert_eq!(emitted, 1_024);
        let a_row = made as f64 / (64.0 * 1_024.0);
        assert!(a_row < 5.0, "{a_row} comparisons a row");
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
