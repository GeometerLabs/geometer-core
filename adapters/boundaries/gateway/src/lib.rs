//! Protocol gateways (architecture §7.1 "Protocol client/proxy" layer): run
//! inside the trial network in front of a service, forward traffic
//! unchanged, and emit typed observations of what the traffic meant.

pub mod control;
pub mod double;
pub mod hgw;
pub mod http;
pub mod model;
pub mod obs;
pub mod pgwire;
pub mod proxy;
pub mod shape;
pub mod sql;
pub mod tls;
pub mod track;
