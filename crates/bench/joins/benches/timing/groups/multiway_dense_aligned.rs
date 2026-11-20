// multiway_dense's rows, each input at the start of an allocation of its
// own, as a Vec an input lays them out: every input starts at the same
// offset in a page. The barber pole and leapfrog on them, set against
// multiway_dense, where each input starts further into its page than the
// last.
group! {
    name: "multiway_dense_aligned",
    workload: Dense => dense_aligned,
    params: [2, 4, 8, 16, 32, 64],
    algorithms: [BarberPole, Leapfrog],
}
