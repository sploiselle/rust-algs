//! Leapfrog join: intersecting any number of sorted inputs by seeking.

/// Joins any number of sorted inputs as
/// [`multiway_merge_join`](super::multiway_merge_join) does, emitting the same
/// tuples in the same order, but jumps past keys some input lacks instead of
/// reading them one at a time.
///
/// The input furthest behind seeks to the key of the input furthest ahead,
/// which makes it the furthest ahead. So the inputs stay in a cycle ordered by
/// their next keys, and finding the one furthest behind is a step around it
/// (Veldhuizen, *Leapfrog Triejoin*, 2014). Each input is furthest behind
/// once every `k` steps, and moves past a row each time, so the input with
/// the fewest rows bounds the work.
///
/// It takes `inputs` by value and works in the vector: a turn drops the rows
/// an input has passed from the front of its slice. A caller that wants the
/// vector afterwards clones it.
///
/// Unsorted inputs give wrong answers: it misses matches, and since it
/// compares only the inputs furthest behind and furthest ahead, it can join
/// rows whose keys differ. Inputs that repeat a key give wrong answers too.
/// Debug builds panic on both.
pub fn leapfrog_join<K: Ord, V>(mut inputs: Vec<&[(K, V)]>, mut emit: impl FnMut(&[&(K, V)])) {
    debug_assert!(
        inputs
            .iter()
            .all(|rows| rows.is_sorted_by(|a, b| a.0 < b.0)),
        "an input's keys don't strictly increase"
    );
    let k = inputs.len();
    if k == 0 || inputs.iter().any(|rows| rows.is_empty()) {
        return;
    }
    // The order the inputs take turns in: by first key. Sorting once is
    // enough. A turn moves the input furthest behind up to the furthest ahead
    // or past it, so it goes from the front of the line to the back and the
    // others keep their places.
    let mut turns: Vec<usize> = (0..k).collect();
    turns.sort_unstable_by_key(|&i| &inputs[i][0].0);
    // The input that moved last is furthest ahead: to start, the last by key.
    let mut ahead = turns[k - 1];
    let mut picked = Vec::with_capacity(k);
    for &behind in turns.iter().cycle() {
        let target = &inputs[ahead][0].0;
        if inputs[behind][0].0 == *target {
            // The furthest behind has caught up, so every input is at `target`.
            picked.clear();
            picked.extend(inputs.iter().map(|rows| &rows[0]));
            emit(&picked);
            // Step only `behind` past `target`, which makes it the furthest
            // ahead, as a seek would. Stepping every input would leave the
            // turns out of order; the others seek past `target` on theirs.
            inputs[behind] = &inputs[behind][1..];
        } else {
            inputs[behind] = seek(inputs[behind], target);
        }
        if inputs[behind].is_empty() {
            return;
        }
        ahead = behind;
    }
}

/// `rows` from the first row whose key is at least `target`. It gallops 1, 2,
/// 4, … rows ahead, then binary-searches the last stride, so skipping `d` rows
/// costs about 2 log₂ d comparisons.
fn seek<'a, K: Ord, V>(rows: &'a [(K, V)], target: &K) -> &'a [(K, V)] {
    // Gallop: every row before `bound / 2` is below `target`.
    let mut bound = 1;
    while bound < rows.len() && rows[bound].0 < *target {
        bound *= 2;
    }
    // So the first row at or past `target` is in `rows[bound / 2..=bound]`.
    // The gallop found that `rows[bound]`, if there is one, isn't below
    // `target`, so the search leaves it out: if every row it searches is
    // below, the answer is `bound`.
    let start = bound / 2;
    let end = rows.len().min(bound);
    let first = start + rows[start..end].partition_point(|row| row.0 < *target);
    &rows[first..]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::join::multiway_merge_join;
    use crate::join::testing::{Row, every_matching_tuple, iters, many, order_checks, tuples};
    use crate::test_util::{Counted, comparisons};
    use proptest::collection::{btree_set, vec};
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(crate::test_util::config())]

        #[test]
        fn agrees_with_every_matching_tuple(inputs in many()) {
            let inputs: Vec<&[Row]> = inputs.iter().map(Vec::as_slice).collect();
            let joined = tuples(|emit| leapfrog_join(inputs.clone(), emit));
            prop_assert_eq!(joined, every_matching_tuple(&inputs));
        }

        #[test]
        fn emits_exactly_what_the_barber_pole_emits(inputs in many()) {
            let inputs: Vec<&[Row]> = inputs.iter().map(Vec::as_slice).collect();
            let leapt = tuples(|emit| leapfrog_join(inputs.clone(), emit));
            let merged = tuples(|emit| multiway_merge_join(iters(&inputs), emit));
            prop_assert_eq!(leapt, merged);
        }

        /// Inputs of up to 2,000 rows and of very different lengths, so a seek
        /// gallops many strides and a walk passes many rows. Both joins emit
        /// one tuple for each key every input holds, in key order.
        #[test]
        fn long_inputs_join_on_the_keys_they_all_hold(
            sets in vec(btree_set(0u16..4_000, 0..2_000), 1..=4)
        ) {
            let inputs: Vec<Vec<(u16, usize)>> = sets
                .iter()
                .enumerate()
                .map(|(i, keys)| keys.iter().map(|&key| (key, i)).collect())
                .collect();
            let inputs: Vec<&[(u16, usize)]> = inputs.iter().map(Vec::as_slice).collect();
            let shared: Vec<Vec<(u16, usize)>> = sets[0]
                .iter()
                .filter(|key| sets.iter().all(|keys| keys.contains(key)))
                .map(|&key| (0..sets.len()).map(|i| (key, i)).collect())
                .collect();
            let mut leapt = Vec::new();
            leapfrog_join(inputs.clone(), |tuple| leapt.push(tuple.iter().map(|&&row| row).collect::<Vec<_>>()));
            prop_assert_eq!(&leapt, &shared);
            let mut walked = Vec::new();
            multiway_merge_join(iters(&inputs), |tuple| walked.push(tuple.iter().map(|&&row| row).collect::<Vec<_>>()));
            prop_assert_eq!(&walked, &shared);
        }

        /// Including on no rows, and for targets below and past every row.
        #[test]
        fn seek_lands_where_partition_point_does(keys in btree_set(any::<u8>(), 0..300), target in any::<u8>()) {
            let rows: Vec<(u8, ())> = keys.into_iter().map(|key| (key, ())).collect();
            let found = seek(&rows, &target);
            prop_assert_eq!(found.len(), rows.len() - rows.partition_point(|row| row.0 < target));
        }
    }

    #[test]
    fn with_one_input_it_emits_every_row() {
        let rows = [(1, 'a'), (2, 'b'), (4, 'c')];
        let mut emitted = Vec::new();
        leapfrog_join(vec![&rows], |tuple| emitted.push(*tuple[0]));
        assert_eq!(emitted, rows);
    }

    /// Every distance from 0 to 4,095 rows, against a bound of
    /// 2·⌈log₂(d + 2)⌉ + 1 comparisons: two per bit of `d + 1`, plus one.
    #[test]
    fn seek_skips_d_rows_in_about_two_log_d_comparisons() {
        let rows: Vec<(Counted, ())> = (0..10_000).map(|i| (Counted(i), ())).collect();
        for d in 0..4_096 {
            let (made, found) = comparisons(|| seek(&rows, &Counted(d)).len());
            assert_eq!(found, rows.len() - d as usize);
            let bits = u64::from(u32::BITS - (d + 1).leading_zeros());
            assert!(made <= 2 * bits + 1, "{made} comparisons to skip {d} rows");
        }
    }

    /// Ten keys spread through the middle input: leapfrog seeks the other two
    /// from one to the next. The input with the fewest rows bounds its work,
    /// not the inputs with the most.
    #[test]
    fn seeks_from_one_match_to_the_next() {
        let all: Vec<(Counted, ())> = (0..65_536).map(|i| (Counted(i), ())).collect();
        let ten: Vec<(Counted, ())> = (0..10).map(|i| (Counted(i * 6_553 + 17), ())).collect();
        let inputs: [&[(Counted, ())]; 3] = [&all, &ten, &all];
        let (leapt, emitted) = comparisons(|| {
            let mut emitted = 0;
            leapfrog_join(inputs.to_vec(), |_| emitted += 1);
            emitted
        });
        assert_eq!(emitted, 10);
        let leapt = leapt - order_checks(&inputs);
        assert!(leapt < 1_000, "leapfrog made {leapt} comparisons");
    }

    /// Unsorted and unchecked, input `a` falls back to key 0 after the match
    /// at 4, but leapfrog compares only `c`, furthest behind, with `b`,
    /// furthest ahead, both at key 4, and joins `a`'s row anyway.
    #[test]
    #[cfg(not(debug_assertions))]
    fn unsorted_inputs_can_join_rows_whose_keys_differ() {
        let a = [(1, 'a'), (4, 'b'), (0, 'c')];
        let b = [(2, 'p'), (4, 'q'), (9, 'r')];
        let c = [(3, 'x'), (4, 'y'), (9, 'z')];
        let mut keys = Vec::new();
        leapfrog_join(vec![&a, &b, &c], |tuple| {
            keys.push(tuple.iter().map(|row| row.0).collect::<Vec<_>>());
        });
        assert_eq!(keys, [[4, 4, 4], [0, 4, 4]]);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "an input's keys don't strictly increase")]
    fn refuses_an_unsorted_input_in_debug_builds() {
        let inputs: [&[Row]; 2] = [&[(1, 0), (4, 1), (0, 2)], &[(2, 16), (4, 17)]];
        leapfrog_join(inputs.to_vec(), |_| {});
    }

    /// Unchecked, it would join input 0's second row at key 1 with input
    /// 1's first, and never its first with input 1's second.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "an input's keys don't strictly increase")]
    fn refuses_a_repeated_key_in_debug_builds() {
        let inputs: [&[Row]; 2] = [&[(1, 0), (1, 1)], &[(1, 16), (1, 17)]];
        leapfrog_join(inputs.to_vec(), |_| {});
    }
}
