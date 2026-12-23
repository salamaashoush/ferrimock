//! The checks behind every proof, themselves proved.
//!
//! What builds an automaton or searches a state machine is large and may be
//! wrong. It hands its result to one of these functions, and nothing is
//! reported as proved unless the function agrees.
//!
//! The lines that start with `//@` are for [Verus](https://github.com/verus-lang/verus),
//! which proves for inputs of any size that each function returns only what its
//! `ensures` says. `scripts/verify-kernel.sh` uncomments them and runs it, so the
//! code that is proved is the code below.

// Verus proves that every index here is in bounds, and that the bytes listed are
// the ones meant, which leaves nothing to cut off.
#![allow(clippy::indexing_slicing, clippy::cast_possible_truncation)]

//@ use vstd::prelude::*;

/// A total automaton over bytes, as a table.
//@ #[verus_verify]
#[derive(Clone, Copy)]
pub struct Table<'a> {
    /// Number of columns.
    pub classes: usize,
    /// The column of each byte.
    pub class_of: &'a [u8; 256],
    pub start: usize,
    pub accept: &'a [bool],
    /// The row of each state, one after another.
    pub next: &'a [usize],
}

/// How the words of two automata are put together.
//@ #[verus_verify]
#[derive(Clone, Copy)]
pub enum Combine {
    Both,
    Either,
    OnlyFirst,
    OnlySecond,
}

//@ verus! {
//@ impl<'a> Table<'a> {
//@     /// There is a cell for every state and byte.
//@     pub open spec fn has_cells(self) -> bool {
//@         &&& self.start < self.accept@.len()
//@         &&& self.next@.len() == self.accept@.len() * self.classes
//@         &&& forall|b: int| 0 <= b < 256 ==> (#[trigger] self.class_of@[b]) < self.classes
//@     }
//@     /// And every cell holds a state.
//@     pub open spec fn fits(self) -> bool {
//@         &&& self.has_cells()
//@         &&& forall|i: int| 0 <= i < self.next@.len() ==> (#[trigger] self.next@[i]) < self.accept@.len()
//@     }
//@     pub open spec fn step(self, state: int, byte: u8) -> int {
//@         self.next@[state * self.classes + self.class_of@[byte as int]] as int
//@     }
//@     pub open spec fn run(self, state: int, word: Seq<u8>) -> int decreases word.len() {
//@         if word.len() == 0 { state } else { self.run(self.step(state, word[0]), word.skip(1)) }
//@     }
//@     /// Whether the automaton says yes to a word.
//@     pub open spec fn says(self, word: Seq<u8>) -> bool {
//@         self.accept@[self.run(self.start as int, word)]
//@     }
//@ }
//@
//@ impl Combine {
//@     pub open spec fn of(self, a: bool, b: bool) -> bool {
//@         match self {
//@             Combine::Both => a && b,
//@             Combine::Either => a || b,
//@             Combine::OnlyFirst => a && !b,
//@             Combine::OnlySecond => !a && b,
//@         }
//@     }
//@ }
//@
//@ proof fn cell(state: int, class: int, states: int, classes: int)
//@     requires 0 <= state < states, 0 <= class < classes,
//@     ensures 0 <= state * classes, 0 <= state * classes + class < states * classes,
//@ {
//@     assert(0 <= state * classes + class < states * classes) by (nonlinear_arith)
//@         requires 0 <= state < states, 0 <= class < classes;
//@     assert(0 <= state * classes) by (nonlinear_arith) requires 0 <= state, 0 <= classes;
//@ }
//@
//@ proof fn step_stays(t: Table, state: int, byte: u8)
//@     requires t.fits(), 0 <= state < t.accept@.len(),
//@     ensures 0 <= t.step(state, byte) < t.accept@.len(),
//@ {
//@     cell(state, t.class_of@[byte as int] as int, t.accept@.len() as int, t.classes as int);
//@ }
//@
//@ proof fn run_stays(t: Table, state: int, word: Seq<u8>)
//@     requires t.fits(), 0 <= state < t.accept@.len(),
//@     ensures 0 <= t.run(state, word) < t.accept@.len(),
//@     decreases word.len(),
//@ {
//@     if word.len() > 0 {
//@         step_stays(t, state, word[0]);
//@         run_stays(t, t.step(state, word[0]), word.skip(1));
//@     }
//@ }
//@
//@ /// Both bytes are in the same column, in all three tables.
//@ pub open spec fn alike(a: Table, b: Table, c: Table, x: u8, y: u8) -> bool {
//@     &&& a.class_of@[x as int] == a.class_of@[y as int]
//@     &&& b.class_of@[x as int] == b.class_of@[y as int]
//@     &&& c.class_of@[x as int] == c.class_of@[y as int]
//@ }
//@ /// Every byte up to `n` is like one of `bytes`.
//@ pub open spec fn covers(a: Table, b: Table, c: Table, bytes: Seq<u8>, n: int) -> bool {
//@     forall|x: u8| x < n ==> #[trigger] covered(a, b, c, bytes, x)
//@ }
//@ pub open spec fn covered(a: Table, b: Table, c: Table, bytes: Seq<u8>, x: u8) -> bool {
//@     exists|k: int| 0 <= k < bytes.len() && #[trigger] alike(a, b, c, x, bytes[k])
//@ }
//@
//@ /// `set` holds on to every state it contains, and none of them says yes.
//@ pub open spec fn closed(t: Table, set: Seq<bool>) -> bool {
//@     &&& set.len() == t.accept@.len()
//@     &&& set[t.start as int]
//@     &&& forall|s: int| 0 <= s < set.len() && #[trigger] set[s] ==> !t.accept@[s]
//@     &&& forall|s: int, b: u8| 0 <= s < set.len() && #[trigger] set[s] ==> set[#[trigger] t.step(s, b)]
//@ }
//@
//@ proof fn closed_run(t: Table, set: Seq<bool>, state: int, word: Seq<u8>)
//@     requires t.fits(), closed(t, set), 0 <= state < set.len(), set[state],
//@     ensures !t.accept@[t.run(state, word)],
//@     decreases word.len(),
//@ {
//@     if word.len() > 0 {
//@         step_stays(t, state, word[0]);
//@         closed_run(t, set, t.step(state, word[0]), word.skip(1));
//@     }
//@ }
//@
//@ /// Each state of `whole` stands for the pair of states in `pairs`.
//@ pub open spec fn stands_for(whole: Table, a: Table, b: Table, how: Combine, pairs: Seq<(usize, usize)>) -> bool {
//@     &&& pairs.len() == whole.accept@.len()
//@     &&& pairs[whole.start as int] == (a.start, b.start)
//@     &&& forall|s: int| 0 <= s < pairs.len() ==> (#[trigger] pairs[s]).0 < a.accept@.len() && pairs[s].1 < b.accept@.len()
//@     &&& forall|s: int| 0 <= s < pairs.len() ==>
//@         #[trigger] whole.accept@[s] == how.of(a.accept@[pairs[s].0 as int], b.accept@[pairs[s].1 as int])
//@     &&& forall|s: int, x: u8| 0 <= s < pairs.len() ==>
//@         pairs[#[trigger] whole.step(s, x)] == (a.step(pairs[s].0 as int, x) as usize, b.step(pairs[s].1 as int, x) as usize)
//@ }
//@
//@ proof fn pairs_run(whole: Table, a: Table, b: Table, how: Combine, pairs: Seq<(usize, usize)>, s: int, word: Seq<u8>)
//@     requires whole.fits(), a.has_cells(), b.has_cells(), stands_for(whole, a, b, how, pairs), 0 <= s < pairs.len(),
//@     ensures whole.accept@[whole.run(s, word)]
//@         == how.of(a.accept@[a.run(pairs[s].0 as int, word)], b.accept@[b.run(pairs[s].1 as int, word)]),
//@     decreases word.len(),
//@ {
//@     if word.len() > 0 {
//@         let x = word[0];
//@         step_stays(whole, s, x);
//@         cell(pairs[s].0 as int, a.class_of@[x as int] as int, a.accept@.len() as int, a.classes as int);
//@         cell(pairs[s].1 as int, b.class_of@[x as int] as int, b.accept@.len() as int, b.classes as int);
//@         let to = pairs[whole.step(s, x)];
//@         assert(to.0 as int == a.step(pairs[s].0 as int, x) && to.1 as int == b.step(pairs[s].1 as int, x));
//@         pairs_run(whole, a, b, how, pairs, whole.step(s, x), word.skip(1));
//@     }
//@ }
//@
//@ /// `image` takes each state that matters of `large` to one of `small`.
//@ pub open spec fn folds(large: Table, small: Table, image: Seq<usize>) -> bool {
//@     let n = small.accept@.len();
//@     &&& image.len() == large.accept@.len()
//@     &&& image[large.start as int] == small.start
//@     &&& forall|s: int| 0 <= s < image.len() && #[trigger] image[s] < n ==> large.accept@[s] == small.accept@[image[s] as int]
//@     &&& forall|s: int, x: u8| 0 <= s < image.len() && image[s] < n ==>
//@         image[#[trigger] large.step(s, x)] == small.step(image[s] as int, x)
//@ }
//@
//@ proof fn image_run(large: Table, small: Table, image: Seq<usize>, s: int, word: Seq<u8>)
//@     requires large.fits(), small.fits(), folds(large, small, image), 0 <= s < image.len(), image[s] < small.accept@.len(),
//@     ensures large.accept@[large.run(s, word)] == small.accept@[small.run(image[s] as int, word)],
//@     decreases word.len(),
//@ {
//@     if word.len() > 0 {
//@         step_stays(large, s, word[0]);
//@         step_stays(small, image[s] as int, word[0]);
//@         image_run(large, small, image, large.step(s, word[0]), word.skip(1));
//@     }
//@ }
//@ }

/// Whether there is a cell for every state and byte.
//@ #[verus_spec(r => ensures r ==> table.has_cells())]
fn has_cells(table: Table<'_>) -> bool {
    let states = table.accept.len();
    let Some(cells) = states.checked_mul(table.classes) else {
        return false;
    };
    if table.start >= states || table.next.len() != cells {
        return false;
    }
    let mut b = 0;
    //@ #[verus_spec(
    //@     invariant b <= 256, forall|i: int| 0 <= i < b ==> (#[trigger] table.class_of@[i]) < table.classes,
    //@     decreases 256 - b,
    //@ )]
    while b < 256 {
        if table.class_of[b] as usize >= table.classes {
            return false;
        }
        b += 1;
    }
    true
}

/// Whether every number in the table points into it.
//@ #[verus_spec(r => ensures r ==> table.fits())]
fn fits(table: Table<'_>) -> bool {
    if !has_cells(table) {
        return false;
    }
    let states = table.accept.len();
    let mut i = 0;
    //@ #[verus_spec(
    //@     invariant i <= table.next@.len(), states == table.accept@.len(),
    //@         forall|j: int| 0 <= j < i ==> (#[trigger] table.next@[j]) < states,
    //@     decreases table.next@.len() - i,
    //@ )]
    while i < table.next.len() {
        if table.next[i] >= states {
            return false;
        }
        i += 1;
    }
    true
}

//@ #[verus_spec(r =>
//@     requires table.has_cells(), state < table.accept@.len(),
//@     ensures r == table.step(state as int, byte), table.fits() ==> r < table.accept@.len(),
//@ )]
fn step(table: Table<'_>, state: usize, byte: u8) -> usize {
    let class = table.class_of[byte as usize] as usize;
    //@ proof! {
    //@     cell(state as int, class as int, table.accept@.len() as int, table.classes as int);
    //@     assert(table.next.len() == table.next@.len());
    //@ }
    table.next[state * table.classes + class]
}

/// One byte of every kind that the tables tell apart, and more than one where
/// the columns of `a` are coarser than the others.
//@ #[verus_spec(r => ensures covers(a, b, c, r@, 256))]
fn kinds_of_bytes(a: Table<'_>, b: Table<'_>, c: Table<'_>) -> Vec<u8> {
    let mut kinds: Vec<u8> = Vec::new();
    // The last byte that was listed for each column of `a`, or 256.
    let mut listed = [256usize; 256];
    let mut byte: usize = 0;
    //@ #[verus_spec(
    //@     invariant byte <= 256, listed@.len() == 256, covers(a, b, c, kinds@, byte as int),
    //@         forall|q: int| 0 <= q < 256 && #[trigger] listed@[q] < 256 ==> kinds@.contains(listed@[q] as u8),
    //@     decreases 256 - byte,
    //@ )]
    while byte < 256 {
        let column = a.class_of[byte] as usize;
        let like = listed[column];
        //@ proof_decl! { let ghost before = kinds@; }
        let known = like < 256
            && a.class_of[byte] == a.class_of[like]
            && b.class_of[byte] == b.class_of[like]
            && c.class_of[byte] == c.class_of[like];
        //@ proof! {
        //@     if known {
        //@         let q = choose|q: int| 0 <= q < kinds@.len() && kinds@[q] == like as u8;
        //@         assert(alike(a, b, c, byte as u8, kinds@[q]));
        //@     }
        //@ }
        if !known {
            kinds.push(byte as u8);
            listed[column] = byte;
            //@ proof! {
            //@     assert(kinds@[before.len() as int] == byte as u8);
            //@     assert(alike(a, b, c, byte as u8, kinds@[before.len() as int]));
            //@     assert forall|q: int| 0 <= q < 256 && #[trigger] listed@[q] < 256 implies kinds@.contains(listed@[q] as u8) by {
            //@         if q != column {
            //@             let k = choose|k: int| 0 <= k < before.len() && before[k] == listed@[q] as u8;
            //@             assert(kinds@[k] == listed@[q] as u8);
            //@         }
            //@     }
            //@ }
        }
        //@ proof! {
        //@     assert forall|z: u8| z < byte + 1 implies #[trigger] covered(a, b, c, kinds@, z) by {
        //@         if z < byte {
        //@             assert(covered(a, b, c, before, z));
        //@             let q = choose|q: int| 0 <= q < before.len() && #[trigger] alike(a, b, c, z, before[q]);
        //@             assert(kinds@[q] == before[q]);
        //@         }
        //@     }
        //@ }
        byte += 1;
    }
    kinds
}

/// Whether the automaton accepts `word`. `None` when the table is broken.
//@ #[verus_spec(r => ensures r matches Some(yes) ==> table.has_cells() && yes == table.says(word@))]
pub fn accepts(table: Table<'_>, word: &[u8]) -> Option<bool> {
    if !has_cells(table) {
        return None;
    }
    let mut state = table.start;
    let mut i = 0;
    //@ proof! { assert(word@.skip(0) =~= word@); }
    //@ #[verus_spec(
    //@     invariant table.has_cells(), i <= word@.len(), state < table.accept@.len(),
    //@         table.run(table.start as int, word@) == table.run(state as int, word@.skip(i as int)),
    //@     decreases word@.len() - i,
    //@ )]
    while i < word.len() {
        //@ proof! {
        //@     assert(word@.skip(i as int)[0] == word@[i as int]);
        //@     assert(word@.skip(i as int).skip(1) =~= word@.skip(i + 1));
        //@ }
        state = step(table, state, word[i]);
        if state >= table.accept.len() {
            return None;
        }
        i += 1;
    }
    Some(table.accept[state])
}

/// Whether `set` shows that the automaton accepts no word at all.
//@ #[verus_spec(r => ensures r ==> table.fits() && forall|word: Seq<u8>| !table.says(word))]
pub fn accepts_nothing(table: Table<'_>, set: &[bool]) -> bool {
    if !fits(table) || set.len() != table.accept.len() || !set[table.start] {
        return false;
    }
    let kinds = kinds_of_bytes(table, table, table);
    let mut state = 0;
    //@ #[verus_spec(
    //@     invariant table.fits(), state <= set@.len(), set@.len() == table.accept@.len(), covers(table, table, table, kinds@, 256),
    //@         forall|s: int| 0 <= s < state && #[trigger] set@[s] ==> !table.accept@[s],
    //@         forall|s: int, b: u8| 0 <= s < state && #[trigger] set@[s] ==> set@[#[trigger] table.step(s, b)],
    //@     decreases set@.len() - state,
    //@ )]
    while state < set.len() {
        if set[state] {
            if table.accept[state] {
                return false;
            }
            let mut k = 0;
            //@ #[verus_spec(
            //@     invariant table.fits(), k <= kinds@.len(), state < set@.len(), set@.len() == table.accept@.len(),
            //@         forall|q: int| 0 <= q < k ==> set@[table.step(state as int, #[trigger] kinds@[q])],
            //@     decreases kinds@.len() - k,
            //@ )]
            while k < kinds.len() {
                if !set[step(table, state, kinds[k])] {
                    return false;
                }
                k += 1;
            }
            //@ proof! {
            //@     assert forall|x: u8| set@[#[trigger] table.step(state as int, x)] by {
            //@         assert(covered(table, table, table, kinds@, x));
            //@         let q = choose|q: int| 0 <= q < kinds@.len() && #[trigger] alike(table, table, table, x, kinds@[q]);
            //@         assert(table.step(state as int, x) == table.step(state as int, kinds@[q]));
            //@     }
            //@ }
        }
        state += 1;
    }
    //@ proof! {
    //@     assert forall|word: Seq<u8>| !table.says(word) by {
    //@         closed_run(table, set@, table.start as int, word);
    //@     }
    //@ }
    true
}

//@ #[verus_spec(r => ensures r == how.of(a, b))]
pub fn combine(how: Combine, a: bool, b: bool) -> bool {
    match how {
        Combine::Both => a && b,
        Combine::Either => a || b,
        Combine::OnlyFirst => a && !b,
        Combine::OnlySecond => !a && b,
    }
}

/// Whether `pairs` shows that `whole` accepts exactly the words that `a` and `b`
/// together call for. `pairs` holds what each state of `whole` stands for.
//@ #[verus_spec(r => ensures r ==> whole.fits() && a.has_cells() && b.has_cells()
//@     && forall|word: Seq<u8>| #[trigger] whole.says(word) == how.of(a.says(word), b.says(word)))]
pub fn combines(
    whole: Table<'_>,
    a: Table<'_>,
    b: Table<'_>,
    how: Combine,
    pairs: &[(usize, usize)],
) -> bool {
    if !fits(whole) || !has_cells(a) || !has_cells(b) || pairs.len() != whole.accept.len() {
        return false;
    }
    let first = pairs[whole.start];
    if first.0 != a.start || first.1 != b.start {
        return false;
    }
    let mut at = 0;
    //@ #[verus_spec(
    //@     invariant at <= pairs@.len(),
    //@         forall|s: int| 0 <= s < at ==> (#[trigger] pairs@[s]).0 < a.accept@.len() && pairs@[s].1 < b.accept@.len(),
    //@     decreases pairs@.len() - at,
    //@ )]
    while at < pairs.len() {
        if pairs[at].0 >= a.accept.len() || pairs[at].1 >= b.accept.len() {
            return false;
        }
        at += 1;
    }
    let kinds = kinds_of_bytes(whole, a, b);
    let mut s = 0;
    //@ #[verus_spec(
    //@     invariant covers(whole, a, b, kinds@, 256), whole.fits(), a.has_cells(), b.has_cells(), s <= pairs@.len(), pairs@.len() == whole.accept@.len(),
    //@         forall|s: int| 0 <= s < pairs@.len() ==> (#[trigger] pairs@[s]).0 < a.accept@.len() && pairs@[s].1 < b.accept@.len(),
    //@         forall|in_b: int| 0 <= in_b < s ==>
    //@             #[trigger] whole.accept@[in_b] == how.of(a.accept@[pairs@[in_b].0 as int], b.accept@[pairs@[in_b].1 as int]),
    //@         forall|in_b: int, x: u8| 0 <= in_b < s ==> pairs@[#[trigger] whole.step(in_b, x)]
    //@             == (a.step(pairs@[in_b].0 as int, x) as usize, b.step(pairs@[in_b].1 as int, x) as usize),
    //@     decreases pairs@.len() - s,
    //@ )]
    while s < pairs.len() {
        let (in_a, in_b) = pairs[s];
        if whole.accept[s] != combine(how, a.accept[in_a], b.accept[in_b]) {
            return false;
        }
        let mut k = 0;
        //@ #[verus_spec(
        //@     invariant whole.fits(), a.has_cells(), b.has_cells(), k <= kinds@.len(), s < pairs@.len(), pairs@.len() == whole.accept@.len(),
        //@         in_a < a.accept@.len(), in_b < b.accept@.len(),
        //@         forall|n: int| 0 <= n < k ==> pairs@[whole.step(s as int, #[trigger] kinds@[n])]
        //@             == (a.step(in_a as int, kinds@[n]) as usize, b.step(in_b as int, kinds@[n]) as usize),
        //@     decreases kinds@.len() - k,
        //@ )]
        while k < kinds.len() {
            let to = pairs[step(whole, s, kinds[k])];
            if to.0 != step(a, in_a, kinds[k]) || to.1 != step(b, in_b, kinds[k]) {
                return false;
            }
            k += 1;
        }
        //@ proof! {
        //@     assert forall|x: u8| pairs@[#[trigger] whole.step(s as int, x)]
        //@         == (a.step(in_a as int, x) as usize, b.step(in_b as int, x) as usize) by {
        //@         assert(covered(whole, a, b, kinds@, x));
        //@         let n = choose|n: int| 0 <= n < kinds@.len() && #[trigger] alike(whole, a, b, x, kinds@[n]);
        //@         assert(whole.step(s as int, x) == whole.step(s as int, kinds@[n]));
        //@         assert(a.step(in_a as int, x) == a.step(in_a as int, kinds@[n]));
        //@         assert(b.step(in_b as int, x) == b.step(in_b as int, kinds@[n]));
        //@     }
        //@ }
        s += 1;
    }
    //@ proof! {
    //@     assert forall|word: Seq<u8>| #[trigger] whole.says(word) == how.of(a.says(word), b.says(word)) by {
    //@         pairs_run(whole, a, b, how, pairs@, whole.start as int, word);
    //@     }
    //@ }
    true
}

/// Whether `image` shows that `small` accepts the same words as `large`. A state
/// that cannot be reached has a number in `image` that is no state of `small`.
//@ #[verus_spec(r => ensures r ==> large.fits() && small.fits()
//@     && forall|word: Seq<u8>| #[trigger] large.says(word) == small.says(word))]
pub fn accepts_the_same(large: Table<'_>, small: Table<'_>, image: &[usize]) -> bool {
    if !fits(large) || !fits(small) || image.len() != large.accept.len() {
        return false;
    }
    if image[large.start] != small.start {
        return false;
    }
    let states = small.accept.len();
    let kinds = kinds_of_bytes(large, small, small);
    let mut s = 0;
    //@ #[verus_spec(
    //@     invariant covers(large, small, small, kinds@, 256), large.fits(), small.fits(),
    //@         s <= image@.len(), image@.len() == large.accept@.len(), states == small.accept@.len(),
    //@         forall|q: int| 0 <= q < s && #[trigger] image@[q] < states ==> large.accept@[q] == small.accept@[image@[q] as int],
    //@         forall|q: int, x: u8| 0 <= q < s && image@[q] < states ==>
    //@             image@[#[trigger] large.step(q, x)] == small.step(image@[q] as int, x),
    //@     decreases image@.len() - s,
    //@ )]
    while s < image.len() {
        let to = image[s];
        if to < states {
            if large.accept[s] != small.accept[to] {
                return false;
            }
            let mut k = 0;
            //@ #[verus_spec(
            //@     invariant large.fits(), small.fits(), k <= kinds@.len(), s < image@.len(),
            //@         image@.len() == large.accept@.len(), to < small.accept@.len(),
            //@         forall|n: int| 0 <= n < k ==>
            //@             image@[large.step(s as int, #[trigger] kinds@[n])] == small.step(to as int, kinds@[n]),
            //@     decreases kinds@.len() - k,
            //@ )]
            while k < kinds.len() {
                if image[step(large, s, kinds[k])] != step(small, to, kinds[k]) {
                    return false;
                }
                k += 1;
            }
            //@ proof! {
            //@     assert forall|x: u8| image@[#[trigger] large.step(s as int, x)] == small.step(to as int, x) by {
            //@         assert(covered(large, small, small, kinds@, x));
            //@         let n = choose|n: int| 0 <= n < kinds@.len() && #[trigger] alike(large, small, small, x, kinds@[n]);
            //@         assert(large.step(s as int, x) == large.step(s as int, kinds@[n]));
            //@         assert(small.step(to as int, x) == small.step(to as int, kinds@[n]));
            //@     }
            //@ }
        }
        s += 1;
    }
    //@ proof! {
    //@     assert forall|word: Seq<u8>| #[trigger] large.says(word) == small.says(word) by {
    //@         image_run(large, small, image@, large.start as int, word);
    //@     }
    //@ }
    true
}

/// A nondeterministic automaton. The classes of `moves` are the columns of the
/// table it is compared with.
//@ #[verus_verify]
#[derive(Clone, Copy)]
pub struct Graph<'a> {
    pub start: usize,
    pub accept: usize,
    /// Where each state leads without reading anything.
    pub free: &'a [Vec<usize>],
    /// Where each state leads by reading a byte of a class.
    pub moves: &'a [Vec<(usize, usize)>],
}

//@ verus! {
//@ impl<'a> Graph<'a> {
//@     pub open spec fn fits(self) -> bool {
//@         let n = self.free@.len();
//@         &&& self.moves@.len() == n
//@         &&& self.start < n
//@         &&& self.accept < n
//@         &&& forall|q: int, k: int| 0 <= q < n && 0 <= k < self.free@[q]@.len() ==> #[trigger] self.free@[q]@[k] < n
//@         &&& forall|q: int, k: int| 0 <= q < n && 0 <= k < self.moves@[q]@.len() ==> (#[trigger] self.moves@[q]@[k]).1 < n
//@     }
//@     /// A way from state to state that reads nothing.
//@     pub open spec fn is_free_way(self, way: Seq<usize>) -> bool {
//@         &&& way.len() > 0
//@         &&& forall|i: int| 0 <= i < way.len() ==> #[trigger] way[i] < self.free@.len()
//@         &&& forall|i: int| 0 <= i < way.len() - 1 ==> self.free@[#[trigger] way[i] as int]@.contains(way[i + 1])
//@     }
//@     pub open spec fn free_to(self, from: usize, to: usize) -> bool {
//@         exists|way: Seq<usize>| #[trigger] self.is_free_way(way) && way[0] == from && way.last() == to
//@     }
//@     /// Whether reading `word` can lead from `from` to `to`.
//@     pub open spec fn reads(self, class_of: [u8; 256], from: usize, word: Seq<u8>, to: usize) -> bool
//@         decreases word.len(),
//@     {
//@         if word.len() == 0 {
//@             self.free_to(from, to)
//@         } else {
//@             exists|at: usize, next: usize| self.free_to(from, at) && at < self.moves@.len()
//@                 && #[trigger] self.moves@[at as int]@.contains((class_of@[word[0] as int] as usize, next))
//@                 && self.reads(class_of, next, word.skip(1), to)
//@         }
//@     }
//@     pub open spec fn says(self, class_of: [u8; 256], word: Seq<u8>) -> bool {
//@         self.reads(class_of, self.start, word, self.accept)
//@     }
//@ }
//@
//@ proof fn free_here(g: Graph, q: usize)
//@     requires q < g.free@.len(),
//@     ensures g.free_to(q, q),
//@ {
//@     assert(g.is_free_way(seq![q]));
//@ }
//@
//@ proof fn free_step(g: Graph, a: usize, b: usize, c: usize)
//@     requires g.fits(), g.free_to(a, b), g.free@[b as int]@.contains(c),
//@     ensures g.free_to(a, c), c < g.free@.len(),
//@ {
//@     let way = choose|way: Seq<usize>| #[trigger] g.is_free_way(way) && way[0] == a && way.last() == b;
//@     assert(way[way.len() - 1] < g.free@.len());
//@     let k = choose|k: int| 0 <= k < g.free@[b as int]@.len() && g.free@[b as int]@[k] == c;
//@     assert(g.free@[b as int]@[k] < g.free@.len());
//@     let longer = way.push(c);
//@     assert forall|i: int| 0 <= i < longer.len() - 1 implies g.free@[#[trigger] longer[i] as int]@.contains(longer[i + 1]) by {
//@         if i < way.len() - 1 {
//@             assert(g.free@[way[i] as int]@.contains(way[i + 1]));
//@         }
//@     }
//@     assert(g.is_free_way(longer));
//@ }
//@
//@ /// What is closed under free steps holds everything a free way leads to.
//@ proof fn free_way_stays(g: Graph, inside: spec_fn(usize) -> bool, way: Seq<usize>, i: int)
//@     requires g.is_free_way(way), inside(way[0]), 0 <= i < way.len(),
//@         forall|q: usize, r: usize| #[trigger] inside(q) && q < g.free@.len() && #[trigger] g.free@[q as int]@.contains(r) ==> inside(r),
//@     ensures inside(way[i]),
//@     decreases i,
//@ {
//@     if i > 0 {
//@         free_way_stays(g, inside, way, i - 1);
//@         assert(g.free@[way[i - 1] as int]@.contains(way[i - 1 + 1]));
//@     }
//@ }
//@
//@ proof fn free_joins(g: Graph, a: usize, b: usize, c: usize)
//@     requires g.fits(), g.free_to(a, b), g.free_to(b, c),
//@     ensures g.free_to(a, c),
//@ {
//@     let way = choose|way: Seq<usize>| #[trigger] g.is_free_way(way) && way[0] == b && way.last() == c;
//@     let inside = |q: usize| g.free_to(a, q);
//@     assert forall|q: usize, r: usize| #[trigger] inside(q) && q < g.free@.len() && #[trigger] g.free@[q as int]@.contains(r) implies inside(r) by {
//@         free_step(g, a, q, r);
//@     }
//@     free_way_stays(g, inside, way, way.len() - 1);
//@ }
//@
//@ proof fn reads_from_before(g: Graph, class_of: [u8; 256], a: usize, b: usize, word: Seq<u8>, to: usize)
//@     requires g.fits(), g.free_to(a, b), g.reads(class_of, b, word, to),
//@     ensures g.reads(class_of, a, word, to),
//@ {
//@     if word.len() == 0 {
//@         free_joins(g, a, b, to);
//@     } else {
//@         let (at, next) = choose|at: usize, next: usize| g.free_to(b, at) && at < g.moves@.len()
//@             && #[trigger] g.moves@[at as int]@.contains((class_of@[word[0] as int] as usize, next))
//@             && g.reads(class_of, next, word.skip(1), to);
//@         free_joins(g, a, b, at);
//@     }
//@ }
//@
//@ /// `set` is what free ways lead to from `seeds`.
//@ pub open spec fn is_closure(g: Graph, seeds: Seq<usize>, set: Seq<usize>) -> bool {
//@     forall|r: usize| #[trigger] set.contains(r) <==> from_seed(g, seeds, r)
//@ }
//@ pub open spec fn from_seed(g: Graph, seeds: Seq<usize>, r: usize) -> bool {
//@     exists|k: int| 0 <= k < seeds.len() && #[trigger] g.free_to(seeds[k], r)
//@ }
//@ /// `seeds` are the states that a byte of `class` leads to from `set`.
//@ pub open spec fn is_move(g: Graph, set: Seq<usize>, class: usize, seeds: Seq<usize>) -> bool {
//@     forall|t: usize| #[trigger] seeds.contains(t) <==> moved(g, set, class, t)
//@ }
//@ pub open spec fn moved(g: Graph, set: Seq<usize>, class: usize, t: usize) -> bool {
//@     exists|q: usize| #[trigger] set.contains(q) && q < g.moves@.len() && g.moves@[q as int]@.contains((class, t))
//@ }
//@
//@ /// Each state of the table stands for a set of states of the graph.
//@ pub open spec fn follows(t: Table, g: Graph, sets: Seq<Vec<usize>>) -> bool {
//@     &&& sets.len() == t.accept@.len()
//@     &&& is_closure(g, seq![g.start], sets[t.start as int]@)
//@     &&& forall|s: int| 0 <= s < sets.len() ==> #[trigger] t.accept@[s] == sets[s]@.contains(g.accept)
//@     &&& forall|s: int, c: int| 0 <= s < sets.len() && 0 <= c < t.classes ==> #[trigger] column(t, g, sets, s, c)
//@ }
//@ pub open spec fn column(t: Table, g: Graph, sets: Seq<Vec<usize>>, s: int, c: int) -> bool {
//@     exists|seeds: Seq<usize>| #[trigger] is_move(g, sets[s]@, c as usize, seeds)
//@         && is_closure(g, seeds, sets[t.next@[s * t.classes + c] as int]@)
//@ }
//@ /// The set holds only states, and everything that a free step leads to.
//@ pub open spec fn whole(g: Graph, set: Seq<usize>) -> bool {
//@     &&& forall|q: usize| #[trigger] set.contains(q) ==> q < g.free@.len()
//@     &&& forall|q: usize, r: usize| #[trigger] set.contains(q) && #[trigger] g.free_to(q, r) ==> set.contains(r)
//@ }
//@
//@ proof fn closures_are_whole(g: Graph, seeds: Seq<usize>, set: Seq<usize>)
//@     requires g.fits(), is_closure(g, seeds, set),
//@     ensures whole(g, set),
//@ {
//@     assert forall|q: usize| #[trigger] set.contains(q) implies q < g.free@.len() by {
//@         let k = choose|k: int| 0 <= k < seeds.len() && #[trigger] g.free_to(seeds[k], q);
//@         let way = choose|way: Seq<usize>| #[trigger] g.is_free_way(way) && way[0] == seeds[k] && way.last() == q;
//@         assert(way[way.len() - 1] < g.free@.len());
//@     }
//@     assert forall|q: usize, r: usize| #[trigger] set.contains(q) && #[trigger] g.free_to(q, r) implies set.contains(r) by {
//@         let k = choose|k: int| 0 <= k < seeds.len() && #[trigger] g.free_to(seeds[k], q);
//@         free_joins(g, seeds[k], q, r);
//@         assert(from_seed(g, seeds, r));
//@     }
//@ }
//@
//@ pub open spec fn some_reads(g: Graph, class_of: [u8; 256], set: Seq<usize>, word: Seq<u8>) -> bool {
//@     exists|q: usize| #[trigger] set.contains(q) && g.reads(class_of, q, word, g.accept)
//@ }
//@
//@ proof fn follows_run(t: Table, g: Graph, sets: Seq<Vec<usize>>, s: int, word: Seq<u8>)
//@     requires t.fits(), g.fits(), follows(t, g, sets), 0 <= s < sets.len(), whole(g, sets[s]@),
//@     ensures t.accept@[t.run(s, word)] == some_reads(g, *t.class_of, sets[s]@, word),
//@     decreases word.len(),
//@ {
//@     let set = sets[s]@;
//@     if word.len() == 0 {
//@         if set.contains(g.accept) {
//@             free_here(g, g.accept);
//@             assert(g.reads(*t.class_of, g.accept, word, g.accept));
//@         }
//@     } else {
//@         let x = word[0];
//@         let c = t.class_of@[x as int] as int;
//@         let rest = word.skip(1);
//@         step_stays(t, s, x);
//@         let to = t.step(s, x);
//@         assert(column(t, g, sets, s, c));
//@         let seeds = choose|seeds: Seq<usize>| #[trigger] is_move(g, set, c as usize, seeds)
//@             && is_closure(g, seeds, sets[t.next@[s * t.classes + c] as int]@);
//@         let after = sets[to]@;
//@         closures_are_whole(g, seeds, after);
//@         follows_run(t, g, sets, to, rest);
//@         if some_reads(g, *t.class_of, set, word) {
//@             let q = choose|q: usize| #[trigger] set.contains(q) && g.reads(*t.class_of, q, word, g.accept);
//@             let (at, next) = choose|at: usize, next: usize| g.free_to(q, at) && at < g.moves@.len()
//@                 && #[trigger] g.moves@[at as int]@.contains((t.class_of@[word[0] as int] as usize, next))
//@                 && g.reads(*t.class_of, next, word.skip(1), g.accept);
//@             assert(set.contains(at));
//@             assert(moved(g, set, c as usize, next));
//@             assert(seeds.contains(next));
//@             let k = choose|k: int| 0 <= k < seeds.len() && seeds[k] == next;
//@             let m = choose|m: int| 0 <= m < g.moves@[at as int]@.len() && g.moves@[at as int]@[m] == (c as usize, next);
//@             assert(g.moves@[at as int]@[m].1 < g.free@.len());
//@             free_here(g, next);
//@             assert(g.free_to(seeds[k], next));
//@             assert(from_seed(g, seeds, next));
//@             assert(after.contains(next));
//@             assert(some_reads(g, *t.class_of, after, rest));
//@         }
//@         if some_reads(g, *t.class_of, after, rest) {
//@             let r = choose|r: usize| #[trigger] after.contains(r) && g.reads(*t.class_of, r, rest, g.accept);
//@             assert(from_seed(g, seeds, r));
//@             let k = choose|k: int| 0 <= k < seeds.len() && #[trigger] g.free_to(seeds[k], r);
//@             let next = seeds[k];
//@             assert(seeds.contains(next));
//@             assert(moved(g, set, c as usize, next));
//@             let q = choose|q: usize| #[trigger] set.contains(q) && q < g.moves@.len() && g.moves@[q as int]@.contains((c as usize, next));
//@             reads_from_before(g, *t.class_of, next, r, rest, g.accept);
//@             free_here(g, q);
//@             assert(g.reads(*t.class_of, q, word, g.accept));
//@         }
//@     }
//@ }
//@
//@ /// How many are still unmarked.
//@ pub open spec fn unmarked(marks: Seq<bool>) -> nat decreases marks.len() {
//@     if marks.len() == 0 { 0 } else { unmarked(marks.drop_last()) + if marks.last() { 0nat } else { 1nat } }
//@ }
//@ proof fn marking_one(marks: Seq<bool>, i: int)
//@     requires 0 <= i < marks.len(), !marks[i],
//@     ensures unmarked(marks.update(i, true)) + 1 == unmarked(marks),
//@     decreases marks.len(),
//@ {
//@     let after = marks.update(i, true);
//@     if i == marks.len() - 1 {
//@         assert(after.drop_last() =~= marks.drop_last());
//@     } else {
//@         assert(after.drop_last() =~= marks.drop_last().update(i, true));
//@         marking_one(marks.drop_last(), i);
//@     }
//@ }
//@ }

/// Whether every number in the graph points into it.
//@ #[verus_spec(r => ensures r ==> graph.fits())]
fn graph_fits(graph: Graph<'_>) -> bool {
    let states = graph.free.len();
    if graph.moves.len() != states || graph.start >= states || graph.accept >= states {
        return false;
    }
    let mut q = 0;
    //@ #[verus_spec(
    //@     invariant q <= states, states == graph.free@.len(), graph.moves@.len() == states,
    //@         forall|p: int, k: int| 0 <= p < q && 0 <= k < graph.free@[p]@.len() ==> #[trigger] graph.free@[p]@[k] < states,
    //@         forall|p: int, k: int| 0 <= p < q && 0 <= k < graph.moves@[p]@.len() ==> (#[trigger] graph.moves@[p]@[k]).1 < states,
    //@     decreases states - q,
    //@ )]
    while q < states {
        let free = &graph.free[q];
        let mut k = 0;
        //@ #[verus_spec(
        //@     invariant k <= free@.len(), forall|j: int| 0 <= j < k ==> #[trigger] free@[j] < states,
        //@     decreases free@.len() - k,
        //@ )]
        while k < free.len() {
            if free[k] >= states {
                return false;
            }
            k += 1;
        }
        let moves = &graph.moves[q];
        let mut k = 0;
        //@ #[verus_spec(
        //@     invariant k <= moves@.len(), forall|j: int| 0 <= j < k ==> (#[trigger] moves@[j]).1 < states,
        //@     decreases moves@.len() - k,
        //@ )]
        while k < moves.len() {
            if moves[k].1 >= states {
                return false;
            }
            k += 1;
        }
        q += 1;
    }
    true
}

//@ verus! {
//@ /// The marks are the states in `order`.
//@ pub open spec fn marks_are(marks: Seq<bool>, order: Seq<usize>) -> bool {
//@     forall|q: usize| q < marks.len() ==> (#[trigger] marks[q as int] <==> order.contains(q))
//@ }
//@ pub open spec fn none_marked(marks: Seq<bool>) -> bool {
//@     forall|q: int| 0 <= q < marks.len() ==> !#[trigger] marks[q]
//@ }
//@ pub open spec fn all_below(list: Seq<usize>, n: int) -> bool {
//@     forall|k: int| 0 <= k < list.len() ==> #[trigger] list[k] < n
//@ }
//@ pub open spec fn all_from(g: Graph, seeds: Seq<usize>, list: Seq<usize>) -> bool {
//@     forall|k: int| 0 <= k < list.len() ==> #[trigger] from_seed(g, seeds, list[k])
//@ }
//@ proof fn pushed(list: Seq<usize>, x: usize)
//@     ensures forall|q: usize| #[trigger] list.push(x).contains(q) <==> list.contains(q) || q == x,
//@ {
//@     assert(list.push(x)[list.len() as int] == x);
//@     assert forall|q: usize| #[trigger] list.push(x).contains(q) <==> list.contains(q) || q == x by {
//@         if list.contains(q) {
//@             let k = choose|k: int| 0 <= k < list.len() && list[k] == q;
//@             assert(list.push(x)[k] == q);
//@         }
//@     }
//@ }
//@ }

/// Marks `q` and puts it in line, unless it is marked.
//@ #[verus_spec(
//@     requires q < old(marks)@.len(), marks_are(old(marks)@, old(order)@), all_below(old(order)@, old(marks)@.len() as int),
//@     ensures final(marks)@.len() == old(marks)@.len(), marks_are(final(marks)@, final(order)@),
//@         all_below(final(order)@, final(marks)@.len() as int), final(marks)@[q as int],
//@         forall|p: int| 0 <= p < old(marks)@.len() && #[trigger] old(marks)@[p] ==> final(marks)@[p],
//@         final(order)@ == old(order)@ || final(order)@ == old(order)@.push(q),
//@         unmarked(final(marks)@) + final(order)@.len() == unmarked(old(marks)@) + old(order)@.len(),
//@ )]
fn visit(q: usize, marks: &mut [bool], order: &mut Vec<usize>) {
    if !marks[q] {
        //@ proof! { marking_one(marks@, q as int); pushed(order@, q); }
        marks[q] = true;
        order.push(q);
    }
}

/// Whether `set` holds exactly the states that free steps lead to from `seeds`.
/// `marks` is scratch space: empty before, and empty after a yes.
//@ #[verus_spec(r =>
//@     requires graph.fits(), old(marks)@.len() == graph.free@.len(), none_marked(old(marks)@),
//@         all_below(seeds@, graph.free@.len() as int), all_below(set@, graph.free@.len() as int),
//@     ensures final(marks)@.len() == old(marks)@.len(),
//@         r ==> none_marked(final(marks)@) && is_closure(graph, seeds@, set@),
//@ )]
fn is_closure_of(graph: Graph<'_>, seeds: &[usize], set: &[usize], marks: &mut [bool]) -> bool {
    let mut order: Vec<usize> = Vec::new();
    let mut k = 0;
    //@ #[verus_spec(
    //@     invariant graph.fits(), k <= seeds@.len(), marks@.len() == graph.free@.len(), old(marks)@.len() == marks@.len(), all_below(seeds@, graph.free@.len() as int),
    //@         marks_are(marks@, order@), all_below(order@, marks@.len() as int), all_from(graph, seeds@, order@),
    //@         forall|j: int| 0 <= j < k ==> marks@[#[trigger] seeds@[j] as int],
    //@     decreases seeds@.len() - k,
    //@ )]
    while k < seeds.len() {
        //@ proof! { free_here(graph, seeds@[k as int]); assert(from_seed(graph, seeds@, seeds@[k as int])); }
        visit(seeds[k], marks, &mut order);
        k += 1;
    }
    let mut i = 0;
    //@ #[verus_spec(
    //@     invariant graph.fits(), all_below(seeds@, graph.free@.len() as int), i <= order@.len(), marks@.len() == graph.free@.len(), old(marks)@.len() == marks@.len(),
    //@         marks_are(marks@, order@), all_below(order@, marks@.len() as int), all_from(graph, seeds@, order@),
    //@         forall|j: int| 0 <= j < seeds@.len() ==> marks@[#[trigger] seeds@[j] as int],
    //@         forall|j: int, r: usize| 0 <= j < i && #[trigger] graph.free@[order@[j] as int]@.contains(r) ==> marks@[r as int],
    //@     decreases unmarked(marks@) + order@.len() - i,
    //@ )]
    while i < order.len() {
        let q = order[i];
        let free = &graph.free[q];
        let mut k = 0;
        //@ proof_decl! { let ghost total = unmarked(marks@) + order@.len(); }
        //@ #[verus_spec(
        //@     invariant graph.fits(), all_below(seeds@, graph.free@.len() as int), i < order@.len(), q == order@[i as int], q < graph.free@.len(), free@ == graph.free@[q as int]@,
        //@         k <= free@.len(), marks@.len() == graph.free@.len(), old(marks)@.len() == marks@.len(), total == unmarked(marks@) + order@.len(),
        //@         marks_are(marks@, order@), all_below(order@, marks@.len() as int), all_from(graph, seeds@, order@),
        //@         forall|j: int| 0 <= j < seeds@.len() ==> marks@[#[trigger] seeds@[j] as int],
        //@         forall|j: int, r: usize| 0 <= j < i && #[trigger] graph.free@[order@[j] as int]@.contains(r) ==> marks@[r as int],
        //@         forall|j: int| 0 <= j < k ==> marks@[#[trigger] free@[j] as int],
        //@     decreases free@.len() - k,
        //@ )]
        while k < free.len() {
            //@ proof! {
            //@     let r = free@[k as int];
            //@     assert(graph.free@[q as int]@[k as int] < graph.free@.len());
            //@     assert(from_seed(graph, seeds@, order@[i as int]));
            //@     let n = choose|n: int| 0 <= n < seeds@.len() && #[trigger] graph.free_to(seeds@[n], q);
            //@     assert(graph.free@[q as int]@.contains(r));
            //@     free_step(graph, seeds@[n], q, r);
            //@     assert(from_seed(graph, seeds@, r));
            //@ }
            visit(free[k], marks, &mut order);
            k += 1;
        }
        i += 1;
    }
    //@ proof! {
    //@     assert forall|r: usize| #[trigger] order@.contains(r) <==> from_seed(graph, seeds@, r) by {
    //@         if from_seed(graph, seeds@, r) {
    //@             let n = choose|n: int| 0 <= n < seeds@.len() && #[trigger] graph.free_to(seeds@[n], r);
    //@             let way = choose|way: Seq<usize>| #[trigger] graph.is_free_way(way) && way[0] == seeds@[n] && way.last() == r;
    //@             let inside = |q: usize| q < marks@.len() && marks@[q as int];
    //@             assert forall|a: usize, b: usize| #[trigger] inside(a) && a < graph.free@.len()
    //@                 && #[trigger] graph.free@[a as int]@.contains(b) implies inside(b) by {
    //@                 let j = choose|j: int| 0 <= j < order@.len() && order@[j] == a;
    //@                 assert(graph.free@[order@[j] as int]@.contains(b));
    //@                 let m = choose|m: int| 0 <= m < graph.free@[a as int]@.len() && graph.free@[a as int]@[m] == b;
    //@                 assert(graph.free@[a as int]@[m] < graph.free@.len());
    //@             }
    //@             free_way_stays(graph, inside, way, way.len() - 1);
    //@         }
    //@     }
    //@ }
    // Every member of the set has to be marked, and loses its mark.
    let mut k = 0;
    //@ #[verus_spec(
    //@     invariant k <= set@.len(), marks@.len() == graph.free@.len(), old(marks)@.len() == marks@.len(), all_below(set@, graph.free@.len() as int),
    //@         forall|q: usize| q < marks@.len() ==>
    //@             (#[trigger] marks@[q as int] <==> order@.contains(q) && !set@.take(k as int).contains(q)),
    //@         forall|j: int| 0 <= j < k ==> order@.contains(#[trigger] set@[j]),
    //@     decreases set@.len() - k,
    //@ )]
    while k < set.len() {
        if !marks[set[k]] {
            return false;
        }
        marks[set[k]] = false;
        //@ proof! {
        //@     assert(set@.take(k + 1) =~= set@.take(k as int).push(set@[k as int]));
        //@     pushed(set@.take(k as int), set@[k as int]);
        //@ }
        k += 1;
    }
    // A mark that is left is a state that the set lacks.
    let mut k = 0;
    //@ #[verus_spec(
    //@     invariant k <= order@.len(), marks@.len() == graph.free@.len(), old(marks)@.len() == marks@.len(), all_below(order@, marks@.len() as int),
    //@         forall|j: int| 0 <= j < k ==> !marks@[#[trigger] order@[j] as int],
    //@     decreases order@.len() - k,
    //@ )]
    while k < order.len() {
        if marks[order[k]] {
            return false;
        }
        k += 1;
    }
    //@ proof! {
    //@     assert(set@.take(set@.len() as int) =~= set@);
    //@     assert forall|r: usize| #[trigger] set@.contains(r) <==> from_seed(graph, seeds@, r) by {
    //@         if order@.contains(r) {
    //@             let j = choose|j: int| 0 <= j < order@.len() && order@[j] == r;
    //@             assert(!marks@[order@[j] as int]);
    //@         }
    //@     }
    //@     assert forall|q: int| 0 <= q < marks@.len() implies !#[trigger] marks@[q] by {
    //@         if marks@[q] {
    //@             assert(marks.len() == marks@.len());
    //@             assert(marks@[(q as usize) as int]);
    //@             assert(order@.contains(q as usize));
    //@             let j = choose|j: int| 0 <= j < order@.len() && order@[j] == q as usize;
    //@             assert(!marks@[order@[j] as int]);
    //@         }
    //@     }
    //@ }
    true
}

/// Where a byte of each class leads from `set`.
//@ #[verus_spec(r =>
//@     requires graph.fits(), all_below(set@, graph.free@.len() as int),
//@     ensures r@.len() == classes,
//@         forall|c: int| 0 <= c < classes ==> all_below((#[trigger] r@[c])@, graph.free@.len() as int) && is_move(graph, set@, c as usize, r@[c]@),
//@ )]
fn moves_by_class(graph: Graph<'_>, set: &[usize], classes: usize) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut c = 0;
    //@ #[verus_spec(
    //@     invariant c <= classes, out@.len() == c, forall|d: int| 0 <= d < c ==> (#[trigger] out@[d])@.len() == 0,
    //@     decreases classes - c,
    //@ )]
    while c < classes {
        out.push(Vec::new());
        c += 1;
    }
    let mut i = 0;
    //@ #[verus_spec(
    //@     invariant graph.fits(), all_below(set@, graph.free@.len() as int), i <= set@.len(), out@.len() == classes,
    //@         forall|d: int| 0 <= d < classes ==> all_below((#[trigger] out@[d])@, graph.free@.len() as int)
    //@             && is_move(graph, set@.take(i as int), d as usize, out@[d]@),
    //@     decreases set@.len() - i,
    //@ )]
    while i < set.len() {
        let q = set[i];
        let moves = &graph.moves[q];
        let mut k = 0;
        //@ #[verus_spec(
        //@     invariant graph.fits(), i < set@.len(), q == set@[i as int], q < graph.moves@.len(), moves@ == graph.moves@[q as int]@,
        //@         k <= moves@.len(), out@.len() == classes,
        //@         forall|d: int| 0 <= d < classes ==> all_below((#[trigger] out@[d])@, graph.free@.len() as int),
        //@         forall|d: int, t: usize| 0 <= d < classes ==> (#[trigger] out@[d]@.contains(t)
        //@             <==> moved(graph, set@.take(i as int), d as usize, t) || moves@.take(k as int).contains((d as usize, t))),
        //@     decreases moves@.len() - k,
        //@ )]
        while k < moves.len() {
            let (class, to) = moves[k];
            //@ proof! {
            //@     assert(graph.moves@[q as int]@[k as int].1 < graph.free@.len());
            //@     let seen = moves@.take(k as int);
            //@     assert(moves@.take(k + 1) =~= seen.push((class, to)));
            //@     assert forall|m: (usize, usize)| #[trigger] seen.push((class, to)).contains(m) <==> seen.contains(m) || m == (class, to) by {
            //@         assert(seen.push((class, to))[seen.len() as int] == (class, to));
            //@         if seen.contains(m) {
            //@             let j = choose|j: int| 0 <= j < seen.len() && seen[j] == m;
            //@             assert(seen.push((class, to))[j] == m);
            //@         }
            //@     }
            //@ }
            if class < classes {
                //@ proof! { pushed(out@[class as int]@, to); }
                out[class].push(to);
            }
            k += 1;
        }
        //@ proof! {
        //@     let (before, now) = (set@.take(i as int), set@.take(i + 1));
        //@     assert(now =~= before.push(q));
        //@     pushed(before, q);
        //@     assert(moves@.take(moves@.len() as int) =~= moves@);
        //@     assert forall|d: int| 0 <= d < classes implies is_move(graph, now, d as usize, (#[trigger] out@[d])@) by {
        //@         assert forall|t: usize| #[trigger] out@[d]@.contains(t) <==> moved(graph, now, d as usize, t) by {
        //@             if moved(graph, before, d as usize, t) {
        //@                 let p = choose|p: usize| #[trigger] before.contains(p) && p < graph.moves@.len() && graph.moves@[p as int]@.contains((d as usize, t));
        //@                 assert(now.contains(p));
        //@             }
        //@             if moves@.contains((d as usize, t)) {
        //@                 assert(now.contains(q));
        //@             }
        //@             if moved(graph, now, d as usize, t) {
        //@                 let p = choose|p: usize| #[trigger] now.contains(p) && p < graph.moves@.len() && graph.moves@[p as int]@.contains((d as usize, t));
        //@                 assert(before.contains(p) || p == q);
        //@             }
        //@         }
        //@     }
        //@ }
        i += 1;
    }
    //@ proof! { assert(set@.take(set@.len() as int) =~= set@); }
    out
}

//@ #[verus_spec(r => ensures r == list@.contains(x))]
fn holds(list: &[usize], x: usize) -> bool {
    let mut k = 0;
    //@ #[verus_spec(
    //@     invariant k <= list@.len(), forall|j: int| 0 <= j < k ==> #[trigger] list@[j] != x,
    //@     decreases list@.len() - k,
    //@ )]
    while k < list.len() {
        if list[k] == x {
            return true;
        }
        k += 1;
    }
    false
}

/// Whether `sets` shows that `table` accepts exactly the words of `graph`. It
/// holds the states of the graph that each state of the table stands for.
//@ #[verus_spec(r => ensures r ==> table.fits() && graph.fits()
//@     && forall|word: Seq<u8>| #[trigger] table.says(word) == graph.says(*table.class_of, word))]
pub fn accepts_the_words_of(table: Table<'_>, graph: Graph<'_>, sets: &[Vec<usize>]) -> bool {
    let states = graph.free.len();
    if !fits(table) || !graph_fits(graph) || sets.len() != table.accept.len() {
        return false;
    }
    let mut s = 0;
    //@ #[verus_spec(
    //@     invariant s <= sets@.len(), forall|p: int| 0 <= p < s ==> all_below((#[trigger] sets@[p])@, states as int),
    //@     decreases sets@.len() - s,
    //@ )]
    while s < sets.len() {
        let set = &sets[s];
        let mut k = 0;
        //@ #[verus_spec(
        //@     invariant k <= set@.len(), all_below(set@.take(k as int), states as int),
        //@     decreases set@.len() - k,
        //@ )]
        while k < set.len() {
            if set[k] >= states {
                return false;
            }
            //@ proof! { assert(set@.take(k + 1) =~= set@.take(k as int).push(set@[k as int])); }
            k += 1;
        }
        //@ proof! { assert(set@.take(set@.len() as int) =~= set@); }
        s += 1;
    }
    let mut marks: Vec<bool> = Vec::new();
    //@ #[verus_spec(
    //@     invariant marks@.len() <= states, none_marked(marks@),
    //@     decreases states - marks@.len(),
    //@ )]
    while marks.len() < states {
        marks.push(false);
    }
    let first = [graph.start];
    //@ proof! { assert(first@ =~= seq![graph.start]); }
    if !is_closure_of(graph, &first, &sets[table.start], &mut marks) {
        return false;
    }
    let mut s = 0;
    //@ #[verus_spec(
    //@     invariant table.fits(), graph.fits(), states == graph.free@.len(), s <= sets@.len(), sets@.len() == table.accept@.len(),
    //@         forall|p: int| 0 <= p < sets@.len() ==> all_below((#[trigger] sets@[p])@, states as int),
    //@         marks@.len() == states, none_marked(marks@),
    //@         forall|p: int| 0 <= p < s ==> #[trigger] table.accept@[p] == sets@[p]@.contains(graph.accept),
    //@         forall|p: int, c: int| 0 <= p < s && 0 <= c < table.classes ==> #[trigger] column(table, graph, sets@, p, c),
    //@     decreases sets@.len() - s,
    //@ )]
    while s < sets.len() {
        if table.accept[s] != holds(&sets[s], graph.accept) {
            return false;
        }
        let moves = moves_by_class(graph, &sets[s], table.classes);
        let mut c = 0;
        //@ #[verus_spec(
        //@     invariant table.fits(), graph.fits(), states == graph.free@.len(), s < sets@.len(), sets@.len() == table.accept@.len(),
        //@         forall|p: int| 0 <= p < sets@.len() ==> all_below((#[trigger] sets@[p])@, states as int),
        //@         marks@.len() == states, none_marked(marks@), c <= table.classes, moves@.len() == table.classes,
        //@         forall|d: int| 0 <= d < table.classes ==> all_below((#[trigger] moves@[d])@, states as int)
        //@             && is_move(graph, sets@[s as int]@, d as usize, moves@[d]@),
        //@         forall|d: int| 0 <= d < c ==> #[trigger] column(table, graph, sets@, s as int, d),
        //@     decreases table.classes - c,
        //@ )]
        while c < table.classes {
            //@ proof! {
            //@     cell(s as int, c as int, table.accept@.len() as int, table.classes as int);
            //@     assert(table.next.len() == table.next@.len());
            //@ }
            let to = table.next[s * table.classes + c];
            if !is_closure_of(graph, &moves[c], &sets[to], &mut marks) {
                return false;
            }
            //@ proof! {
            //@     assert(is_move(graph, sets@[s as int]@, c as usize, moves@[c as int]@));
            //@     assert(column(table, graph, sets@, s as int, c as int));
            //@ }
            c += 1;
        }
        s += 1;
    }
    //@ proof! {
    //@     assert(follows(table, graph, sets@));
    //@     closures_are_whole(graph, seq![graph.start], sets@[table.start as int]@);
    //@     let first_set = sets@[table.start as int]@;
    //@     assert forall|word: Seq<u8>| #[trigger] table.says(word) == graph.says(*table.class_of, word) by {
    //@         follows_run(table, graph, sets@, table.start as int, word);
    //@         if graph.says(*table.class_of, word) {
    //@             free_here(graph, graph.start);
    //@             assert(graph.free_to(seq![graph.start][0], graph.start));
    //@             assert(from_seed(graph, seq![graph.start], graph.start));
    //@             assert(first_set.contains(graph.start));
    //@         }
    //@         if some_reads(graph, *table.class_of, first_set, word) {
    //@             let q = choose|q: usize| #[trigger] first_set.contains(q) && graph.reads(*table.class_of, q, word, graph.accept);
    //@             assert(from_seed(graph, seq![graph.start], q));
    //@             reads_from_before(graph, *table.class_of, graph.start, q, word, graph.accept);
    //@         }
    //@     }
    //@ }
    true
}

//@ verus! {
//@ /// `next` answers the same whenever it is asked about the same state.
//@ #[verifier::prophetic]
//@ pub open spec fn repeatable<S, N: Fn(&S) -> Option<Vec<S>>>(next: N) -> bool {
//@     forall|s: S, x: Option<Vec<S>>, y: Option<Vec<S>>|
//@         #[trigger] next.ensures((&s,), x) && #[trigger] next.ensures((&s,), y) ==> x == y
//@ }
//@ /// One step from `s` to `t`.
//@ #[verifier::prophetic]
//@ pub open spec fn leads<S, N: Fn(&S) -> Option<Vec<S>>>(next: N, s: S, t: S) -> bool {
//@     exists|out: Vec<S>| #[trigger] next.ensures((&s,), Some(out)) && out@.contains(t)
//@ }
//@ /// A run of the state machine.
//@ #[verifier::prophetic]
//@ pub open spec fn is_run<S, N: Fn(&S) -> Option<Vec<S>>>(next: N, first: S, run: Seq<S>) -> bool {
//@     &&& run.len() > 0
//@     &&& run[0] == first
//@     &&& forall|i: int| 0 <= i < run.len() - 1 ==> leads(next, #[trigger] run[i], run[i + 1])
//@ }
//@ /// No state of the run is bad.
//@ #[verifier::prophetic]
//@ pub open spec fn all_good<S, B: Fn(&S) -> bool>(bad: B, run: Seq<S>) -> bool {
//@     forall|at: int| 0 <= at < run.len() ==> bad.ensures((&#[trigger] run[at],), false)
//@ }
//@ /// What the loop below has seen of one state.
//@ #[verifier::prophetic]
//@ pub open spec fn kept<S, N: Fn(&S) -> Option<Vec<S>>, B: Fn(&S) -> bool>(next: N, bad: B, states: Seq<&S>, s: S) -> bool {
//@     &&& bad.ensures((&s,), false)
//@     &&& exists|out: Vec<S>| #[trigger] next.ensures((&s,), Some(out))
//@         && forall|j: int| 0 <= j < out@.len() ==> held(states, #[trigger] out@[j])
//@ }
//@ pub open spec fn held<S>(states: Seq<&S>, s: S) -> bool {
//@     exists|i: int| 0 <= i < states.len() && *(#[trigger] states[i]) == s
//@ }
//@ proof fn runs_stay<S, N: Fn(&S) -> Option<Vec<S>>, B: Fn(&S) -> bool>(next: N, bad: B, states: Seq<&S>, run: Seq<S>, at: int)
//@     requires repeatable(next), 0 <= at < run.len(), is_run(next, run[0], run), held(states, run[0]),
//@         forall|i: int| 0 <= i < states.len() ==> kept(next, bad, states, *(#[trigger] states[i])),
//@     ensures held(states, run[at]), bad.ensures((&run[at],), false),
//@     decreases at,
//@ {
//@     if at > 0 {
//@         runs_stay(next, bad, states, run, at - 1);
//@         let s = run[at - 1];
//@         let i = choose|i: int| 0 <= i < states.len() && *(#[trigger] states[i]) == s;
//@         assert(kept(next, bad, states, *states[i]));
//@         assert(leads(next, run[at - 1], run[at - 1 + 1]));
//@     }
//@     let i = choose|i: int| 0 <= i < states.len() && *(#[trigger] states[i]) == run[at];
//@     assert(kept(next, bad, states, *states[i]));
//@ }
//@ }

/// Whether `states` shows that no run from `first` ever meets a bad state.
/// Returns the number of steps looked at.
///
/// `next` gives every state that can follow, or `None` when it cannot tell. It has
/// to give the same answer each time, and `known` may only say yes to a member of
/// `states`.
//@ #[verus_spec(r =>
//@     requires
//@         repeatable(next),
//@         forall|s: &S| #[trigger] known.requires((s,)),
//@         forall|s: &S| #[trigger] next.requires((s,)),
//@         forall|s: &S| #[trigger] bad.requires((s,)),
//@         forall|s: S| #[trigger] known.ensures((&s,), true) ==> held(states@, s),
//@     ensures r is Some ==> forall|run: Seq<S>| #[trigger] is_run(next, *first, run) ==> all_good(bad, run),
//@ )]
pub fn never_bad<S, K, N, B>(first: &S, states: &[&S], known: K, next: N, bad: B) -> Option<usize>
where
    K: Fn(&S) -> bool,
    N: Fn(&S) -> Option<Vec<S>>,
    B: Fn(&S) -> bool,
{
    if !known(first) {
        return None;
    }
    let mut steps: usize = 0;
    let mut i = 0;
    //@ #[verus_spec(
    //@     invariant i <= states@.len(),
    //@         forall|s: &S| #[trigger] known.requires((s,)),
    //@         forall|s: &S| #[trigger] next.requires((s,)),
    //@         forall|s: &S| #[trigger] bad.requires((s,)),
    //@         forall|s: S| #[trigger] known.ensures((&s,), true) ==> held(states@, s),
    //@         forall|q: int| 0 <= q < i ==> kept(next, bad, states@, *(#[trigger] states@[q])),
    //@     decreases states@.len() - i,
    //@ )]
    while i < states.len() {
        if bad(states[i]) {
            return None;
        }
        let out = next(states[i])?;
        let mut j = 0;
        //@ #[verus_spec(
        //@     invariant j <= out@.len(),
        //@         forall|s: &S| #[trigger] known.requires((s,)),
        //@         forall|s: S| #[trigger] known.ensures((&s,), true) ==> held(states@, s),
        //@         forall|q: int| 0 <= q < j ==> held(states@, #[trigger] out@[q]),
        //@     decreases out@.len() - j,
        //@ )]
        while j < out.len() {
            if !known(&out[j]) {
                return None;
            }
            j += 1;
        }
        steps = steps.saturating_add(out.len());
        i += 1;
    }
    //@ proof! {
    //@     assert forall|run: Seq<S>| #[trigger] is_run(next, *first, run) implies all_good(bad, run) by {
    //@         assert forall|at: int| 0 <= at < run.len() implies bad.ensures((&#[trigger] run[at],), false) by {
    //@             runs_stay(next, bad, states@, run, at);
    //@         }
    //@     }
    //@ }
    Some(steps)
}
