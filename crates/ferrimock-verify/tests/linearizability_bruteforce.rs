#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

use std::collections::BTreeMap;

use ferrimock_verify::linearizability::{
    CasOp, CasResp, CrudOp, CrudResp, CrudSpec, IdempotencyOp, IdempotencyResp, IdempotencySpec,
    LinearizabilityConfig, LinearizabilityOutcome, OptimisticCasSpec, PendingOp, SequentialSpec,
    TimedOp, check_linearizability, check_linearizability_with_pending,
};
use proptest::prelude::*;

type Ops<S> = Vec<TimedOp<<S as SequentialSpec>::Input, <S as SequentialSpec>::Output>>;
type Lost<S> = Vec<PendingOp<<S as SequentialSpec>::Input>>;

/// Tries every order of every subset of the pending operations, without
/// partitioning, memoization or pruning. `replies` lists the responses a lost
/// request might have got.
struct BruteForce<'a, S: SequentialSpec> {
    spec: &'a S,
    ops: &'a Ops<S>,
    lost: &'a Lost<S>,
    replies: &'a [S::Output],
}

impl<S: SequentialSpec> BruteForce<'_, S>
where
    S::PartitionKey: Ord,
{
    fn is_linearizable(&self) -> bool {
        self.extend(
            &mut vec![false; self.ops.len() + self.lost.len()],
            &BTreeMap::new(),
        )
    }

    fn extend(&self, done: &mut [bool], states: &BTreeMap<S::PartitionKey, S::State>) -> bool {
        let waiting: Vec<usize> = (0..self.ops.len()).filter(|i| !done[*i]).collect();
        if waiting.is_empty() {
            return true;
        }
        let first_return = waiting.iter().map(|i| self.ops[*i].ret_ns).min().unwrap();
        for i in 0..done.len() {
            if done[i] {
                continue;
            }
            let (call, input, replies) = if let Some(op) = self.ops.get(i) {
                (op.call_ns, &op.input, std::slice::from_ref(&op.output))
            } else {
                let op = &self.lost[i - self.ops.len()];
                (op.call_ns, &op.input, self.replies)
            };
            if call > first_return {
                continue;
            }
            let key = self.spec.partition_key(input);
            let state = states
                .get(&key)
                .cloned()
                .unwrap_or_else(|| self.spec.init());
            for reply in replies {
                let Some(next) = self.spec.step(&state, input, reply) else {
                    continue;
                };
                let mut states = states.clone();
                states.insert(key.clone(), next);
                done[i] = true;
                let found = self.extend(done, &states);
                done[i] = false;
                if found {
                    return true;
                }
            }
        }
        false
    }
}

type Timed<I, O> = (u64, u64, bool, I, O);

fn history<S: SequentialSpec>(raw: Vec<Timed<S::Input, S::Output>>) -> (Ops<S>, Lost<S>) {
    let (mut ops, mut lost) = (Vec::new(), Vec::new());
    for (idx, (call_ns, length, is_lost, input, output)) in raw.into_iter().enumerate() {
        let op_id = u32::try_from(idx).unwrap();
        let client_id = u16::try_from(idx).unwrap();
        if is_lost {
            lost.push(PendingOp {
                op_id,
                client_id,
                call_ns,
                input,
            });
        } else {
            ops.push(TimedOp {
                op_id,
                client_id,
                call_ns,
                ret_ns: call_ns + length,
                input,
                output,
            });
        }
    }
    (ops, lost)
}

/// `exact` is off where the specification over-approximates a lost operation;
/// then only the direction that would accuse a correct server is checked.
fn agrees_with_brute_force<S: SequentialSpec>(
    spec: &S,
    raw: Vec<Timed<S::Input, S::Output>>,
    replies: &[S::Output],
    exact: bool,
) -> Result<(), TestCaseError>
where
    S::PartitionKey: Ord,
{
    let (ops, lost) = history::<S>(raw);
    let brute = |ops: &Ops<S>| {
        BruteForce {
            spec,
            ops,
            lost: &lost,
            replies,
        }
        .is_linearizable()
    };
    let expected = brute(&ops);
    let cfg = LinearizabilityConfig::default();
    match check_linearizability_with_pending(spec, &ops, &lost, &cfg) {
        LinearizabilityOutcome::Linearizable { witness_order } => {
            prop_assert!(expected || !exact, "accepted: {ops:?} {lost:?}");
            prop_assert!(ops.iter().all(|op| witness_order.contains(&op.op_id)));
            let position = |id: u32| witness_order.iter().position(|w| *w == id);
            for a in &ops {
                for b in &ops {
                    let precedes = a.ret_ns < b.call_ns;
                    prop_assert!(!precedes || position(a.op_id) < position(b.op_id));
                }
            }
        }
        LinearizabilityOutcome::NonLinearizable { minimal_ops, .. } => {
            prop_assert!(!expected, "rejected: {ops:?} {lost:?}");
            let kept: Ops<S> = ops
                .iter()
                .filter(|op| minimal_ops.contains(&op.op_id))
                .cloned()
                .collect();
            prop_assert!(!brute(&kept), "minimal set does not fail: {minimal_ops:?}");
        }
        LinearizabilityOutcome::Unknown { .. } => prop_assert!(false, "undecided: {ops:?}"),
    }
    Ok(())
}

fn timed<I: std::fmt::Debug, O: std::fmt::Debug>(
    op: impl Strategy<Value = (I, O)>,
) -> impl Strategy<Value = Vec<Timed<I, O>>> {
    let entry = (0u64..14, 0u64..14, prop::bool::weighted(0.15), op)
        .prop_map(|(call, length, lost, (i, o))| (call, length, lost, i, o));
    prop::collection::vec(entry, 1..7)
}

fn text(choices: &'static [&'static str]) -> impl Strategy<Value = String> {
    prop::sample::select(choices).prop_map(str::to_string)
}

fn status(choices: &'static [u16]) -> impl Strategy<Value = u16> {
    prop::sample::select(choices)
}

fn crud_op() -> impl Strategy<Value = (CrudOp, CrudResp)> {
    (
        text(&["k1", "k1", "k1", "k2"]),
        text(&["a", "b"]),
        0..5u8,
        prop::bool::ANY,
    )
        .prop_flat_map(|(key, value, kind, shows)| {
            let entity = "e".to_string();
            let seen = shows.then(|| value.clone());
            let (input, statuses, value): (_, &'static [u16], _) = match kind {
                0 => (CrudOp::Create { entity, key, value }, &[201, 409], None),
                1 => (CrudOp::Put { entity, key, value }, &[200], None),
                2 => (CrudOp::Patch { entity, key, value }, &[200, 404], None),
                3 => (CrudOp::Delete { entity, key }, &[204, 404], None),
                _ => (CrudOp::Get { entity, key }, &[200], seen),
            };
            status(statuses).prop_map(move |status| {
                (
                    input.clone(),
                    CrudResp {
                        status,
                        value: value.clone(),
                    },
                )
            })
        })
}

fn idempotency_op() -> impl Strategy<Value = (IdempotencyOp, IdempotencyResp)> {
    (
        text(&["k1", "k1", "k1", "k2"]),
        0..2u64,
        text(&["r1", "r2"]),
        status(&[201, 200, 409, 422, 429]),
    )
        .prop_map(|(idempotency_key, payload_hash, id, status)| {
            let input = IdempotencyOp {
                endpoint: "/orders".to_string(),
                idempotency_key,
                payload_hash,
            };
            let resource_id = (status < 300).then_some(id);
            (
                input,
                IdempotencyResp {
                    status,
                    resource_id,
                },
            )
        })
}

fn cas_op() -> impl Strategy<Value = (CasOp, CasResp)> {
    let tag = || text(&["e0", "e1", "e2"]);
    (
        text(&["k1", "k1", "k1", "k2"]),
        prop::bool::weighted(0.4),
        tag(),
        tag(),
        status(&[200, 200, 412]),
    )
        .prop_map(|(key, is_read, expected, now, status)| {
            let entity = "e".to_string();
            if is_read {
                let input = CasOp::Read {
                    entity,
                    key,
                    if_none_match: None,
                };
                (
                    input,
                    CasResp {
                        status: 200,
                        etag: Some(now),
                    },
                )
            } else {
                let input = CasOp::Write {
                    entity,
                    key,
                    if_match: Some(expected),
                    new_etag: None,
                };
                (
                    input,
                    CasResp {
                        status,
                        etag: Some(now),
                    },
                )
            }
        })
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: ProptestConfig::default().cases.max(20_000),
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn crud_histories_match_brute_force(raw in timed(crud_op())) {
        let replies = [200, 201, 204].map(|status| CrudResp { status, value: None });
        agrees_with_brute_force(&CrudSpec, raw, &replies, true)?;
    }

    #[test]
    fn idempotency_histories_match_brute_force(raw in timed(idempotency_op())) {
        let mut replies = Vec::new();
        for status in [200, 201] {
            for id in ["r1", "r2", "r3"] {
                replies.push(IdempotencyResp { status, resource_id: Some(id.to_string()) });
            }
        }
        agrees_with_brute_force(&IdempotencySpec, raw, &replies, true)?;
    }

    #[test]
    fn cas_histories_match_brute_force(raw in timed(cas_op())) {
        let exact = raw.iter().all(|(_, _, lost, _, _)| !lost);
        let replies = ["e0", "e1", "e2", "e3"]
            .map(|tag| CasResp { status: 200, etag: Some(tag.to_string()) });
        let spec = OptimisticCasSpec::with_initial_etag("e0");
        agrees_with_brute_force(&spec, raw, &replies, exact)?;
    }
}

fn put(op_id: u32, key: &str, value: &str, call_ns: u64, ret_ns: u64) -> TimedOp<CrudOp, CrudResp> {
    TimedOp {
        op_id,
        client_id: 1,
        call_ns,
        ret_ns,
        input: CrudOp::Put {
            entity: "e".into(),
            key: key.into(),
            value: value.into(),
        },
        output: CrudResp {
            status: 200,
            value: None,
        },
    }
}

fn read(
    op_id: u32,
    key: &str,
    value: &str,
    call_ns: u64,
    ret_ns: u64,
) -> TimedOp<CrudOp, CrudResp> {
    TimedOp {
        op_id,
        client_id: 2,
        call_ns,
        ret_ns,
        input: CrudOp::Get {
            entity: "e".into(),
            key: key.into(),
        },
        output: CrudResp {
            status: 200,
            value: Some(value.into()),
        },
    }
}

fn minimal_ops(ops: &[TimedOp<CrudOp, CrudResp>]) -> Vec<u32> {
    match check_linearizability(&CrudSpec, ops, &LinearizabilityConfig::default()) {
        LinearizabilityOutcome::NonLinearizable { minimal_ops, .. } => minimal_ops,
        other => panic!("expected a violation, got {other:?}"),
    }
}

#[test]
fn a_stale_read_is_shown_with_the_write_it_returned_and_one_that_replaced_it() {
    let mut ops: Vec<_> = (0..100u32)
        .map(|i| {
            put(
                i,
                "k",
                &format!("v{i}"),
                u64::from(i) * 10,
                u64::from(i) * 10 + 5,
            )
        })
        .collect();
    ops.push(read(100, "k", "v0", 2_000, 2_005));
    let minimal = minimal_ops(&ops);
    assert_eq!(minimal.len(), 3, "{minimal:?}");
    assert!(minimal.contains(&0) && minimal.contains(&100));
}

#[test]
fn a_value_from_a_write_still_running_is_not_the_conflict() {
    // #1 reads what #0 is still writing; the conflict is #3 going back to "a".
    let ops = [
        put(4, "k", "a", 0, 5),
        put(0, "k", "b", 10, 90),
        read(1, "k", "b", 20, 30),
        read(3, "k", "a", 40, 50),
    ];
    let minimal = minimal_ops(&ops);
    assert!(minimal.contains(&3), "{minimal:?}");
    assert_eq!(minimal.len(), 4, "{minimal:?}");
}

#[test]
fn an_undecidable_partition_does_not_hide_a_violation() {
    let mut ops: Vec<_> = (0..24u32)
        .map(|i| put(i, "hard", &format!("v{i}"), 0, 100))
        .collect();
    ops.push(read(24, "hard", "never written", 200, 210));
    let undecided = check_linearizability(&CrudSpec, &ops, &LinearizabilityConfig::default());
    assert!(
        matches!(undecided, LinearizabilityOutcome::Unknown { .. }),
        "{undecided:?}"
    );
    ops.push(read(25, "easy", "ghost", 200, 210));
    assert_eq!(minimal_ops(&ops), [25]);
}

#[test]
fn a_lost_write_may_surface_late_but_not_before_it_was_sent() {
    let lost = |call_ns| {
        [PendingOp {
            op_id: 9,
            client_id: 9,
            call_ns,
            input: CrudOp::Put {
                entity: "e".into(),
                key: "k".into(),
                value: "late".into(),
            },
        }]
    };
    let ops = [
        put(0, "k", "a", 0, 5),
        read(1, "k", "a", 100, 105),
        read(2, "k", "late", 200, 205),
    ];
    let check = |call_ns| {
        let cfg = LinearizabilityConfig::default();
        check_linearizability_with_pending(&CrudSpec, &ops, &lost(call_ns), &cfg)
    };
    assert!(matches!(
        check(10),
        LinearizabilityOutcome::Linearizable { .. }
    ));
    assert!(matches!(
        check(300),
        LinearizabilityOutcome::NonLinearizable { .. }
    ));
}

#[test]
fn a_write_repeating_the_current_value_may_still_be_the_last_one() {
    let ops = [
        put(0, "k", "a", 0, 1),
        put(1, "k", "b", 2, 9),
        put(2, "k", "a", 2, 9),
        read(3, "k", "a", 10, 11),
    ];
    let outcome = check_linearizability(&CrudSpec, &ops, &LinearizabilityConfig::default());
    assert_eq!(
        outcome,
        LinearizabilityOutcome::Linearizable {
            witness_order: vec![0, 1, 2, 3]
        }
    );
}
