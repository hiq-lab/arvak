//! Shared helpers for the correctness harness: random circuit generation,
//! reference topologies, and compile-and-check routines whose oracle is the
//! independent reference simulator in [`refsim`].
#![allow(dead_code)]

pub mod refsim;

use std::collections::BTreeMap;

use arvak_compile::property::{BasisGates, CouplingMap, Layout};
use arvak_compile::{PassManagerBuilder, PropertySet};
use arvak_ir::{
    Circuit, CircuitDag, ClbitId, GateKind, Instruction, InstructionKind, ParameterExpression,
    QubitId, StandardGate,
};
use num_complex::Complex64 as C;
use refsim::{QubitMap, Rng};

/// Multiplier for seeded loop counts (`ARVAK_HARNESS_SCALE`, default 1).
/// Nightly / local bug hunts run with e.g. 20.
pub fn scale() -> u64 {
    std::env::var("ARVAK_HARNESS_SCALE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
        .max(1)
}

// ---------------------------------------------------------------------------
// Topologies
// ---------------------------------------------------------------------------

pub fn ring(n: u32) -> CouplingMap {
    let mut edges: Vec<(u32, u32)> = (0..n - 1).map(|i| (i, i + 1)).collect();
    if n > 2 {
        edges.push((n - 1, 0));
    }
    CouplingMap::from_edge_list(n, &edges)
}

pub fn grid(rows: u32, cols: u32) -> CouplingMap {
    let mut edges = Vec::new();
    for r in 0..rows {
        for c in 0..cols {
            let q = r * cols + c;
            if c + 1 < cols {
                edges.push((q, q + 1));
            }
            if r + 1 < rows {
                edges.push((q, q + cols));
            }
        }
    }
    CouplingMap::from_edge_list(rows * cols, &edges)
}

/// IBM Falcon 27-qubit heavy-hex lattice (ibmq_montreal / ibm_kawasaki).
pub fn heavy_hex_27() -> CouplingMap {
    const E: [(u32, u32); 28] = [
        (0, 1),
        (1, 2),
        (1, 4),
        (2, 3),
        (3, 5),
        (4, 7),
        (5, 8),
        (6, 7),
        (7, 10),
        (8, 9),
        (8, 11),
        (10, 12),
        (11, 14),
        (12, 13),
        (12, 15),
        (13, 14),
        (14, 16),
        (15, 18),
        (16, 19),
        (17, 18),
        (18, 21),
        (19, 20),
        (19, 22),
        (21, 23),
        (22, 25),
        (23, 24),
        (24, 25),
        (25, 26),
    ];
    CouplingMap::from_edge_list(27, &E)
}

/// IQM Garnet 20-qubit square lattice (QB1..QB20 -> 0..19).
pub fn garnet_20() -> CouplingMap {
    const E: [(u32, u32); 30] = [
        (1, 2),
        (1, 4),
        (2, 5),
        (3, 4),
        (3, 8),
        (4, 5),
        (4, 9),
        (5, 6),
        (5, 10),
        (6, 7),
        (6, 11),
        (7, 12),
        (8, 9),
        (8, 13),
        (9, 10),
        (9, 14),
        (10, 11),
        (10, 15),
        (11, 12),
        (11, 16),
        (12, 17),
        (13, 14),
        (14, 15),
        (14, 18),
        (15, 16),
        (15, 19),
        (16, 17),
        (16, 20),
        (18, 19),
        (19, 20),
    ];
    let edges: Vec<(u32, u32)> = E.iter().map(|&(a, b)| (a - 1, b - 1)).collect();
    CouplingMap::from_edge_list(20, &edges)
}

/// Named topologies used by the harness.
pub fn topologies() -> Vec<(&'static str, CouplingMap)> {
    vec![
        ("linear8", CouplingMap::linear(8)),
        ("ring8", ring(8)),
        ("grid3x3", grid(3, 3)),
        ("heavyhex27", heavy_hex_27()),
        ("garnet20", garnet_20()),
    ]
}

pub type BasisCtor = fn() -> BasisGates;

pub const BASES: [(&str, BasisCtor); 6] = [
    ("ibm", BasisGates::ibm),
    ("eagle", BasisGates::eagle),
    ("heron", BasisGates::heron),
    ("iqm", BasisGates::iqm),
    ("neutral_atom", BasisGates::neutral_atom),
    ("universal", BasisGates::universal),
];

// ---------------------------------------------------------------------------
// Random circuits
// ---------------------------------------------------------------------------

/// All standard gate kinds the generator can emit.
pub const NUM_STD_GATES: usize = 33;

/// Build the `k`-th standard gate with random angles from `rng`.
pub fn std_gate(k: usize, rng: &mut Rng) -> StandardGate {
    let mut a = || ParameterExpression::constant(rng.angle());
    match k {
        0 => StandardGate::I,
        1 => StandardGate::X,
        2 => StandardGate::Y,
        3 => StandardGate::Z,
        4 => StandardGate::H,
        5 => StandardGate::S,
        6 => StandardGate::Sdg,
        7 => StandardGate::T,
        8 => StandardGate::Tdg,
        9 => StandardGate::SX,
        10 => StandardGate::SXdg,
        11 => StandardGate::Rx(a()),
        12 => StandardGate::Ry(a()),
        13 => StandardGate::Rz(a()),
        14 => StandardGate::P(a()),
        15 => StandardGate::U(a(), a(), a()),
        16 => StandardGate::PRX(a(), a()),
        17 => StandardGate::CX,
        18 => StandardGate::CY,
        19 => StandardGate::CZ,
        20 => StandardGate::CH,
        21 => StandardGate::Swap,
        22 => StandardGate::ISwap,
        23 => StandardGate::CRx(a()),
        24 => StandardGate::CRy(a()),
        25 => StandardGate::CRz(a()),
        26 => StandardGate::CP(a()),
        27 => StandardGate::RXX(a()),
        28 => StandardGate::RYY(a()),
        29 => StandardGate::RZZ(a()),
        30 => StandardGate::ECR,
        31 => StandardGate::CCX,
        32 => StandardGate::CSwap,
        _ => unreachable!(),
    }
}

/// `k` distinct random qubits out of `n`.
pub fn distinct(rng: &mut Rng, n: usize, k: usize) -> Vec<QubitId> {
    let mut pool: Vec<u32> = (0..n as u32).collect();
    let mut out = Vec::with_capacity(k);
    for _ in 0..k {
        let i = rng.below(pool.len());
        out.push(QubitId(pool.swap_remove(i)));
    }
    out
}

/// Options for the random circuit generator.
#[derive(Clone, Copy, Debug)]
pub struct GenOpts {
    pub n: usize,
    pub num_clbits: usize,
    pub ops: usize,
    /// Probability (per op, in percent) of a barrier.
    pub barrier_pct: usize,
    /// Probability (per op, in percent) of a mid-circuit measurement.
    pub measure_pct: usize,
    /// Probability (per op, in percent) of a reset.
    pub reset_pct: usize,
    /// Restrict to at most this many measure+reset ops (branching cost).
    pub max_nonunitary: usize,
}

impl GenOpts {
    pub fn unitary(n: usize, ops: usize) -> Self {
        Self {
            n,
            num_clbits: 0,
            ops,
            barrier_pct: 5,
            measure_pct: 0,
            reset_pct: 0,
            max_nonunitary: 0,
        }
    }
}

/// Random circuit over the full standard gate set.
pub fn random_circuit(rng: &mut Rng, o: GenOpts) -> Circuit {
    let mut c = Circuit::with_size("rand", o.n as u32, o.num_clbits as u32);
    let mut nonunitary = 0;
    for _ in 0..o.ops {
        let roll = rng.below(100);
        if roll < o.barrier_pct {
            let k = 1 + rng.below(o.n);
            let qs = distinct(rng, o.n, k);
            c.barrier(qs).unwrap();
            continue;
        }
        if nonunitary < o.max_nonunitary && roll < o.barrier_pct + o.measure_pct && o.num_clbits > 0
        {
            let q = QubitId(rng.below(o.n) as u32);
            let cb = ClbitId(rng.below(o.num_clbits) as u32);
            c.measure(q, cb).unwrap();
            nonunitary += 1;
            continue;
        }
        if nonunitary < o.max_nonunitary && roll < o.barrier_pct + o.measure_pct + o.reset_pct {
            let q = QubitId(rng.below(o.n) as u32);
            c.reset(q).unwrap();
            nonunitary += 1;
            continue;
        }
        let g = loop {
            let g = std_gate(rng.below(NUM_STD_GATES), rng);
            if g.num_qubits() as usize <= o.n {
                break g;
            }
        };
        let qs = distinct(rng, o.n, g.num_qubits() as usize);
        c.dag_mut().apply(Instruction::gate(g, qs)).unwrap();
    }
    c
}

// ---------------------------------------------------------------------------
// Compilation + checks
// ---------------------------------------------------------------------------

pub fn compile(
    circuit: &Circuit,
    cmap: &CouplingMap,
    basis: Option<BasisGates>,
    level: u8,
) -> Result<(CircuitDag, PropertySet), String> {
    let mut props = PropertySet::new();
    props.coupling_map = Some(cmap.clone());
    props.basis_gates = basis;
    let (pm, mut props) = PassManagerBuilder::new()
        .with_optimization_level(level)
        .with_properties(props)
        .build();
    let mut dag = circuit.dag().clone();
    pm.run(&mut dag, &mut props).map_err(|e| e.to_string())?;
    Ok((dag, props))
}

/// Instructions of `dag` in program order, with the bodies of `if`/`else`
/// blocks flattened in after each block (pre-order).
pub fn all_ops(dag: &CircuitDag) -> Vec<Instruction> {
    fn walk(ops: &[Instruction], out: &mut Vec<Instruction>) {
        for inst in ops {
            out.push(inst.clone());
            if let Some(b) = inst.as_if_else() {
                walk(&b.true_body, out);
                walk(&b.false_body, out);
            }
        }
    }
    let ops: Vec<Instruction> = dag.topological_ops().map(|(_, i)| i.clone()).collect();
    let mut out = Vec::new();
    walk(&ops, &mut out);
    out
}

/// Every multi-qubit gate acts on a coupled pair; nothing wider than 2q.
/// Recurses into `if`/`else` bodies.
pub fn assert_coupling(dag: &CircuitDag, cmap: &CouplingMap, label: &str) {
    for inst in &all_ops(dag) {
        if let InstructionKind::Gate(_) = &inst.kind {
            assert!(
                inst.qubits.len() <= 2,
                "{label}: {}-qubit gate '{}' survived routing",
                inst.qubits.len(),
                inst.name()
            );
            if inst.qubits.len() == 2 {
                assert!(
                    cmap.is_connected(inst.qubits[0].0, inst.qubits[1].0),
                    "{label}: '{}' on uncoupled ({}, {})",
                    inst.name(),
                    inst.qubits[0].0,
                    inst.qubits[1].0
                );
            }
        }
        for q in &inst.qubits {
            assert!(
                q.0 < cmap.num_qubits(),
                "{label}: physical qubit {} outside device",
                q.0
            );
        }
    }
}

pub fn assert_basis(dag: &CircuitDag, basis: &BasisGates, label: &str) {
    for inst in &all_ops(dag) {
        if let InstructionKind::Gate(g) = &inst.kind {
            assert!(
                basis.contains(g.name()),
                "{label}: non-basis gate '{}'",
                g.name()
            );
        }
    }
}

fn layouts(props: &PropertySet, n: usize) -> (Layout, Layout) {
    match (&props.initial_layout, &props.layout) {
        (Some(i), Some(f)) => (i.clone(), f.clone()),
        (None, None) => (Layout::trivial(n as u32), Layout::trivial(n as u32)),
        other => panic!("inconsistent layouts: {other:?}"),
    }
}

fn phys(layout: &Layout, v: usize) -> u32 {
    layout
        .get_physical(QubitId(v as u32))
        .unwrap_or_else(|| panic!("layout has no entry for virtual qubit {v}"))
}

/// Embed a virtual statevector into the compact physical space.
fn embed(psi: &[C], n: usize, layout: &Layout, map: &QubitMap, k: usize) -> Vec<C> {
    let mut out = vec![refsim::ZERO; 1 << k];
    for (vi, amp) in psi.iter().enumerate() {
        out[virt_to_compact(vi, n, layout, map)] = *amp;
    }
    out
}

fn virt_to_compact(vi: usize, n: usize, layout: &Layout, map: &QubitMap) -> usize {
    let mut pi = 0;
    for v in 0..n {
        if vi & (1 << v) != 0 {
            pi |= 1 << map[&phys(layout, v)];
        }
    }
    pi
}

/// Semantic check for measurement-free circuits: for `trials` random input
/// states, the compiled circuit (with initial/final layout permutation)
/// maps the state like the original, up to one global phase, and leaves
/// every ancilla in |0⟩. Skips (returns false) when the compact physical
/// space exceeds `max_compact` qubits.
pub fn assert_unitary_semantics(
    original: &CircuitDag,
    compiled: &CircuitDag,
    props: &PropertySet,
    rng: &mut Rng,
    trials: usize,
    max_compact: usize,
    label: &str,
) -> bool {
    let n = original.num_qubits();
    let (init, fin) = layouts(props, n);
    let image: Vec<u32> = (0..n)
        .flat_map(|v| [phys(&init, v), phys(&fin, v)])
        .collect();
    let map = refsim::compact_map(compiled, image);
    let k = map.len();
    if k > max_compact {
        return false;
    }
    let vmap = refsim::identity_map(n);
    for t in 0..trials {
        let psi = rng.state(n);
        let mut want = psi.clone();
        refsim::apply_dag(&mut want, original, &vmap, true);

        let mut got_phys = embed(&psi, n, &init, &map, k);
        refsim::apply_dag(&mut got_phys, compiled, &map, true);
        let got: Vec<C> = (0..1usize << n)
            .map(|vi| got_phys[virt_to_compact(vi, n, &fin, &map)])
            .collect();
        let kept: f64 = got.iter().map(C::norm_sqr).sum();
        assert!(
            (kept - 1.0).abs() < 1e-8,
            "{label}: trial {t}: {:.3e} of the norm leaked into ancillas / \
             wrong final layout",
            1.0 - kept
        );
        let d = refsim::phase_distance(&want, &got);
        assert!(
            d < 1e-6,
            "{label}: trial {t}: compiled circuit is NOT equivalent (dist {d:.3e})"
        );
    }
    true
}

/// Exact outcome-distribution check for circuits with measure/reset.
pub fn assert_outcome_semantics(
    original: &CircuitDag,
    compiled: &CircuitDag,
    props: &PropertySet,
    max_compact: usize,
    label: &str,
) -> bool {
    let n = original.num_qubits();
    let (init, _) = layouts(props, n);
    let image: Vec<u32> = (0..n).map(|v| phys(&init, v)).collect();
    let map = refsim::compact_map(compiled, image);
    if map.len() > max_compact {
        return false;
    }
    let want = refsim::outcome_distribution(original, &refsim::identity_map(n), n);
    let got = refsim::outcome_distribution(compiled, &map, map.len());
    let d = refsim::tvd(&want, &got);
    assert!(
        // Euler-angle resynthesis legitimately contributes ~1e-8.
        d < 1e-6,
        "{label}: measured distribution differs (TVD {d:.3e})\nwant {want:?}\ngot  {got:?}"
    );
    true
}

/// Multiset of (op name, parameter bits, clbits) over all non-SWAP ops,
/// including the ops inside `if`/`else` bodies (blocks are keyed by their
/// condition).
pub fn op_multiset(dag: &CircuitDag) -> BTreeMap<String, usize> {
    op_multiset_of(&all_ops(dag))
}

/// [`op_multiset`] of an instruction list (blocks are NOT expanded here).
pub fn op_multiset_of(ops: &[Instruction]) -> BTreeMap<String, usize> {
    let mut m = BTreeMap::new();
    for inst in ops {
        let key = match &inst.kind {
            InstructionKind::Gate(g) => {
                if matches!(g.kind, GateKind::Standard(StandardGate::Swap)) {
                    continue;
                }
                let params: Vec<String> = match &g.kind {
                    GateKind::Standard(s) => s
                        .parameters()
                        .iter()
                        .map(|p| format!("{:x}", p.as_f64().unwrap_or(f64::NAN).to_bits()))
                        .collect(),
                    GateKind::Custom(cg) => cg.params.iter().map(|p| format!("{p:?}")).collect(),
                };
                format!("{}({})", g.name(), params.join(","))
            }
            InstructionKind::Measure => format!("measure->{:?}", inst.clbits),
            InstructionKind::Barrier => format!("barrier/{}", inst.qubits.len()),
            InstructionKind::IfElse(b) => format!("if_else<{:?}>", b.condition),
            other => format!("{other:?}"),
        };
        *m.entry(key).or_insert(0) += 1;
    }
    m
}

/// Number of ops named `name`, including those inside `if`/`else` bodies.
pub fn count_name(dag: &CircuitDag, name: &str) -> usize {
    all_ops(dag).iter().filter(|i| i.name() == name).count()
}

/// Random circuit with `if`/`else` feed-forward blocks.
///
/// Top-level ops are 1q/2q/3q gates, barriers, measurements and resets
/// (like [`random_circuit`]); with probability `if_pct` an op is a block
/// whose condition reads bits measured earlier (a random bit of either
/// polarity, or a register over a random subset of them). Bodies hold 1q/2q
/// gates on arbitrary (typically non-adjacent) qubits, measurements, resets
/// and, up to `max_depth`, nested blocks. The number of measure/reset ops
/// is capped by `opts.max_nonunitary` (branching cost of the oracle).
pub fn random_ff_circuit(rng: &mut Rng, opts: GenOpts, if_pct: usize, max_depth: usize) -> Circuit {
    let mut c = Circuit::with_size("ff", opts.n as u32, opts.num_clbits as u32);
    let mut budget = opts.max_nonunitary;
    let mut measured: Vec<u32> = Vec::new();
    for _ in 0..opts.ops {
        let roll = rng.below(100);
        let inst = if roll < if_pct && opts.num_clbits > 0 {
            ff_block(rng, &opts, &mut budget, &mut measured, 1, max_depth)
        } else {
            ff_op(rng, &opts, &mut budget, &mut measured, true)
        };
        c.dag_mut().apply(inst).unwrap();
    }
    c
}

fn ff_op(
    rng: &mut Rng,
    o: &GenOpts,
    budget: &mut usize,
    measured: &mut Vec<u32>,
    allow_3q: bool,
) -> Instruction {
    let roll = rng.below(100);
    if roll < o.barrier_pct {
        let k = 1 + rng.below(o.n);
        return Instruction::barrier(distinct(rng, o.n, k));
    }
    if *budget > 0 && o.num_clbits > 0 && roll < o.barrier_pct + o.measure_pct {
        *budget -= 1;
        let cb = rng.below(o.num_clbits) as u32;
        measured.push(cb);
        return Instruction::measure(QubitId(rng.below(o.n) as u32), ClbitId(cb));
    }
    if *budget > 0 && roll < o.barrier_pct + o.measure_pct + o.reset_pct {
        *budget -= 1;
        return Instruction::reset(QubitId(rng.below(o.n) as u32));
    }
    let g = loop {
        let g = std_gate(rng.below(NUM_STD_GATES), rng);
        let k = g.num_qubits() as usize;
        if k <= o.n && (allow_3q || k <= 2) {
            break g;
        }
    };
    let qs = distinct(rng, o.n, g.num_qubits() as usize);
    Instruction::gate(g, qs)
}

fn ff_block(
    rng: &mut Rng,
    o: &GenOpts,
    budget: &mut usize,
    measured: &mut Vec<u32>,
    depth: usize,
    max_depth: usize,
) -> Instruction {
    use arvak_ir::Condition;
    // Read bits measured so far when possible (unmeasured bits read 0).
    let pick = |rng: &mut Rng, measured: &[u32]| -> u32 {
        if !measured.is_empty() && rng.below(4) != 0 {
            measured[rng.below(measured.len())]
        } else {
            rng.below(o.num_clbits) as u32
        }
    };
    let condition = if o.num_clbits == 1 || rng.below(2) == 0 {
        Condition::bit(ClbitId(pick(rng, measured)), rng.below(2) == 0)
    } else {
        let width = 2 + rng.below(o.num_clbits - 1);
        let mut pool: Vec<u32> = (0..o.num_clbits as u32).collect();
        let bits: Vec<ClbitId> = (0..width)
            .map(|_| ClbitId(pool.swap_remove(rng.below(pool.len()))))
            .collect();
        let value = rng.next_u64() & ((1u64 << width) - 1);
        Condition::register(bits, value).unwrap()
    };
    let body = |rng: &mut Rng, budget: &mut usize, measured: &mut Vec<u32>| {
        let len = 1 + rng.below(4);
        (0..len)
            .map(|_| {
                if depth < max_depth && rng.below(100) < 15 {
                    ff_block(rng, o, budget, measured, depth + 1, max_depth)
                } else {
                    ff_op(rng, o, budget, measured, false)
                }
            })
            .collect::<Vec<_>>()
    };
    let t = body(rng, budget, measured);
    let f = if rng.below(2) == 0 {
        vec![]
    } else {
        body(rng, budget, measured)
    };
    Instruction::if_else(condition, t, f).unwrap()
}
