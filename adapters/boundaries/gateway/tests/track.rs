//! Transaction semantics from synthetic wire sequences (Q09/Q10 at the
//! decoder level; live Postgres tests exercise the same paths end to end).

use geo_gateway::pgwire::{Msg, encode_parse, encode_query};
use geo_gateway::track::{Ev, Outcome, Tracker};

fn cc(tag: &str) -> Msg {
    let mut b = tag.as_bytes().to_vec();
    b.push(0);
    Msg::tagged(b'C', b)
}
fn rfq(s: u8) -> Msg {
    Msg::tagged(b'Z', vec![s])
}
fn err(code: &str) -> Msg {
    let mut b = vec![b'C'];
    b.extend_from_slice(code.as_bytes());
    b.push(0);
    b.push(0);
    Msg::tagged(b'E', b)
}
fn bind(stmt: &str) -> Msg {
    let mut b = format!("\0{stmt}\0").into_bytes();
    b.extend_from_slice(&0i16.to_be_bytes());
    b.extend_from_slice(&0i16.to_be_bytes());
    b.extend_from_slice(&0i16.to_be_bytes());
    Msg::tagged(b'B', b)
}
fn exec() -> Msg {
    let mut b = b"\0".to_vec();
    b.extend_from_slice(&0i32.to_be_bytes());
    Msg::tagged(b'E', b)
}
fn sync() -> Msg {
    Msg::tagged(b'S', vec![])
}

fn stmts(evs: &[Ev]) -> Vec<(String, Outcome)> {
    evs.iter()
        .filter_map(|e| match e {
            Ev::Stmt(s) => Some((s.info.verb.clone(), s.outcome)),
            _ => None,
        })
        .collect()
}

#[test]
fn autocommit_statement_commits_at_ready_for_query() {
    let mut t = Tracker::new();
    t.frontend(&encode_query("UPDATE stock SET units = units - 1 WHERE sku = 'a'"));
    t.backend(&cc("UPDATE 1"));
    assert!(t.drain().is_empty(), "not an effect before ReadyForQuery");
    t.backend(&rfq(b'I'));
    let evs = t.drain();
    assert_eq!(stmts(&evs), vec![("update".into(), Outcome::Committed)]);
    let Ev::Stmt(s) = &evs[0] else { panic!() };
    assert_eq!(s.rows, Some(1));
}

#[test]
fn rolled_back_transaction_never_commits_its_statements() {
    // Q09
    let mut t = Tracker::new();
    for (q, tag, st) in [
        ("BEGIN", "BEGIN", b'T'),
        ("UPDATE stock SET units = 0 WHERE sku = 'a'", "UPDATE 1", b'T'),
        ("ROLLBACK", "ROLLBACK", b'I'),
    ] {
        t.frontend(&encode_query(q));
        t.backend(&cc(tag));
        t.backend(&rfq(st));
    }
    let evs = t.drain();
    // BEGIN marks the transaction's start; it is not one of its effects.
    assert_eq!(stmts(&evs), vec![("begin".into(), Outcome::Completed), ("update".into(), Outcome::Completed)]);
    assert!(
        matches!(evs.last(), Some(Ev::TxnEnd { outcome: Outcome::Aborted, statements, .. }) if statements.len() == 1)
    );
}

#[test]
fn commit_of_a_failed_transaction_is_an_abort() {
    let mut t = Tracker::new();
    t.frontend(&encode_query("BEGIN"));
    t.backend(&cc("BEGIN"));
    t.backend(&rfq(b'T'));
    t.frontend(&encode_query("INSERT INTO orders (sku) VALUES ('a')"));
    t.backend(&cc("INSERT 0 1"));
    t.backend(&rfq(b'T'));
    t.frontend(&encode_query("INSERT INTO orders (sku) VALUES (NULL)"));
    t.backend(&err("23502"));
    t.backend(&rfq(b'E'));
    t.frontend(&encode_query("COMMIT"));
    t.backend(&cc("ROLLBACK"));
    t.backend(&rfq(b'I'));
    let evs = t.drain();
    assert!(matches!(evs.last(), Some(Ev::TxnEnd { outcome: Outcome::Aborted, .. })), "{evs:?}");
    assert_eq!(stmts(&evs)[2].1, Outcome::Failed);
}

#[test]
fn rollback_to_savepoint_undoes_later_statements_only() {
    let mut t = Tracker::new();
    for (q, tag) in [
        ("BEGIN", "BEGIN"),
        ("UPDATE a SET x = 1 WHERE id = 1", "UPDATE 1"),
        ("SAVEPOINT s1", "SAVEPOINT"),
        ("UPDATE a SET x = 2 WHERE id = 2", "UPDATE 1"),
        ("ROLLBACK TO SAVEPOINT s1", "ROLLBACK"),
        ("COMMIT", "COMMIT"),
    ] {
        t.frontend(&encode_query(q));
        t.backend(&cc(tag));
        t.backend(&rfq(b'T'));
    }
    let evs = t.drain();
    let undone: Vec<&Vec<u64>> = evs
        .iter()
        .filter_map(|e| match e {
            Ev::SavepointRollback { statements, .. } => Some(statements),
            _ => None,
        })
        .collect();
    assert_eq!(undone.len(), 1);
    assert_eq!(undone[0].len(), 1, "only the statement after the savepoint");
    match evs.last() {
        Some(Ev::TxnEnd { outcome: Outcome::Committed, statements, .. }) => {
            assert_eq!(statements.len(), 1, "the transaction commits only the surviving statement")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn multi_statement_simple_query_is_all_or_nothing() {
    let mut t = Tracker::new();
    t.frontend(&encode_query("UPDATE a SET x = 1 WHERE id = 1; UPDATE a SET x = 'bad' WHERE id = 2"));
    t.backend(&cc("UPDATE 1"));
    t.backend(&err("22P02"));
    t.backend(&rfq(b'I'));
    assert_eq!(stmts(&t.drain()), vec![("update".into(), Outcome::Aborted), ("update".into(), Outcome::Failed)]);
}

#[test]
fn extended_protocol_error_skips_until_sync_and_zero_rows_is_a_noop_commit() {
    let mut t = Tracker::new();
    t.frontend(&encode_parse("", "UPDATE a SET x = 1 WHERE id = $1", &[23]));
    t.frontend(&bind(""));
    t.frontend(&exec());
    t.frontend(&sync());
    t.backend(&Msg::tagged(b'1', vec![]));
    t.backend(&Msg::tagged(b'2', vec![]));
    t.backend(&cc("UPDATE 0"));
    t.backend(&rfq(b'I'));
    let evs = t.drain();
    let Ev::Stmt(s) = &evs[0] else { panic!() };
    assert_eq!((s.outcome, s.rows), (Outcome::Committed, Some(0)), "zero-row updates are preserved, not dropped");
}

#[test]
fn connection_loss_after_commit_is_unknown_and_before_is_aborted() {
    // Q10 at the decoder: COMMIT forwarded, no reply, connection gone.
    let mut t = Tracker::new();
    t.frontend(&encode_query("BEGIN"));
    t.backend(&cc("BEGIN"));
    t.backend(&rfq(b'T'));
    t.frontend(&encode_query("INSERT INTO charges (order_id) VALUES (1)"));
    t.backend(&cc("INSERT 0 1"));
    t.backend(&rfq(b'T'));
    t.frontend(&encode_query("COMMIT"));
    t.end();
    assert!(matches!(t.drain().last(), Some(Ev::TxnEnd { outcome: Outcome::Unknown, .. })));
    let mut t = Tracker::new();
    t.frontend(&encode_query("BEGIN"));
    t.backend(&cc("BEGIN"));
    t.backend(&rfq(b'T'));
    t.end();
    assert!(matches!(t.drain().last(), Some(Ev::TxnEnd { outcome: Outcome::Aborted, .. })));
}

#[test]
fn carrier_attributes_once_per_named_statement_and_is_stripped() {
    let mut t = Tracker::new();
    let replaced = t
        .frontend(&encode_parse("s1", "/*geo:action=a1*/ UPDATE a SET x = 1 WHERE id = $1", &[23]))
        .expect("rewritten");
    assert!(!String::from_utf8_lossy(&replaced.body).contains("geo:"));
    for _ in 0..2 {
        t.frontend(&bind("s1"));
        t.frontend(&exec());
        t.frontend(&sync());
        t.backend(&cc("UPDATE 1"));
        t.backend(&rfq(b'I'));
    }
    let actions: Vec<Option<String>> = t
        .drain()
        .into_iter()
        .filter_map(|e| match e {
            Ev::Stmt(s) => Some(s.action),
            _ => None,
        })
        .collect();
    assert_eq!(
        actions,
        vec![Some("a1".into()), None],
        "a reused prepared statement is never attributed to the earlier action"
    );
}
