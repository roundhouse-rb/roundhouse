//! Active Support's `Hash#extract!` on the native binary: the shared
//! contract (`tests/support/hash_extract_bang.rs`) compiled by Spinel,
//! where no runtime reopens Hash and the call raised NoMethodError until
//! it went through `ActiveSupport.hash_extract!`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/hash_extract_bang.rs"]
mod contract;

#[test]
#[ignore = "requires the Spinel toolchain"]
fn native_extract_matches_rails() {
    let run = emit_and_run::real_blog()
        .write("app/models/extract_probe.rb", contract::SOURCE)
        .run_spinel_with_db(contract::CASES);
    run.assert_passes();
    assert_eq!(run.stdout, contract::EXPECTED);
    let emitted = std::fs::read_to_string(run.emitted.join("app/models/extract_probe.rb")).expect("emitted probe");
    contract::assert_lowered(&emitted);
}
