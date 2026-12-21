//! Reference semantics (plan R1): small, obviously-correct implementations
//! that later optimized components (DPOR, the rule compiler/evaluator) are
//! compared against. Nothing here is tuned for speed.

pub mod constraints;
pub mod history;
pub mod model;
