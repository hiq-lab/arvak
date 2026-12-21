//! Compiler correctness for classical `if`/`else` feed-forward blocks.
//!
//! Oracle: the exact branch-enumerating reference simulator in
//! `common/refsim.rs` (shares no code with the compiler). Every loop is
//! seeded; failure messages name the case.

mod common;

use arvak_compile::passes::{
    BasicRouting, BasisTranslation, CancelCX, DenseLayout, NeutralAtomRouting, Optimize1qGates,
    SabreRouting, TrivialLayout, Unroll3q, VerifyCompilation,
};
use arvak_compile::property::{BasisGates, CouplingMap, Layout};
use arvak_compile::{NoiseInjectionPass, Pass, PropertySet};
use arvak_ir::{
    Circuit, CircuitDag, ClbitId, Condition, IfElse, Instruction, InstructionKind, NoiseProfile,
    QubitId, StandardGate,
};
use common::refsim::Rng;
use common::{
    BASES, GenOpts, all_ops, assert_basis, assert_coupling, assert_outcome_semantics, compile,
    count_name, garnet_20, grid, heavy_hex_27, op_multiset_of, random_ff_circuit, ring, topologies,
};

const MAX_COMPACT: usize = 14;

fn bit(c: u32) -> Condition {
    Condition::bit(ClbitId(c), true)
}

fn x(q: u32) -> Instruction {
    Instruction::single_qubit_gate(StandardGate::X, QubitId(q))
}

fn cx(a: u32, b: u32) -> Instruction {
    Instruction::two_qubit_gate(StandardGate::CX, QubitId(a), QubitId(b))
}

fn h(q: u32) -> Instruction {
    Instruction::single_qubit_gate(StandardGate::H, QubitId(q))
}

fn rz(t: f64, q: u32) -> Instruction {
    Instruction::single_qubit_gate(StandardGate::Rz(t.into()), QubitId(q))
}

fn blocks(dag: &CircuitDag) -> Vec<IfElse> {
    all_ops(dag)
        .iter()
        .filter_map(|i| i.as_if_else().cloned())
        .collect()
}

fn layouts_equal(a: &Layout, b: &Layout) -> bool {
    a.len() == b.len() && a.iter().all(|(l, p)| b.get_physical(l) == Some(p))
}

// ---------------------------------------------------------------------------
// CouplingMap::permutation_swaps
// ---------------------------------------------------------------------------

fn random_layout(rng: &mut Rng, k: usize, n: usize) -> Layout {
    let mut pool: Vec<u32> = (0..n as u32).collect();
    let mut l = Layout::new();
    for q in 0..k {
        let p = pool.swap_remove(rng.below(pool.len()));
        l.add(QubitId(q as u32), p);
    }
    l
}

#[test]
fn permutation_swaps_is_exact_on_all_topologies() {
    let mut maps = topologies();
    maps.push(("star7", CouplingMap::star(7)));
    maps.push(("grid4x5", grid(4, 5)));
    let mut total = 0usize;
    for (name, cmap) in &maps {
        let n = cmap.num_qubits() as usize;
        // Identity costs nothing.
        let id = random_layout(&mut Rng(1), n, n);
        assert!(
            cmap.permutation_swaps(&id, &id).unwrap().is_empty(),
            "{name}"
        );
        for seed in 0..60 * common::scale() {
            let mut rng = Rng(seed ^ (n as u64) << 8);
            // Full permutations and partial layouts (free ancilla tokens).
            let k = if seed % 2 == 0 { n } else { 1 + rng.below(n) };
            let from = random_layout(&mut rng, k, n);
            let to = random_layout(&mut rng, k, n);
            let swaps = cmap.permutation_swaps(&from, &to).unwrap();
            assert!(swaps.len() <= n * (n - 1) / 2, "{name}/seed{seed}");
            let mut l = from.clone();
            for &(a, b) in &swaps {
                assert!(
                    cmap.is_connected(a, b),
                    "{name}/seed{seed}: ({a},{b}) not an edge"
                );
                l.swap(a, b);
            }
            assert!(layouts_equal(&l, &to), "{name}/seed{seed}: wrong result");
            total += swaps.len();
        }
    }
    assert!(total > 0);
}

#[test]
fn permutation_swaps_transpositions() {
    let cmap = CouplingMap::linear(5);
    let from = Layout::trivial(5);
    let mut adj = Layout::trivial(5);
    adj.swap(1, 2);
    assert_eq!(cmap.permutation_swaps(&from, &adj).unwrap().len(), 1);
    let mut far = Layout::trivial(5);
    far.swap(0, 4);
    let swaps = cmap.permutation_swaps(&from, &far).unwrap();
    let mut l = from.clone();
    for &(a, b) in &swaps {
        l.swap(a, b);
    }
    assert!(layouts_equal(&l, &far));
    // Disconnected components cannot exchange qubits.
    let split = CouplingMap::from_edge_list(4, &[(0, 1), (2, 3)]);
    let mut cross = Layout::trivial(4);
    cross.swap(1, 2);
    assert!(
        split
            .permutation_swaps(&Layout::trivial(4), &cross)
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// Routing of block bodies
// ---------------------------------------------------------------------------

fn route(
    circuit: &Circuit,
    cmap: &CouplingMap,
    sabre: bool,
    dense: bool,
) -> (CircuitDag, PropertySet) {
    let mut props = PropertySet::new();
    props.coupling_map = Some(cmap.clone());
    let mut dag = circuit.dag().clone();
    Unroll3q.run(&mut dag, &mut props).unwrap();
    if dense {
        DenseLayout.run(&mut dag, &mut props).unwrap();
    } else {
        TrivialLayout.run(&mut dag, &mut props).unwrap();
    }
    if sabre {
        SabreRouting::new().run(&mut dag, &mut props).unwrap();
    } else {
        BasicRouting.run(&mut dag, &mut props).unwrap();
    }
    (dag, props)
}

/// Replay the routed program from the initial layout: every SWAP updates
/// the layout; every body must exit with the layout its block was entered
/// with. Returns the layout at the end. Requires that the input had no
/// user SWAP gates (so every SWAP is a routing SWAP).
fn replay_layouts(ops: &[Instruction], layout: &mut Layout, label: &str) {
    for inst in ops {
        if let Some(b) = inst.as_if_else() {
            for (name, body) in [("true", &b.true_body), ("false", &b.false_body)] {
                let mut l = layout.clone();
                replay_layouts(body, &mut l, label);
                assert!(
                    layouts_equal(&l, layout),
                    "{label}: {name} body exits with a different layout"
                );
            }
        } else if inst.name() == "swap" {
            layout.swap(inst.qubits[0].0, inst.qubits[1].0);
        }
    }
}

fn top_ops(dag: &CircuitDag) -> Vec<Instruction> {
    dag.topological_ops().map(|(_, i)| i.clone()).collect()
}

#[test]
fn body_cx_between_distant_qubits_is_routed_and_restored() {
    let cmap = CouplingMap::linear(5);
    let mut c = Circuit::with_size("ff", 5, 1);
    c.h(QubitId(0)).unwrap();
    c.measure(QubitId(0), ClbitId(0)).unwrap();
    c.dag_mut()
        .apply(Instruction::if_else(bit(0), vec![cx(0, 3)], vec![cx(4, 1)]).unwrap())
        .unwrap();
    c.cx(QubitId(1), QubitId(2)).unwrap();
    let mut without = Circuit::with_size("ff", 5, 1);
    without.h(QubitId(0)).unwrap();
    without.measure(QubitId(0), ClbitId(0)).unwrap();
    without.cx(QubitId(1), QubitId(2)).unwrap();

    for sabre in [false, true] {
        let label = if sabre { "sabre" } else { "basic" };
        let (dag, props) = route(&c, &cmap, sabre, false);
        assert_coupling(&dag, &cmap, label);
        let b = &blocks(&dag)[0];
        for body in [&b.true_body, &b.false_body] {
            let swaps = body.iter().filter(|i| i.name() == "swap").count();
            assert!(
                swaps >= 4,
                "{label}: routing + restore SWAPs expected, got {swaps}"
            );
            assert_eq!(body.iter().filter(|i| i.name() == "cx").count(), 1);
        }
        let mut l = props.initial_layout.clone().unwrap();
        replay_layouts(&top_ops(&dag), &mut l, label);
        assert!(layouts_equal(&l, props.layout.as_ref().unwrap()), "{label}");
        let (_, props_without) = route(&without, &cmap, sabre, false);
        assert!(
            layouts_equal(
                props.layout.as_ref().unwrap(),
                props_without.layout.as_ref().unwrap()
            ),
            "{label}: the block changed the outer final layout"
        );
        assert!(assert_outcome_semantics(
            c.dag(),
            &dag,
            &props,
            MAX_COMPACT,
            label
        ));
    }
}

/// The bug class of design §6.4: a block must never be scheduled before the
/// measurement that feeds it, even when its qubits are disjoint from the
/// measured qubit and SABRE could otherwise reorder them.
#[test]
fn sabre_never_reorders_a_block_against_its_feeding_measurement() {
    let cmap = CouplingMap::linear(6);
    let mut c = Circuit::with_size("ff", 6, 2);
    c.h(QubitId(0)).unwrap();
    c.cx(QubitId(0), QubitId(5)).unwrap();
    c.measure(QubitId(0), ClbitId(0)).unwrap();
    // A 2-qubit block on qubits disjoint from q0 (used to be routed as a
    // 2-qubit gate with no clbit fence).
    c.dag_mut()
        .apply(Instruction::if_else(bit(0), vec![x(2), x(4)], vec![]).unwrap())
        .unwrap();
    c.measure(QubitId(2), ClbitId(1)).unwrap();
    c.measure(QubitId(4), ClbitId(1)).unwrap();
    let (dag, props) = route(&c, &cmap, true, false);
    let ops = top_ops(&dag);
    let pos = |pred: &dyn Fn(&Instruction) -> bool| ops.iter().position(pred).unwrap();
    let m0 = pos(&|i| i.is_measure() && i.clbits == vec![ClbitId(0)]);
    let blk = pos(&|i| i.is_if_else());
    assert!(
        m0 < blk,
        "block scheduled before the measurement feeding it"
    );
    assert!(assert_outcome_semantics(
        c.dag(),
        &dag,
        &props,
        MAX_COMPACT,
        "sabre-order"
    ));
}

#[test]
fn two_qubit_block_is_not_routed_as_a_gate() {
    let cmap = CouplingMap::linear(5);
    let mut c = Circuit::with_size("ff", 5, 1);
    c.dag_mut()
        .apply(Instruction::if_else(bit(0), vec![x(0), x(4)], vec![]).unwrap())
        .unwrap();
    for sabre in [false, true] {
        let (dag, _) = route(&c, &cmap, sabre, false);
        assert_eq!(count_name(&dag, "swap"), 0, "sabre={sabre}");
    }
}

fn without_swaps(inst: &Instruction) -> Instruction {
    match &inst.kind {
        InstructionKind::Gate(g) if g.name() == "swap" => {
            Instruction::two_qubit_gate(StandardGate::CZ, inst.qubits[0], inst.qubits[1])
        }
        InstructionKind::IfElse(b) => Instruction::if_else(
            b.condition.clone(),
            b.true_body.iter().map(without_swaps).collect(),
            b.false_body.iter().map(without_swaps).collect(),
        )
        .unwrap(),
        _ => inst.clone(),
    }
}

/// Property: for every topology, router and layout, routing preserves the
/// op multiset inside every body (block by block), satisfies coupling
/// inside bodies, leaves identical layouts at both branch exits and the
/// exact outcome distribution.
#[test]
fn routing_preserves_bodies_coupling_and_exit_layouts() {
    let mut checked = 0usize;
    let mut with_body_swaps = 0usize;
    let mut maps = topologies();
    maps.push(("ring6", ring(6)));
    for (tname, cmap) in &maps {
        for (rname, sabre) in [("basic", false), ("sabre", true)] {
            for (lname, dense) in [("trivial", false), ("dense", true)] {
                for seed in 0..10 * common::scale() {
                    let mut rng = Rng(seed * 104_729 + tname.len() as u64 * 7 + u64::from(sabre));
                    let n = 3 + rng.below(4);
                    let opts = GenOpts {
                        n,
                        num_clbits: 3,
                        ops: 14,
                        barrier_pct: 5,
                        measure_pct: 15,
                        reset_pct: 4,
                        max_nonunitary: 6,
                    };
                    let raw = random_ff_circuit(&mut rng, opts, 30, 2);
                    let mut circuit = Circuit::with_size("ff", n as u32, 3);
                    for inst in top_ops(raw.dag()) {
                        circuit.dag_mut().apply(without_swaps(&inst)).unwrap();
                    }
                    for q in 0..n.min(3) {
                        circuit
                            .measure(QubitId(q as u32), ClbitId(q as u32))
                            .unwrap();
                    }
                    let label = format!("{tname}/{rname}/{lname}/seed{seed}/n{n}");
                    let mut unrolled = circuit.dag().clone();
                    Unroll3q
                        .run(&mut unrolled, &mut PropertySet::new())
                        .unwrap();
                    let (dag, props) = route(&circuit, cmap, sabre, dense);
                    assert_coupling(&dag, cmap, &label);

                    let (bu, br) = (blocks(&unrolled), blocks(&dag));
                    assert_eq!(bu.len(), br.len(), "{label}: block count");
                    for (k, (u, r)) in bu.iter().zip(&br).enumerate() {
                        assert_eq!(u.condition, r.condition, "{label}: block {k} condition");
                        for (bn, a, b) in [
                            ("true", &u.true_body, &r.true_body),
                            ("false", &u.false_body, &r.false_body),
                        ] {
                            assert_eq!(
                                op_multiset_of(a),
                                op_multiset_of(b),
                                "{label}: block {k} {bn} body ops changed"
                            );
                            if b.iter().any(|i| i.name() == "swap") {
                                with_body_swaps += 1;
                            }
                        }
                    }
                    let mut l = props.initial_layout.clone().unwrap();
                    replay_layouts(&top_ops(&dag), &mut l, &label);
                    assert!(
                        layouts_equal(&l, props.layout.as_ref().unwrap()),
                        "{label}: final layout inconsistent with the routed program"
                    );
                    if assert_outcome_semantics(circuit.dag(), &dag, &props, MAX_COMPACT, &label) {
                        checked += 1;
                    }
                }
            }
        }
    }
    eprintln!("routing: {checked} cases checked, {with_body_swaps} bodies needed SWAPs");
    assert!(checked >= 200, "only {checked} routing cases checked");
    assert!(
        with_body_swaps >= 50,
        "only {with_body_swaps} bodies needed routing"
    );
}

// ---------------------------------------------------------------------------
// Full pipeline: exact outcome distributions
// ---------------------------------------------------------------------------

#[test]
fn pipeline_feed_forward_preserves_outcome_distribution() {
    let mut checked = 0usize;
    let mut blocks_seen = 0usize;
    for (tname, cmap) in topologies() {
        for level in 0..=3u8 {
            for (bname, basis) in [BASES[0], BASES[3], BASES[5]] {
                for seed in 0..5 * common::scale() {
                    let mut rng = Rng(seed * 131 + u64::from(level) * 17 + tname.len() as u64);
                    let n = 2 + rng.below(4);
                    let opts = GenOpts {
                        n,
                        num_clbits: n + 1,
                        ops: 16,
                        barrier_pct: 5,
                        measure_pct: 14,
                        reset_pct: 4,
                        max_nonunitary: 6,
                    };
                    let mut circuit = random_ff_circuit(&mut rng, opts, 25, 2);
                    for q in 0..n {
                        circuit
                            .measure(QubitId(q as u32), ClbitId(q as u32))
                            .unwrap();
                    }
                    blocks_seen += blocks(circuit.dag()).len();
                    let label = format!("{tname}/o{level}/{bname}/seed{seed}/n{n}");
                    let (dag, props) = compile(&circuit, &cmap, Some(basis()), level)
                        .unwrap_or_else(|e| panic!("{label}: compile failed: {e}"));
                    assert_coupling(&dag, &cmap, &label);
                    assert_basis(&dag, &basis(), &label);
                    assert_eq!(
                        blocks(&dag).len(),
                        blocks(circuit.dag()).len(),
                        "{label}: block count changed"
                    );
                    assert_eq!(
                        count_name(&dag, "measure"),
                        count_name(circuit.dag(), "measure"),
                        "{label}: measurement count changed"
                    );
                    if assert_outcome_semantics(circuit.dag(), &dag, &props, MAX_COMPACT, &label) {
                        checked += 1;
                    }
                }
            }
        }
    }
    eprintln!("pipeline: {checked} cases checked exactly, {blocks_seen} blocks");
    assert!(
        checked >= 300,
        "only {checked} feed-forward pipeline cases checked"
    );
    assert!(blocks_seen >= 300, "only {blocks_seen} blocks generated");
}

// ---------------------------------------------------------------------------
// Per-pass: recursion into bodies, never across a block
// ---------------------------------------------------------------------------

fn block_body(dag: &CircuitDag) -> Vec<Instruction> {
    blocks(dag)[0].true_body.clone()
}

#[test]
fn optimize_1q_recurses_but_never_merges_across_a_block() {
    let mut c = Circuit::with_size("ff", 1, 1);
    c.dag_mut().apply(rz(0.3, 0)).unwrap();
    c.dag_mut()
        .apply(Instruction::if_else(bit(0), vec![h(0), rz(0.2, 0), h(0), h(0)], vec![]).unwrap())
        .unwrap();
    c.dag_mut().apply(rz(0.4, 0)).unwrap();
    let mut dag = c.dag().clone();
    Optimize1qGates::new()
        .run(&mut dag, &mut PropertySet::new())
        .unwrap();
    let top = top_ops(&dag);
    assert_eq!(
        top.len(),
        3,
        "rz before/after the block must not merge: {top:?}"
    );
    assert!(top[1].is_if_else());
    assert!(
        block_body(&dag).len() < 4,
        "body not optimized: {:?}",
        block_body(&dag)
    );
    assert!(assert_outcome_semantics(
        c.dag(),
        &dag,
        &PropertySet::new(),
        4,
        "opt1q"
    ));
}

#[test]
fn cancel_cx_recurses_but_never_cancels_across_a_block() {
    let mut c = Circuit::with_size("ff", 2, 1);
    c.cx(QubitId(0), QubitId(1)).unwrap();
    c.dag_mut()
        .apply(Instruction::if_else(bit(0), vec![cx(0, 1), cx(0, 1), x(0)], vec![]).unwrap())
        .unwrap();
    c.cx(QubitId(0), QubitId(1)).unwrap();
    let mut dag = c.dag().clone();
    CancelCX.run(&mut dag, &mut PropertySet::new()).unwrap();
    let top = top_ops(&dag);
    assert_eq!(
        top.iter().filter(|i| i.name() == "cx").count(),
        2,
        "{top:?}"
    );
    assert_eq!(
        block_body(&dag),
        vec![x(0)],
        "cx;cx inside the body cancels"
    );
    assert!(assert_outcome_semantics(
        c.dag(),
        &dag,
        &PropertySet::new(),
        4,
        "cancel"
    ));

    // A body that cancels to nothing leaves an (empty) block that no longer
    // touches the qubits, so cancelling across it is then legitimate.
    let mut c = Circuit::with_size("ff", 2, 1);
    c.cx(QubitId(0), QubitId(1)).unwrap();
    c.dag_mut()
        .apply(Instruction::if_else(bit(0), vec![cx(0, 1), cx(0, 1)], vec![]).unwrap())
        .unwrap();
    c.cx(QubitId(0), QubitId(1)).unwrap();
    let mut dag = c.dag().clone();
    CancelCX.run(&mut dag, &mut PropertySet::new()).unwrap();
    assert_eq!(blocks(&dag).len(), 1, "the emptied block is kept");
    assert!(block_body(&dag).is_empty());
    assert_eq!(count_name(&dag, "cx"), 0);
}

#[test]
fn translation_and_unroll_recurse_into_bodies() {
    let mut c = Circuit::with_size("ff", 3, 1);
    c.dag_mut()
        .apply(
            Instruction::if_else(
                bit(0),
                vec![
                    Instruction::single_qubit_gate(StandardGate::H, QubitId(0)),
                    Instruction::gate(StandardGate::CCX, [QubitId(0), QubitId(1), QubitId(2)]),
                ],
                vec![Instruction::single_qubit_gate(StandardGate::T, QubitId(2))],
            )
            .unwrap(),
        )
        .unwrap();
    let mut props = PropertySet::new();
    props.basis_gates = Some(BasisGates::iqm());
    let mut dag = c.dag().clone();
    Unroll3q.run(&mut dag, &mut props).unwrap();
    assert!(
        all_ops(&dag)
            .iter()
            .all(|i| !(i.is_gate() && i.qubits.len() > 2))
    );
    BasisTranslation.run(&mut dag, &mut props).unwrap();
    assert_basis(&dag, &BasisGates::iqm(), "iqm");
    assert!(assert_outcome_semantics(
        c.dag(),
        &dag,
        &PropertySet::new(),
        4,
        "translate"
    ));
}

#[test]
fn dense_layout_counts_interactions_inside_bodies_only_for_gates() {
    // The only interaction is inside a body: q0 and q4 must end adjacent.
    let cmap = CouplingMap::linear(8);
    let mut c = Circuit::with_size("ff", 5, 1);
    c.dag_mut()
        .apply(Instruction::if_else(bit(0), vec![cx(0, 4)], vec![]).unwrap())
        .unwrap();
    let mut props = PropertySet::new();
    props.coupling_map = Some(cmap.clone());
    let mut dag = c.dag().clone();
    DenseLayout.run(&mut dag, &mut props).unwrap();
    let l = props.layout.unwrap();
    let (p0, p4) = (
        l.get_physical(QubitId(0)).unwrap(),
        l.get_physical(QubitId(4)).unwrap(),
    );
    assert_eq!(cmap.distance(p0, p4), Some(1));

    // A 2-operand block without a 2q gate is not an interaction.
    let mut c = Circuit::with_size("ff", 5, 1);
    c.dag_mut()
        .apply(Instruction::if_else(bit(0), vec![x(0), x(4)], vec![]).unwrap())
        .unwrap();
    let mut props = PropertySet::new();
    props.coupling_map = Some(cmap);
    let mut dag = c.dag().clone();
    DenseLayout.run(&mut dag, &mut props).unwrap();
    assert!(layouts_equal(
        props.layout.as_ref().unwrap(),
        &Layout::trivial(5)
    ));
}

#[test]
fn noise_injection_recurses_into_bodies() {
    let mut c = Circuit::with_size("ff", 1, 1);
    c.dag_mut()
        .apply(Instruction::if_else(bit(0), vec![x(0)], vec![]).unwrap())
        .unwrap();
    let mut profile = NoiseProfile::new();
    profile.gate_errors.insert("x".into(), 0.01);
    let mut props = PropertySet::new();
    props.insert(profile);
    let mut dag = c.dag().clone();
    NoiseInjectionPass::new().run(&mut dag, &mut props).unwrap();
    let body = block_body(&dag);
    assert_eq!(body.len(), 2, "{body:?}");
    assert!(body[1].is_noise_channel());
    assert_eq!(top_ops(&dag).len(), 1, "noise stays inside the body");
}

#[test]
fn neutral_atom_routing_rejects_control_flow() {
    let mut c = Circuit::with_size("ff", 2, 1);
    c.dag_mut()
        .apply(Instruction::if_else(bit(0), vec![cx(0, 1)], vec![]).unwrap())
        .unwrap();
    let mut props = PropertySet::new();
    props.coupling_map = Some(CouplingMap::linear(2));
    props.layout = Some(Layout::trivial(2));
    let mut dag = c.dag().clone();
    let err = NeutralAtomRouting::new(2)
        .run(&mut dag, &mut props)
        .unwrap_err();
    assert!(err.to_string().contains("control flow"), "{err}");
}

// ---------------------------------------------------------------------------
// VerifyCompilation: branch projection
// ---------------------------------------------------------------------------

fn compiled_with_snapshot(c: &Circuit, cmap: &CouplingMap) -> (CircuitDag, PropertySet) {
    compile(c, cmap, Some(BasisGates::ibm()), 2).unwrap()
}

fn verify_circuit() -> Circuit {
    let mut c = Circuit::with_size("ff", 4, 2);
    c.h(QubitId(0)).unwrap();
    c.measure(QubitId(0), ClbitId(0)).unwrap();
    c.dag_mut()
        .apply(
            Instruction::if_else(
                bit(0),
                vec![cx(1, 3), x(2)],
                vec![Instruction::single_qubit_gate(StandardGate::H, QubitId(3))],
            )
            .unwrap(),
        )
        .unwrap();
    c.dag_mut()
        .apply(
            Instruction::if_else(
                Condition::bit(ClbitId(1), false),
                vec![rz(0.7, 3), cx(3, 0)],
                vec![],
            )
            .unwrap(),
        )
        .unwrap();
    c
}

fn rebuild_with(dag: &CircuitDag, f: impl Fn(&IfElse) -> IfElse) -> CircuitDag {
    let mut out = CircuitDag::new();
    let mut qs: Vec<_> = dag.qubits().collect();
    qs.sort_unstable();
    for q in qs {
        out.add_qubit(q);
    }
    let mut cs: Vec<_> = dag.clbits().collect();
    cs.sort_unstable();
    for c in cs {
        out.add_clbit(c);
    }
    let mut first = true;
    for inst in top_ops(dag) {
        if first {
            if let Some(b) = inst.as_if_else() {
                first = false;
                out.apply(Instruction::from_if_else(f(b)).unwrap()).unwrap();
                continue;
            }
        }
        out.apply(inst).unwrap();
    }
    out
}

#[test]
fn verify_compilation_accepts_correct_and_catches_broken_bodies() {
    let c = verify_circuit();
    let cmap = CouplingMap::linear(5);
    let (dag, mut props) = compiled_with_snapshot(&c, &cmap);
    let verify = VerifyCompilation::snapshot(c.dag());
    let mut ok = dag.clone();
    verify.run(&mut ok, &mut props).unwrap();

    // Drop a gate from one body.
    let mut dropped = rebuild_with(&dag, |b| {
        let mut b = b.clone();
        b.true_body.pop();
        b
    });
    assert!(
        verify.run(&mut dropped, &mut props).is_err(),
        "dropped gate not caught"
    );

    // Swap the bodies.
    let mut swapped = rebuild_with(&dag, |b| {
        IfElse::new(
            b.condition.clone(),
            b.false_body.clone(),
            b.true_body.clone(),
        )
    });
    assert!(
        verify.run(&mut swapped, &mut props).is_err(),
        "swapped bodies not caught"
    );

    // Change the condition.
    let mut recond = rebuild_with(&dag, |b| {
        IfElse::new(
            Condition::bit(ClbitId(1), true),
            b.true_body.clone(),
            b.false_body.clone(),
        )
    });
    assert!(
        verify.run(&mut recond, &mut props).is_err(),
        "changed condition not caught"
    );
}

#[test]
fn verify_compilation_passes_on_random_feed_forward_compiles() {
    let mut runs = 0;
    for (tname, cmap) in [("linear6", CouplingMap::linear(6)), ("grid3x3", grid(3, 3))] {
        for level in 0..=3u8 {
            for seed in 0..6 {
                let mut rng = Rng(seed * 7 + u64::from(level) + tname.len() as u64);
                let n = 3 + rng.below(3);
                let opts = GenOpts {
                    n,
                    num_clbits: 3,
                    ops: 14,
                    barrier_pct: 4,
                    measure_pct: 12,
                    reset_pct: 3,
                    max_nonunitary: 6,
                };
                let circuit = random_ff_circuit(&mut rng, opts, 30, 2);
                let (mut dag, mut props) =
                    compile(&circuit, &cmap, Some(BasisGates::ibm()), level).unwrap();
                VerifyCompilation::snapshot(circuit.dag())
                    .run(&mut dag, &mut props)
                    .unwrap_or_else(|e| panic!("{tname}/o{level}/seed{seed}: {e}"));
                runs += 1;
            }
        }
    }
    assert_eq!(runs, 48);
}

#[test]
fn heavy_hex_and_garnet_constructors_are_connected() {
    // Sanity for the topologies used above.
    for cmap in [heavy_hex_27(), garnet_20()] {
        let n = cmap.num_qubits();
        for q in 1..n {
            assert!(cmap.distance(0, q).is_some());
        }
    }
}
