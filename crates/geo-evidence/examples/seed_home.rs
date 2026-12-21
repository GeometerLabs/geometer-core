//! Writes a small evidence ledger into a Geometer home (`<home>/evidence`), through the real ledger, so a
//! release check has something to export with the installed `geo prove export`. It is a test aid: the entries
//! are labelled as made for a release check, and it is not part of any shipped program.
//!
//!     cargo run -q -p geo-evidence --example seed_home -- HOME [ENTRIES]

use geo_contracts::EvidenceKind;
use geo_evidence::{Ledger, NewEntry};
use std::path::PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    let home = PathBuf::from(args.next().expect("usage: seed_home HOME [ENTRIES]"));
    let n: u32 = args.next().map_or(12, |v| v.parse().expect("ENTRIES is a number"));
    let ledger = Ledger::open(&home.join("evidence")).expect("open the ledger");
    let kinds = [
        (EvidenceKind::ObservedFact, "Note"),
        (EvidenceKind::GuardDecision, "GuardDecision"),
        (EvidenceKind::Approval, "Approval"),
        (EvidenceKind::ProviderReceipt, "ProviderReceipt"),
    ];
    for i in 1..=n {
        let (kind, body_type) = kinds[(i as usize - 1) % kinds.len()];
        let body = format!("{{\"n\":{i},\"made_for\":\"a release check of the standalone verifier\"}}");
        let mut e = NewEntry::new(kind, &format!("act-{i}"), body_type, body);
        if i % 3 == 2 {
            e = e.payload(format!("{{\"order\":\"o-{i}\",\"amount\":\"{i}0.00\"}}").into_bytes());
        }
        ledger.append("acme", e).expect("append an entry");
    }
    println!("{n} entries written to {}", home.join("evidence").display());
}
