//! The Ruby half of `support/keyword_splat_beside_keywords.rs`.

use super::keyword_splat_beside_keywords_contract as contract;

#[test]
fn explicit_keywords_beside_a_splat_stay_keywords_in_a_body_with_a_model_query() {
    let run = contract::overlay().run_ruby(contract::SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout, contract::EXPECTED);
    let emitted = std::fs::read_to_string(run.emitted.join("app/models/launcher.rb")).unwrap();
    assert!(emitted.contains("create(run.id, **{ command: \"sh\", cwd: run.name"), "{emitted}");
}
