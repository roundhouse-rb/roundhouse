//! The native half of `support/keyword_splat_beside_keywords.rs`.

use super::keyword_splat_beside_keywords_contract as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn explicit_keywords_beside_a_splat_stay_keywords_in_a_body_with_a_model_query_natively() {
    let run = contract::overlay().run_spinel_with_db(contract::SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout, contract::EXPECTED);
}
