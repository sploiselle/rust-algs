//! The merge joins: two sorted inputs walked side by side, and any number
//! walked at once, in turn. Each runs unchanged on [`logged`] keys and is
//! drawn on tracks.

use std::cmp::Ordering;

use algs::join::{merge_join, multiway_merge_join};

use super::Figure;
use super::leapfrog::{accounts, on};
use super::logged::{self, At, Logged};
use crate::model::{Diagram, Mark, Rich, Span, Track, Tracks, TracksFrame, actor_span, rich};

/// The question's tables: A and B share `k1` and `k4`.
pub(super) fn question() -> (Vec<u64>, Vec<u64>) {
    (vec![0, 1, 2, 4], vec![1, 3, 4])
}

fn name(n: &'static str) -> Span {
    actor_span(n, n)
}

/// The keys every input holds, in order.
fn common(inputs: &[Vec<u64>]) -> Vec<u64> {
    inputs[0]
        .iter()
        .copied()
        .filter(|k| inputs.iter().all(|i| i.contains(k)))
        .collect()
}

/// A comparison per step: the smaller key moves past its row, and equal keys
/// join and both move.
pub(super) fn merge_join_steps() -> Figure {
    let (a, b) = question();
    let inputs = vec![a, b];
    let rows = logged::rows(&inputs);
    let log = logged::record(|| {
        merge_join(&rows[0], &rows[1], |l, r| logged::emitted([l, r]));
    });
    let label = |k: u64| Span::value(format!("k{k}"));
    let names = ["A", "B"];
    let mut d = Tracks::new(
        "A merge join compares the two heads and moves past the smaller",
        names
            .iter()
            .zip(&inputs)
            .map(|(n, k)| Track::input(n, k.clone()))
            .collect(),
    )
    .key_prefix("k");
    d.frame(TracksFrame {
        cursors: on(vec![0, 0]),
        narration: rich![
            "Each input starts at its first key: ",
            name("A"),
            " at ",
            label(inputs[0][0]),
            " and ",
            name("B"),
            " at ",
            label(inputs[1][0]),
            "."
        ],
        ..TracksFrame::default()
    });
    let mut cursors = [0usize, 0];
    let mut joined = Vec::new();
    let mut compared = 0;
    let mut moved_past = 0;
    let mut entries = log.iter().peekable();
    while let Some(e) = entries.next() {
        // Debug builds first check each input is sorted, comparing rows
        // within it; the merge only ever compares the two heads.
        let (a, b, holds) = match *e {
            Logged::Lt { a, b, .. } if a.input == b.input => continue,
            Logged::Lt { a, b, below } => (a, b, below),
            Logged::Eq { a, b, equal } => (a, b, equal),
            _ => panic!("the merge compares and emits, not {e:?}"),
        };
        compared += 1;
        let head = |input| At {
            input,
            row: cursors[input],
        };
        assert_eq!(a, head(a.input), "it compares the heads");
        assert_eq!(b, head(b.input), "it compares the heads");
        if !holds {
            // A run on one side ends, or two heads don't match: nothing moves.
            continue;
        }
        let equal = matches!(e, Logged::Eq { .. });
        let lk = inputs[0][cursors[0]];
        let rk = inputs[1][cursors[1]];
        let moved: Vec<usize> = if equal {
            let l = head(0);
            let r = head(1);
            assert_eq!(
                entries.next(),
                Some(&Logged::Emit(vec![l, r])),
                "equal keys join"
            );
            joined.push(lk);
            vec![0, 1]
        } else {
            vec![a.input]
        };
        moved_past += moved.len();
        let marks = moved
            .iter()
            .map(|&t| Mark::Jump {
                track: t,
                from: cursors[t],
                to: cursors[t] + 1,
            })
            .filter(|m| matches!(m, Mark::Jump { track, to, .. } if *to < inputs[*track].len()))
            .collect();
        for &t in &moved {
            cursors[t] += 1;
        }
        let mut narration = if equal {
            rich![
                label(lk),
                " is in both, so it's joined, and both move past it."
            ]
        } else if a.input == 0 {
            rich![
                label(lk),
                " is below ",
                label(rk),
                ", so ",
                name("A"),
                " moves past it."
            ]
        } else {
            rich![
                label(rk),
                " is below ",
                label(lk),
                ", so ",
                name("B"),
                " moves past it."
            ]
        };
        if let Some(t) = (0..2).find(|&t| cursors[t] == inputs[t].len()) {
            narration = narration
                .then(" ")
                .then(name(names[t]))
                .then(" has no rows left, so the join ends.");
        }
        d.frame(TracksFrame {
            cursors: on(cursors.to_vec()),
            target: equal.then_some((lk, true)),
            marks,
            joined: joined.clone(),
            narration,
            ..TracksFrame::default()
        });
    }
    assert_eq!(joined, common(&inputs));
    assert!(
        compared <= 3 * moved_past,
        "at most three comparisons for each row it moves past"
    );
    assert!(
        cursors.iter().zip(&inputs).any(|(&c, i)| c == i.len()),
        "it stops once an input runs out"
    );
    Figure {
        stem: "merge-join",
        diagram: Diagram::Tracks(d),
    }
}

/// The leapfrog inputs joined by the carousel, a step per input it visits.
/// The largest next key seen, the count of inputs at it and each input's
/// place are the figure's own, and the log holds them to the code: every row
/// an input moves over is one the code compared with the largest, in order;
/// every visit ends with the code comparing the row it landed on with the
/// largest; and the code emits what the figure joins.
pub(super) fn carousel_join() -> Figure {
    let (names, inputs) = accounts();
    let k = inputs.len();
    let rows = logged::rows(&inputs);
    let slices: Vec<&[_]> = rows.iter().map(Vec::as_slice).collect();
    let log = logged::record(|| {
        multiway_merge_join(&slices, |tuple| logged::emitted(tuple.iter().copied()));
    });
    let key_at = |at: At| inputs[at.input][at.row];
    let value = |key: u64| Span::value(key.to_string());

    let mut d = Tracks::new(
        "A carousel moves each input in turn up to the largest next key it has seen",
        names
            .iter()
            .zip(&inputs)
            .map(|(n, keys)| Track::input(n, keys.clone()))
            .collect(),
    );
    let mut cursors = vec![0; k];
    let mut largest = At { input: 0, row: 0 };
    let mut at_it = 0;
    let mut joined = Vec::new();
    // What the panel says of the largest and the count.
    let state = |largest: At, at_it: usize| -> Vec<Rich> {
        vec![
            rich![
                "largest: ",
                value(key_at(largest)),
                ", ",
                name(names[largest.input]),
                "'s"
            ],
            rich![Span::value(format!("inputs at it: {at_it} of {k}"))],
        ]
    };
    d.frame(TracksFrame {
        cursors: on(cursors.clone()),
        target: Some((key_at(largest), false)),
        panel: state(largest, at_it),
        narration: rich![
            "The carousel starts with ",
            name(names[0]),
            "'s first key, ",
            value(key_at(largest)),
            ", as the largest next key it has seen."
        ],
        ..TracksFrame::default()
    });

    let mut i = 0;
    'visits: for t in (0..k).cycle() {
        // The input's rows are compared with the largest, one after another,
        // up to the first that isn't below it. A debug build also checks
        // each row against the one before, with `<`.
        let from = cursors[t];
        let target = key_at(largest);
        let ran_out = loop {
            match log.get(i) {
                Some(&Logged::Cmp { a, b, ord }) => {
                    assert_eq!(
                        (a, b),
                        (
                            At {
                                input: t,
                                row: cursors[t]
                            },
                            largest
                        ),
                        "the row compared is the input's next, with the largest"
                    );
                    i += 1;
                    if ord != Ordering::Less {
                        break false;
                    }
                    cursors[t] += 1;
                }
                Some(Logged::Lt { a, b, .. }) if a.input == t && b.input == t => i += 1,
                None => break true,
                other => panic!("moving {} up to {target}: {other:?}", names[t]),
            }
        };
        let mut narration = if cursors[t] == from {
            rich![name(names[t]), " is at ", value(inputs[t][from]), "."]
        } else if ran_out {
            rich![
                name(names[t]),
                " moves up towards ",
                value(target),
                " and runs out of rows. No later key is in every input, and the join ends."
            ]
        } else {
            rich![
                name(names[t]),
                " moves up to ",
                value(target),
                ", past everything below it, and lands on ",
                value(inputs[t][cursors[t]]),
                "."
            ]
        };
        if ran_out {
            assert_eq!(cursors[t], inputs[t].len());
            d.frame(TracksFrame {
                cursors: on(cursors.clone()),
                target: Some((target, false)),
                joined: joined.clone(),
                panel: state(largest, at_it),
                narration,
                ..TracksFrame::default()
            });
            break 'visits;
        }
        // Then the row it landed on, with the largest.
        while matches!(log.get(i), Some(Logged::Lt { a, b, .. }) if a.input == t && b.input == t) {
            i += 1;
        }
        let here = At {
            input: t,
            row: cursors[t],
        };
        let Some(&Logged::Eq { a, b, equal }) = log.get(i) else {
            panic!("a visit ends by comparing where it landed with the largest");
        };
        i += 1;
        assert_eq!((a, b), (here, largest));
        if equal {
            at_it += 1;
            narration = narration.then(match at_it {
                1 => " That's the largest next key seen: 1 input is at it.".to_string(),
                n if n == k => format!(" That's the largest: all {k} inputs are at it."),
                n => format!(" That's the largest: {n} inputs are at it."),
            });
        } else {
            largest = here;
            at_it = 1;
            narration = narration
                .then(" That's past the largest seen, so ")
                .then(value(key_at(here)))
                .then(" is the largest now, and the count starts again.");
        }
        if at_it < k {
            d.frame(TracksFrame {
                cursors: on(cursors.clone()),
                target: Some((key_at(largest), false)),
                joined: joined.clone(),
                panel: state(largest, at_it),
                narration,
                ..TracksFrame::default()
            });
            continue;
        }
        // Every input is at the largest: it joins, and they all move on.
        let Some(Logged::Emit(emitted)) = log.get(i) else {
            panic!("with every input at the largest, the key joins");
        };
        i += 1;
        let all: Vec<At> = cursors
            .iter()
            .enumerate()
            .map(|(input, &row)| At { input, row })
            .collect();
        assert_eq!(emitted, &all, "the code joins the rows the figure is at");
        joined.push(key_at(largest));
        let panel = state(largest, at_it);
        for cursor in &mut cursors {
            *cursor += 1;
        }
        // A debug build checks each input's next row against the one joined.
        while matches!(log.get(i), Some(Logged::Lt { a, b, .. }) if a.input == b.input) {
            i += 1;
        }
        narration = narration
            .then(" So ")
            .then(value(key_at(largest)))
            .then(" is joined, and every input moves on a row.");
        let ended = (0..k).find(|&t| cursors[t] == inputs[t].len());
        if let Some(t) = ended {
            narration = narration
                .then(" ")
                .then(name(names[t]))
                .then(" has none left, so no later key is in every input, and the join ends.");
        }
        d.frame(TracksFrame {
            cursors: on(cursors.clone()),
            target: Some((key_at(largest), true)),
            joined: joined.clone(),
            panel,
            narration,
            ..TracksFrame::default()
        });
        if ended.is_some() {
            break;
        }
        at_it = 0;
    }
    assert_eq!(i, log.len(), "the figure draws everything the code did");
    assert_eq!(joined, common(&inputs));
    Figure {
        stem: "carousel-join",
        diagram: Diagram::Tracks(d),
    }
}
