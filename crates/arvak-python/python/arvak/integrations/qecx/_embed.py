"""SWAP-free placement of circuits on a coupling map, with routing as fallback.

A circuit fits a device without SWAPs exactly when its interaction graph (one
edge per pair of qubits sharing a two-qubit gate) is a subgraph of the coupling
graph. :func:`placements` enumerates such subgraph monomorphisms with a VF2-style
backtracking search; :func:`embed` picks one (optionally the one with the lowest
calibrated error) or falls back to ``arvak.compile`` routing.
"""

from __future__ import annotations

from collections import Counter
from dataclasses import dataclass, replace
from typing import Iterator, Optional

import arvak

from ._circuits import MemoryCircuit, count_ops
from ._errors import QecxEmbeddingError, QecxError
from ._qasm import emit_qasm, map_op, parse_qasm, walk_ops

__all__ = ["EmbedResult", "placements", "embed", "coupling_edges"]

DEFAULT_MAX_STEPS = 2_000_000


def coupling_edges(coupling_map, num_qubits: Optional[int] = None) -> tuple:
    """Return ``(num_qubits, edges)`` for an ``arvak.CouplingMap`` or an edge list."""
    if isinstance(coupling_map, arvak.CouplingMap):
        return int(coupling_map.num_qubits), tuple(tuple(e) for e in coupling_map.edges())
    edges = tuple((int(a), int(b)) for a, b in coupling_map)
    nq = num_qubits if num_qubits is not None else (max((max(e) for e in edges), default=-1) + 1)
    if any(a == b or a < 0 or b < 0 or a >= nq or b >= nq for a, b in edges):
        raise QecxError("coupling map edge outside 0..num_qubits-1 or a self-loop")
    return nq, edges


def _to_cmap(nq: int, edges) -> "arvak.CouplingMap":
    return arvak.CouplingMap.from_edge_list(nq, [tuple(e) for e in edges])


def _ops_of(circuit):
    if isinstance(circuit, MemoryCircuit):
        return circuit.num_qubits, circuit.num_clbits, circuit.ops
    parsed = parse_qasm(arvak.to_qasm(circuit))
    return parsed.num_qubits, parsed.num_clbits, parsed.ops


def _interaction(nq: int, ops) -> dict:
    adj = {q: set() for q in range(nq)}
    for op in walk_ops(ops):  # gates inside feed-forward bodies need couplers too
        if op.name == "barrier" or op.is_block:
            continue
        if len(op.qubits) > 2:
            raise QecxError(f"{op.name} acts on {len(op.qubits)} qubits; decompose it before embedding")
        if len(op.qubits) == 2:
            a, b = op.qubits
            adj[a].add(b)
            adj[b].add(a)
    return adj


def _search_order(adj: dict) -> list:
    """Order pattern nodes so each one (after a component root) touches an earlier one."""
    order, seen = [], set()
    remaining = sorted(adj, key=lambda v: -len(adj[v]))
    for root in remaining:
        if root in seen:
            continue
        seen.add(root)
        order.append(root)
        frontier = set(adj[root]) - seen
        while frontier:
            nxt = max(frontier, key=lambda v: (sum(1 for u in adj[v] if u in seen), len(adj[v]), -v))
            seen.add(nxt)
            order.append(nxt)
            frontier = (frontier | set(adj[nxt])) - seen
    return order


def placements(circuit, coupling_map, *, limit: Optional[int] = None,
               max_steps: int = DEFAULT_MAX_STEPS) -> Iterator[tuple]:
    """Yield SWAP-free placements as tuples ``placement[logical] = physical``.

    Qubits without two-qubit gates are placed on the lowest free device qubits.
    The search stops after ``limit`` placements or ``max_steps`` backtracking
    steps (so a hopeless search on a large device ends in bounded time).
    """
    nq_c, _, ops = _ops_of(circuit)
    nq_d, edges = coupling_edges(coupling_map)
    if nq_c > nq_d:
        return
    pat = _interaction(nq_c, ops)
    dev = {q: set() for q in range(nq_d)}
    for a, b in edges:
        dev[a].add(b)
        dev[b].add(a)
    active = {v for v in pat if pat[v]}
    order = _search_order({v: pat[v] for v in active})
    idle = sorted(set(pat) - active)
    mapping: dict = {}
    used: set = set()
    steps = 0
    found = 0

    def candidates(v):
        mapped_nbrs = [mapping[u] for u in pat[v] if u in mapping]
        if mapped_nbrs:
            base = dev[mapped_nbrs[0]]
            pool = (p for p in base if all(p in dev[m] for m in mapped_nbrs[1:]))
        else:
            pool = iter(range(nq_d))
        need = len(pat[v])
        return sorted(p for p in pool if p not in used and len(dev[p]) >= need)

    def rec(i):
        nonlocal steps, found
        if i == len(order):
            free = [p for p in range(nq_d) if p not in used]
            full = dict(mapping)
            for v, p in zip(idle, free):
                full[v] = p
            found += 1
            yield tuple(full[v] for v in range(nq_c))
            return
        v = order[i]
        for p in candidates(v):
            steps += 1
            if steps > max_steps:
                return
            mapping[v] = p
            used.add(p)
            yield from rec(i + 1)
            del mapping[v]
            used.discard(p)
            if limit is not None and found >= limit:
                return

    yield from rec(0)


@dataclass(frozen=True)
class EmbedResult:
    """Outcome of :func:`embed`.

    Attributes:
        method: ``"embedding"`` (SWAP-free placement) or ``"routing"`` (arvak.compile).
        swap_free: True when no SWAP was inserted.
        placement: Logical -> physical qubit for an embedding, None after routing.
        swaps: Number of SWAP gates in the result.
        num_qubits, num_clbits, ops: The placed circuit on device qubits.
        memory: The placed :class:`MemoryCircuit` when the input was one.
        candidates: Placements examined when choosing by noise (0 otherwise).
        cost: Estimated summed error probability of the chosen placement (with noise).
    """

    method: str
    swap_free: bool
    placement: Optional[tuple]
    swaps: int
    num_qubits: int
    num_clbits: int
    ops: tuple
    memory: Optional[MemoryCircuit] = None
    candidates: int = 0
    cost: Optional[float] = None

    @property
    def qasm(self) -> str:
        return emit_qasm(self.num_qubits, self.num_clbits, self.ops)

    @property
    def circuit(self) -> "arvak.Circuit":
        return arvak.from_qasm(self.qasm)

    def count_ops(self) -> dict:
        return count_ops(self)


def _placement_cost(ops, placement, noise) -> float:
    total = 0.0
    for op in walk_ops(ops):  # a body may run: score it as if it always does
        if op.name == "barrier" or op.is_block:
            continue
        qs = tuple(placement[q] for q in op.qubits)
        total += noise.op_error(op.name, qs)
    return total


def _route(circuit, nq_d, edges, optimization_level, basis_gates):
    nq_c, nc_c, ops = _ops_of(circuit)
    src = emit_qasm(nq_c, nc_c, ops)
    compiled = arvak.compile(arvak.from_qasm(src), coupling_map=_to_cmap(nq_d, edges),
                             basis_gates=basis_gates or arvak.BasisGates.universal(),
                             optimization_level=optimization_level)
    out = parse_qasm(arvak.to_qasm(compiled))
    before = Counter(o.name for o in walk_ops(ops))
    after = Counter(o.name for o in walk_ops(out.ops))
    for kind in ("measure", "reset", "if_else"):
        if after[kind] != before[kind]:
            raise QecxError(
                f"routing changed the number of '{kind}' operations ({before[kind]} -> {after[kind]}); "
                "see hiq-lab/arvak#59. Refusing to return a wrong circuit."
            )
    edge_set = {frozenset(e) for e in edges}
    for op in walk_ops(out.ops):
        if op.is_block or op.name == "barrier":
            continue
        if len(op.qubits) == 2 and frozenset(op.qubits) not in edge_set:
            raise QecxError(f"routed circuit has {op.name} on non-coupled qubits {op.qubits}")
    return out


def embed(circuit, coupling_map, *, noise=None, max_candidates: int = 64,
          fallback: str = "route", optimization_level: int = 0, basis_gates=None,
          max_steps: int = DEFAULT_MAX_STEPS) -> EmbedResult:
    """Place a circuit on a device, SWAP-free when possible.

    Args:
        circuit: A :class:`MemoryCircuit` or an ``arvak.Circuit``.
        coupling_map: ``arvak.CouplingMap`` or a list of ``(a, b)`` edges.
        noise: Optional :class:`NoiseModel`; when given, up to ``max_candidates``
            placements are scored by summed gate/readout error and the cheapest wins.
        max_candidates: Placements to score with ``noise``.
        fallback: ``"route"`` compiles with ``arvak.compile`` when no SWAP-free
            placement exists; ``"error"`` raises :class:`QecxEmbeddingError`.
        optimization_level, basis_gates: Passed to ``arvak.compile`` when routing
            (default: level 0, universal basis, so the result stays Clifford-readable).
        max_steps: Backtracking budget of the placement search.

    The routed result is checked: measure/reset counts must be unchanged and every
    two-qubit gate must sit on a coupler, else :class:`QecxError` is raised.
    """
    if fallback not in ("route", "error"):
        raise QecxError("fallback must be 'route' or 'error'")
    nq_d, edges = coupling_edges(coupling_map)
    nq_c, nc_c, ops = _ops_of(circuit)
    if nq_c > nq_d:
        raise QecxEmbeddingError(f"circuit needs {nq_c} qubits, device has {nq_d}")
    limit = max(1, max_candidates) if noise is not None else 1
    found = list(placements(circuit, coupling_map, limit=limit, max_steps=max_steps))
    if found:
        cost = None
        if noise is not None:
            scored = [(_placement_cost(ops, p, noise), p) for p in found]
            cost, best = min(scored, key=lambda t: (t[0], t[1]))
        else:
            best = found[0]
        memory = circuit.remap(best, nq_d) if isinstance(circuit, MemoryCircuit) else None
        placed_ops = memory.ops if memory is not None else tuple(
            map_op(op, best) for op in ops)
        return EmbedResult(method="embedding", swap_free=True, placement=tuple(best), swaps=0,
                           num_qubits=nq_d, num_clbits=nc_c, ops=placed_ops, memory=memory,
                           candidates=len(found) if noise is not None else 0, cost=cost)
    if fallback == "error":
        raise QecxEmbeddingError("no SWAP-free placement of the circuit on this coupling map")
    out = _route(circuit, nq_d, edges, optimization_level, basis_gates)
    memory = None
    if isinstance(circuit, MemoryCircuit):
        memory = replace(circuit, num_qubits=out.num_qubits, ops=out.ops, data_qubits=None,
                         ancilla_qubits=None, placement=None, routed=True)
    swaps = sum(1 for op in walk_ops(out.ops) if op.name == "swap")
    return EmbedResult(method="routing", swap_free=swaps == 0, placement=None, swaps=swaps,
                       num_qubits=out.num_qubits, num_clbits=out.num_clbits, ops=out.ops,
                       memory=memory)

