//! `GEO_MODEL_CONSENT` gives consent per scope for one process (CI). Its own test binary:
//! it sets an environment variable, which no other test may observe.

use geo_models::*;

#[test]
fn the_environment_grants_the_named_scopes_only() {
    let spec = "openai:gpt-x@https://api.example.com/v1";
    let cfg = |scope| ProviderConfig {
        scope,
        hosted: Hosted { api_key: Some(keys::Secret::new("k-test-1234")), ..Hosted::default() },
        ..ProviderConfig::default()
    };
    assert!(build(spec, &cfg(Scope::Proposals)).is_err());
    // SAFETY: this binary has one test, and nothing else reads the environment meanwhile.
    unsafe { std::env::set_var("GEO_MODEL_CONSENT", "proposals") };
    assert!(build(spec, &cfg(Scope::Proposals)).is_ok());
    let e = build(spec, &cfg(Scope::Check)).err().unwrap();
    assert!(e.to_string().contains("GEO_MODEL_CONSENT=check"), "{e}");
    unsafe { std::env::set_var("GEO_MODEL_CONSENT", "check, proposals") };
    assert!(build(spec, &cfg(Scope::Check)).is_ok());
    assert_eq!(consent::check(None, Scope::Check, "x", false), Some(consent::Basis::Env));
    unsafe { std::env::set_var("GEO_MODEL_CONSENT", "nonsense") };
    assert!(build(spec, &cfg(Scope::Proposals)).is_err());
}
