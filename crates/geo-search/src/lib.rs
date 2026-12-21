//! Controlled exploration (architecture §7.2–7.3, §10; plan R6).
//!
//! An adapter offers a decision before an operation takes effect (the
//! alternatives eligible now, with footprints and causality); the explorer
//! permits exactly one; the adapter acknowledges dispatch and later
//! settlement. The explorer searches those decisions from verified resets:
//! seeded random walks, bounded exhaustive depth-first search, and two
//! partial-order reductions (sleep sets; source-set DPOR with sleep sets)
//! that run only with adapter conformance evidence. The frontier is a
//! contract record, so a search resumes after a restart with its budget
//! consumption intact; reach is reported as explored decisions, unexplored
//! alternatives and exhausted budgets, never as a share of all behaviour.
//!
//! Pure: no runtime, transport, database or model. Live adapters implement
//! `explore::Adapter` over the protocol envelopes.
//!
//! - `offer`: eligibility of an offered decision.
//! - `choice`: faults, timer expiries and data values as alternatives (R7).
//! - `ledger`: permits, dispatch, settlement and adapter nonconformance.
//! - `dependence`: conservative dependence (unknown/predicate footprints,
//!   order-sensitive monitors) and footprint coverage.
//! - `explore`: the explorer, strategies, frontier and reach.
//! - `conformance`: the checks an adapter passes before reductions trust it.

pub mod choice;
pub mod conformance;
pub mod dependence;
pub mod explore;
pub mod ledger;
pub mod offer;
pub mod rng;

pub use dependence::{Dependence, Evidence, Monitor};
pub use explore::{Adapter, Config, End, Explorer, Trial, permits_for};
