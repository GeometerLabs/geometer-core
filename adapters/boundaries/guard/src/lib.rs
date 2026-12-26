//! Deployable Guard runtime (R15). See `docs/Explanation.md` section 20.

pub mod admin;
pub mod authority;
pub mod backup;
pub mod compile;
pub mod config;
pub mod engine;
pub mod evidence;
pub mod ledger_writer;
pub mod licence;
pub mod licence_keys;
pub mod notify;
pub mod oidc;
pub mod pins;
pub mod primitives;
pub mod receipt;
pub mod reconcile;
pub mod reload;
pub mod review;
pub mod selfcheck;
pub mod server;
pub mod stdio;
pub mod store;
pub mod supervise;
pub mod telemetry;
pub mod topology;
pub mod transport;
pub mod upstream;
pub mod util;
pub mod webhook;

pub use engine::{Evaluator, Guard, RuleEvaluator};
