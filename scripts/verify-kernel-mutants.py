#!/usr/bin/env python3
"""Breaks the kernel in one place at a time. The proof has to fail each time."""
import os
import pathlib
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

ROOT = pathlib.Path(__file__).resolve().parent.parent
KERNEL = (ROOT / "crates/ferrimock-verify/src/kernel.rs").read_text()

# What to look for, and what to put there. Only the first match is changed.
MISTAKES = [
    ('table.start >= states ||', 'false ||'),
    ('table.next.len() != cells', 'false'),
    ('if table.next[i] >= states {', 'if table.next[i] > states {'),
    ('as usize >= table.classes {', 'as usize > table.classes {'),
    ('while b < 256 {', 'while b < 255 {'),
    ('while byte < 256 {', 'while byte < 255 {'),
    ('&& c.class_of[byte] == c.class_of[like]', ''),
    ('&& b.class_of[byte] == b.class_of[like]', ''),
    ('            kinds.push(byte as u8);', ''),
    ('|| !set[table.start] {', '{'),
    ('if table.accept[state] {', 'if false {'),
    ('if !set[step(table, state, kinds[k])] {', 'if false {'),
    ('        Combine::OnlySecond => !a && b,', '        Combine::OnlySecond => b,'),
    ('first.0 != a.start ||', 'false ||'),
    ('|| first.1 != b.start {', '{'),
    ('if pairs[at].0 >= a.accept.len() ||', 'if'),
    ('if whole.accept[s] != combine(how, a.accept[in_a], b.accept[in_b]) {', 'if false {'),
    ('if to.0 != step(a, in_a, kinds[k]) ||', 'if'),
    ('|| to.1 != step(b, in_b, kinds[k]) {', '{'),
    ('if image[large.start] != small.start {', 'if false {'),
    ('if large.accept[s] != small.accept[to] {', 'if false {'),
    ('if image[step(large, s, kinds[k])] != step(small, to, kinds[k]) {', 'if false {'),
    ('if !known(first) {', 'if false {'),
    ('        if state >= table.accept.len() {', '        if false {'),
    ('if bad(states[i]) {', 'if false {'),
    ('if !known(&out[j]) {', 'if false {'),
    ('let out = next(states[i])?;', 'let Some(out) = next(states[i]) else { i += 1; continue; };'),
    ('state * table.classes + class', 'state * table.classes'),
    ('if free[k] >= states {', 'if false {'),
    ('if moves[k].1 >= states {', 'if false {'),
    ('graph.start >= states ||', 'false ||'),
    ('        order.push(q);', '        order.push(q); order.push(q);'),
    ('        marks[q] = true;', '        '),
    ('    while i < order.len() {', '    while i + 1 < order.len() {'),
    ('            visit(free[k], marks, &mut order);', '            '),
    ('        if !marks[set[k]] {', '        if false {'),
    ('        if marks[order[k]] {', '        if false {'),
    ('            if class < classes {', '            if false {'),
    ('                out[class].push(to);', '                out[class].push(q);'),
    ('            if set[k] >= states {', '            if false {'),
    ('    if !is_closure_of(graph, &first, &sets[table.start], &mut marks) {', '    if false {'),
    ('        if table.accept[s] != holds(&sets[s], graph.accept) {', '        if false {'),
    ('            if !is_closure_of(graph, &moves[c], &sets[to], &mut marks) {', '            if false {'),
]


def problem(mistake: tuple[str, str]) -> str | None:
    wanted, instead = mistake
    if wanted not in KERNEL:
        return f"not found: {wanted}"
    with tempfile.TemporaryDirectory() as folder:
        broken = pathlib.Path(folder) / "kernel.rs"
        broken.write_text(KERNEL.replace(wanted, instead, 1))
        run = subprocess.run(
            [ROOT / "scripts/verify-kernel.sh"],
            env={**os.environ, "KERNEL": str(broken)},
            capture_output=True,
            text=True,
        )
    # A mistake that does not compile says nothing about the proof.
    if re.search(r"verification results:: \d+ verified, [1-9]", run.stdout + run.stderr):
        return None
    return f"not noticed by the proof: {wanted} -> {instead}"


with ThreadPoolExecutor(max(2, (os.cpu_count() or 4) // 2)) as pool:
    problems = [p for p in pool.map(problem, MISTAKES) if p]
print(*problems, sep="\n", end="\n" if problems else "")
print(f"{len(MISTAKES)} mistakes, {len(problems)} not noticed")
sys.exit(bool(problems))
