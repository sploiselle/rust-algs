// k inputs that each hold every key: the barber pole against leapfrog, set
// against multiway_sparse, and against a binary plan, whose every
// intermediate result is as long as an input and a column wider than the
// last.
group! {
    name: "multiway_dense",
    workload: Dense => dense,
    params: [2, 4, 8, 16, 32, 64],
    algorithms: [BarberPole, Leapfrog, CascadeUnplanned],
}
