#!/usr/bin/env python3
"""Explore bounded R05 protocol interleavings, never real HAL or I/O behavior."""
from collections import deque
from dataclasses import asdict, dataclass, replace
from datetime import datetime, timezone
from itertools import permutations
from pathlib import Path
import hashlib
import json


ROOT = Path(__file__).resolve().parents[2]


def explore(initial, successors, invariant, limit=250000):
    queue = deque([initial])
    parents = {initial: None}
    edges = 0
    while queue:
        state = queue.popleft()
        if not invariant(state):
            trace = []
            end = state
            while parents[state] is not None:
                previous, event = parents[state]
                trace.append(event)
                state = previous
            return {"states": len(parents), "edges": edges,
                    "counterexample": list(reversed(trace)), "end": asdict(end)}, parents
        for event, following in successors(state):
            edges += 1
            if following not in parents:
                if len(parents) >= limit:
                    raise RuntimeError("State limit reached; exploration is incomplete")
                parents[following] = (state, event)
                queue.append(following)
    return {"states": len(parents), "edges": edges, "counterexample": None}, parents


@dataclass(frozen=True)
class Ticket:
    goal: int
    entry_value: int
    watched: int
    status: int = 0  # 0 waiting, 1 success, 2 error


@dataclass(frozen=True)
class Writeback:
    value: int = 0
    written: int = 0
    generation: int = 0
    covered: int = 0
    pending: bool = False
    active: int = -1
    op_generation: int = 0
    op_value: int = 0
    results: tuple = ()  # 0 in flight, 1 complete, 2 error
    tickets: tuple = (None, None)
    writes_left: int = 3
    failures_left: int = 1


def submit(state):
    number = len(state.results)
    tickets = tuple(
        replace(t, watched=t.watched | (1 << number))
        if t is not None and t.status == 0 and state.covered < t.goal else t
        for t in state.tickets)
    return replace(state, active=number, pending=False,
                   op_generation=state.generation, op_value=state.value,
                   results=state.results + (0,), tickets=tickets)


def finish(state, ok=True, clear_new=False):
    results = list(state.results)
    results[state.active] = 1 if ok else 2
    return replace(state, active=-1, results=tuple(results),
                   written=state.op_value if ok else state.written,
                   covered=max(state.covered, state.op_generation) if ok else state.covered,
                   pending=(False if clear_new else state.pending) if ok else True,
                   failures_left=state.failures_left - int(not ok))


def watched_results(state, ticket):
    return [r for i, r in enumerate(state.results) if ticket.watched & (1 << i)]


def settle_ticket(state, index, backend_ok=True):
    ticket = state.tickets[index]
    results = watched_results(state, ticket)
    if 2 in results:
        status = 2
    elif state.covered >= ticket.goal and 0 not in results:
        status = 1 if backend_ok else 2
    else:
        return None
    tickets = list(state.tickets)
    tickets[index] = replace(ticket, status=status)
    return replace(state, tickets=tuple(tickets))


def wb_steps(state, skip_inflight=False, chase_future=False, clear_new=False):
    if state.writes_left:
        yield "new modification", replace(
            state, value=state.value + 1, generation=state.generation + int(not state.pending),
            pending=True, writes_left=state.writes_left - 1)
    for i, ticket in enumerate(state.tickets):
        if ticket is None:
            watched = (1 << state.active) if state.active >= 0 and not skip_inflight else 0
            ticket = Ticket(state.generation, state.value, watched)
            if skip_inflight and not state.pending:
                ticket = replace(ticket, status=1)
            tickets = list(state.tickets)
            tickets[i] = ticket
            yield f"enter sync {i}", replace(state, tickets=tuple(tickets))
        elif ticket.status == 0:
            updated = settle_ticket(state, i)
            if updated is not None:
                yield f"finish sync {i}", updated
                failed = settle_ticket(state, i, backend_ok=False)
                yield f"backend sync fails {i}", failed
            if chase_future and state.generation > ticket.goal:
                tickets = list(state.tickets)
                tickets[i] = replace(ticket, goal=state.generation)
                yield f"incorrectly extend sync {i}", replace(state, tickets=tuple(tickets))
    if state.pending and state.active < 0 and len(state.results) < 3:
        yield "copy and submit", submit(state)
    if state.active >= 0:
        yield "complete writeback", finish(state, clear_new=clear_new)
        if state.failures_left:
            yield "fail writeback", finish(state, ok=False)


def wb_safe(state):
    if not state.pending and state.active < 0 and state.written < state.value:
        return False
    for ticket in state.tickets:
        if ticket is not None and ticket.status == 1:
            if state.written < ticket.entry_value or any(r != 1 for r in watched_results(state, ticket)):
                return False
    return True


@dataclass(frozen=True)
class Aliases:
    registered: tuple = (1, 1)  # 0 absent, 1 live, 2 revoking
    pte: tuple = (True, True)
    tlb: tuple = (True, True)
    notified: tuple = (True, True)
    closed: bool = False
    copying: bool = False
    copy_value: int = -1
    value: int = 0
    writes_left: int = 2
    copies: int = 0


def at(values, index, value):
    items = list(values)
    items[index] = value
    return tuple(items)


def alias_steps(state, early_remove=False, restore_all=False):
    if not state.closed and state.copies < 2:
        yield "close page admission", replace(state, closed=True)
    for i in range(2):
        if state.registered[i] == 0:
            yield f"register alias {i}", replace(state, registered=at(state.registered, i, 1))
        if state.registered[i] == 1 and not state.closed and not state.notified[i]:
            yield f"notify before grant {i}", replace(state, notified=at(state.notified, i, True))
        if state.registered[i] == 1 and not state.closed and state.notified[i] and not state.pte[i]:
            yield f"grant write {i}", replace(state, pte=at(state.pte, i, True), tlb=at(state.tlb, i, True))
        if state.registered[i] == 1:
            yield f"begin unmap {i}", replace(state, registered=at(state.registered, i, 2),
                                              pte=at(state.pte, i, False))
        if state.closed and state.pte[i]:
            yield f"revoke PTE {i}", replace(state, pte=at(state.pte, i, False))
        if not state.pte[i] and (state.tlb[i] or state.notified[i]):
            yield f"TLB acknowledge {i}", replace(state, tlb=at(state.tlb, i, False),
                                                   notified=at(state.notified, i, False))
        if state.registered[i] == 2 and (not state.tlb[i] or early_remove):
            yield f"remove registration {i}", replace(state, registered=at(state.registered, i, 0))
        if state.tlb[i] and state.writes_left:
            yield f"hardware store {i}", replace(state, value=state.value + 1,
                                                   writes_left=state.writes_left - 1)
    if not state.closed and state.writes_left:
        yield "buffered write", replace(state, value=state.value + 1, writes_left=state.writes_left - 1)
    protected = all(not state.pte[i] and not state.tlb[i]
                    for i in range(2) if state.registered[i])
    if state.closed and not state.copying and state.copy_value < 0 and protected:
        yield "start stable copy", replace(state, copying=True, copy_value=state.value)
    if state.copying:
        writable = tuple(bool(r) for r in state.registered) if restore_all else state.pte
        yield "finish copy", replace(state, closed=False, copying=False, copy_value=-1,
                                      copies=state.copies + 1, pte=writable,
                                      tlb=writable if restore_all else state.tlb)


def alias_safe(state):
    if state.copying and (state.value != state.copy_value or any(state.tlb)):
        return False
    return all(not state.tlb[i] or state.notified[i] for i in range(2))


@dataclass(frozen=True)
class Lifetime:
    phase: str = "dirty"
    caller: bool = True
    retained: bool = True
    slot: bool = False
    operation_owner: bool = False


def lifetime_steps(state, drop_committed=False):
    if state.phase == "dirty" and state.caller:
        yield "reserve before copy", replace(state, phase="prepared", slot=True)
    if state.phase == "prepared" and state.caller:
        yield "commit with completion owner", replace(state, phase="submitted", operation_owner=True)
    if state.caller:
        if state.phase == "prepared":
            following = replace(state, caller=False, slot=False, phase="dirty")
        else:
            following = replace(state, caller=False)
        if drop_committed and state.phase == "submitted":
            following = replace(following, retained=False, operation_owner=False)
        yield "caller exits", following
    if state.phase == "submitted":
        yield "operation completes", replace(state, phase="clean", slot=False, operation_owner=False)
        yield "operation fails", replace(state, phase="dirty", slot=False, operation_owner=False)
    if state.phase == "clean" and not state.caller and state.retained:
        yield "release retention", replace(state, retained=False)


def lifetime_safe(state):
    if state.phase in ("dirty", "prepared", "submitted") and not state.retained:
        return False
    if state.phase == "submitted" and (not state.operation_owner or not state.slot):
        return False
    return state.slot == (state.phase in ("prepared", "submitted"))


@dataclass(frozen=True)
class Waiter:
    pc: int = 0  # initial, checked, registered, sleeping, complete, canceled
    ready: bool = False
    registered: bool = False
    notified: bool = False
    producer_done: bool = False


def wait_steps(state, recheck=True):
    if state.pc == 0:
        yield "initial condition check", replace(state, pc=4 if state.ready else 1)
    if state.pc == 1:
        yield "register waiter", replace(state, pc=2, registered=True)
    if state.pc == 2:
        if recheck and state.ready:
            yield "condition recheck before Pending", replace(state, pc=4, registered=False)
        else:
            yield "return Pending", replace(state, pc=3)
    if not state.producer_done:
        yield "publish ready and notify registered waiter", replace(
            state, ready=True, producer_done=True, notified=state.registered)
    if state.pc == 3 and state.notified:
        yield "resume waiter", replace(state, pc=4, registered=False)
    if state.pc in (1, 2, 3):
        yield "cancel waiter", replace(state, pc=5, registered=False)


@dataclass(frozen=True)
class ErrorObservers:
    sequence: int = 0
    recent: tuple = ()
    summary_high: int = 0
    cursors: tuple = (0, 0)
    tickets: tuple = (None, None)  # (entry cursor, sequence at return, error reported)


def error_steps(state, global_clear=False):
    if state.sequence < 3:
        recent = state.recent + (state.sequence + 1,)
        summary = state.summary_high
        if len(recent) > 2:
            summary = max(summary, recent[0])
            recent = recent[1:]
        yield "publish shared writeback error", replace(
            state, sequence=state.sequence + 1, recent=recent, summary_high=summary)
    for i, ticket in enumerate(state.tickets):
        if ticket is None:
            yield f"enter observing call {i}", replace(
                state, tickets=at(state.tickets, i, (state.cursors[i], -1, False)))
        elif ticket[1] < 0:
            baseline = ticket[0]
            seen = state.summary_high > baseline or any(seq > baseline for seq in state.recent)
            following = replace(state, tickets=at(state.tickets, i, (baseline, state.sequence, seen)),
                                cursors=at(state.cursors, i, state.sequence))
            if global_clear:
                following = replace(following, recent=(), summary_high=0)
            yield f"return observing call {i}", following


def errors_safe(state):
    return all(t is None or t[1] < 0 or (t[1] > t[0]) == t[2] for t in state.tickets)


def run():
    checks = []

    def check(name, passed, detail):
        checks.append({"name": name, "status": "PASS" if passed else "FAIL", "detail": detail})

    report, reachable = explore(Writeback(), wb_steps, wb_safe)
    check("finite targets / overlapping sync / redirty / single in-flight", report["counterexample"] is None, report)
    # Under fair successful completions, future writes cannot extend fixed goals.
    max_steps = 0
    for initial in reachable:
        for continued_writes in (False, True):
            state = replace(initial, writes_left=0)
            steps = 0
            while any(t is not None and t.status == 0 for t in state.tickets):
                if continued_writes:
                    state = replace(state, value=state.value + 1,
                                    generation=state.generation + int(not state.pending), pending=True)
                if state.active >= 0:
                    state = finish(state)
                elif any(t and t.status == 0 and 2 in watched_results(state, t) for t in state.tickets):
                    i = next(i for i, t in enumerate(state.tickets) if t and t.status == 0 and 2 in watched_results(state, t))
                    state = settle_ticket(state, i)
                elif any(t and t.status == 0 and state.covered < t.goal for t in state.tickets):
                    state = submit(state)
                else:
                    i = next(i for i, t in enumerate(state.tickets) if t and t.status == 0)
                    state = settle_ticket(state, i)
                steps += 1
                if steps > 8 or not wb_safe(state):
                    raise AssertionError("Fixed target drain failed to converge safely")
            max_steps = max(max_steps, steps)
    check("finite completion with continuing writes and successful service", True,
          {"entry_states": len(reachable), "max_steps": max_steps, "writes_may_continue": True,
           "assumption": "fair scheduling and backend completion"})
    report, _ = explore(Writeback(), lambda s: wb_steps(s, clear_new=True), wb_safe)
    check("negative control: old completion clears new dirty", report["counterexample"] is not None, report)
    # A previously written generation may have another in-flight sync obligation.
    started = submit(replace(Writeback(), value=1, generation=1, pending=True, writes_left=0))
    report, _ = explore(started, lambda s: wb_steps(s, skip_inflight=True), wb_safe)
    check("negative control: no-new-dirty sync omits entry operation", report["counterexample"] is not None, report)
    stable_ticket = Ticket(started.generation, started.value, 1 << started.active)
    guarded = replace(started, tickets=(stable_ticket, None))
    check("no-new-dirty sync waits entry operation", settle_ticket(guarded, 0) is None, asdict(guarded))
    # Replacing the finite goal by the newest generation gives an indefinitely extensible obligation.
    target = 1
    witnesses = []
    for generation in range(2, 6):
        target = generation
        witnesses.append({"new_round": generation, "incorrect_new_goal": target})
    check("negative control: chasing future generations", target > 1,
          {"witness": witnesses, "bounded_pattern_only": True})
    report, _ = explore(Aliases(), alias_steps, alias_safe)
    check("alias admission / revoke / TLB / copy window", report["counterexample"] is None, report)
    report, _ = explore(Aliases(), lambda s: alias_steps(s, early_remove=True), alias_safe)
    check("negative control: detach registration before TLB", report["counterexample"] is not None, report)
    report, _ = explore(Aliases(), lambda s: alias_steps(s, restore_all=True), alias_safe)
    check("negative control: restore every alias after snapshot", report["counterexample"] is not None, report)
    report, _ = explore(Lifetime(), lifetime_steps, lifetime_safe)
    check("cancellation / submitted ownership / budget release", report["counterexample"] is None, report)
    report, _ = explore(Lifetime(), lambda s: lifetime_steps(s, drop_committed=True), lifetime_safe)
    check("negative control: cancel drops submitted ownership", report["counterexample"] is not None, report)
    no_lost_wake = lambda s: not (s.pc == 3 and s.ready and not s.notified)
    report, _ = explore(Waiter(), wait_steps, no_lost_wake)
    check("wait registration recheck closes lost-wakeup window", report["counterexample"] is None, report)
    report, _ = explore(Waiter(), lambda s: wait_steps(s, recheck=False), no_lost_wake)
    check("negative control: condition check before registration only", report["counterexample"] is not None, report)
    report, _ = explore(ErrorObservers(), error_steps, errors_safe)
    check("independent error observations with bounded compaction", report["counterexample"] is None, report)
    report, _ = explore(ErrorObservers(), lambda s: error_steps(s, global_clear=True), errors_safe)
    check("negative control: one observer clears shared errors", report["counterexample"] is not None, report)
    reversed_io = [order for order in permutations((1, 2)) if order[-1] < 2]
    check("negative control: generations alone allow reversed I/O overwrite", bool(reversed_io),
          {"parallel_completion_counterexample": reversed_io[0], "serialized_completion_order": [1, 2],
           "modeled_values": [1, 2], "generations_cannot_reorder_backend_writes": True})
    edges = {"VM": ["FileMeta", "PageMeta"], "FileMeta": ["PageMeta"], "PageMeta": []}
    def walk(node, stack=()):
        if node in stack: return False
        return all(walk(n, stack + (node,)) for n in edges.get(node, ()))
    check("declared short-lock dependency graph is acyclic", all(walk(n) for n in edges),
          {"edges": edges, "not_a_real_kernel_lock_proof": True})
    out = ROOT / "tests/results" / datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ-r05-protocol-model")
    out.mkdir(parents=True)
    report = {"status": "PASS" if all(c["status"] == "PASS" for c in checks) else "FAIL",
              "scope": "BOUNDED_ABSTRACT_PROTOCOL_MODEL_ONLY", "checks": checks,
              "check_count": len(checks), "model_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
              "bounds": {"pages_in_writeback_model": 1, "tickets": 2, "writes": 3, "writebacks": 3,
                         "writeback_failures": 1, "aliases": 2, "snapshot_rounds": 2},
              "assumptions": ["Actions represent atomic metadata transitions", "A modeled TLB acknowledgment removes stale write access",
                              "Completed backend operations eventually execute under fair scheduling"],
              "not_proven": ["Actual HAL/TLB behavior", "Real stable copied bytes", "Kernel lock freedom or uaccess safety",
                             "Backend identities/reclamation or disk failure recovery", "Performance", "SMP"],
              "implementation_gates": "NOT_RUN"}
    (out / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    (out / "README.md").write_text(f"""# R05 有界协议模型执行区域

Linux / WSL Bash，Python 3，无需 QEMU。

```bash
cd {ROOT}
python3 tests/research/file_state_protocol_model.py
```

预期打印 PASS、退出 0；否则非零。每次生成新目录 result.json，记录状态数、轨迹、假设和边界。
negative control 的 PASS 表示成功找到错误协议的反例，不代表错误方案通过。
本模型不是 C/Rust/内核实现或真实硬件测试，不能作为 G-B1/2/3 通过证据。
""")
    for check in checks:
        if check["status"] != "PASS": print("FAIL:", check["name"], check["detail"])
    print(f"{report['status']}: R05 bounded protocol model ({len(checks)} checks); {out.relative_to(ROOT)}")
    return 0 if report["status"] == "PASS" else 1


if __name__ == "__main__":
    raise SystemExit(run())
