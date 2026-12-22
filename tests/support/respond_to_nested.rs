//! One contract for `respond_to` arms registered from inside other code,
//! shared by the interpreted and native lanes (`respond_to_nested_arms.rs`,
//! `spinel_toolchain/respond_to_nested.rs`). `EXPECTED` is what
//! `respond_to_nested/oracle.rb` printed under actionpack 8.1.

pub const PROBES: &str = include_str!("respond_to_nested/probes_controller.rb");
pub const EXPECTED: &str = include_str!("respond_to_nested/expected.json");

pub const PROBE_ACTIONS: &[&str] = &[
    "in_block", "rescued", "first_wins", "registration_order", "conditional", "branch_beside",
    "none_registered", "two_conditionals", "arm_locals", "tx_local", "tx_action_local",
];

pub fn routes_for(actions: &[&str]) -> String {
    let mut out = String::from("  root \"articles#index\"\n");
    for a in actions {
        out.push_str(&format!("  match \"probes/{a}(.:format)\" => \"probes#{a}\", via: [:get, :post]\n"));
    }
    out
}

pub fn overlay() -> super::emit_and_run::Overlay {
    super::emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", &routes_for(PROBE_ACTIONS))
        .write("app/controllers/probes_controller.rb", PROBES)
}
