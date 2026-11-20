//! Times the `multiway_dense_aligned` group: see `groups/multiway_dense_aligned.rs` and `mod.rs`.

#[macro_use]
#[path = "mod.rs"]
mod timing;

include!("groups/multiway_dense_aligned.rs");
