//! Environments (architecture §6, plan R3): planning from project evidence,
//! Testcontainers-backed provisioning on a trial-owned network, and a reset
//! barrier that publishes verified receipts. Provisioning, reset,
//! observation and control are separate capabilities; this crate provides
//! the first two and says so per service.

pub mod agents;
pub mod derive;
pub mod gateway;
pub mod images;
pub mod inplace;
pub mod plan;
pub mod recipes;
pub mod runtime;
pub mod tls;
pub mod tools;
pub mod workload;
