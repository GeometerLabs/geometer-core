//! The `stripe` dialect: a simulated Stripe, **modelled on Stripe's public documentation**. Its behaviour (form
//! bodies, error and list shapes, `Idempotency-Key`, refund rules) is data in `dialects/stripe.json`, run by
//! [`super::dialect`]. The seeded payments are the provider description's own (one copy, in the infer crate).

use serde_json::Value as J;

pub const NAME: &str = "stripe";

/// The accounts of the simulation: three payments, each with its charge.
pub fn seed() -> J {
    let d: J = serde_json::from_str(include_str!("../../../../discovery/infer/descriptions/stripe.json"))
        .expect("stripe description");
    d["seed"].clone()
}
