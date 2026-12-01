use std::process::Command;

use roundhouse::project::BuildTarget;

use super::{emit_and_run, forwarding_spinel_native};

fn cruby_stdout(source: &str, assertions: &str) -> String {
    let native = Command::new("ruby")
        .args(["-e", &format!("{source}\n{assertions}")])
        .output()
        .expect("run CRuby control");
    assert!(
        native.status.success(),
        "{}",
        String::from_utf8_lossy(&native.stderr)
    );
    String::from_utf8_lossy(&native.stdout).into_owned()
}

#[test]
#[ignore = "requires Spinel; run in its CI lane"]
fn spinel_native_keyword_splat_and_forwarding_shapes_match_cruby() {
    let expected = cruby_stdout(
        forwarding_spinel_native::SOURCE,
        forwarding_spinel_native::ASSERTIONS,
    );

    let run = emit_and_run::real_blog()
        .write("app/lib/forwarding_shapes.rb", forwarding_spinel_native::SOURCE)
        .run_spinel_slim(&[], forwarding_spinel_native::ASSERTIONS);
    run.assert_passes();
    assert_eq!(run.stdout, expected, "stderr={}", run.stderr);

    // Data.define subclass `super(..., **rest)` / `super(**kw)` stays refused
    // on Spinel because Spinel accepts unknown keywords where CRuby raises
    // `ArgumentError`. If this shape is ever admitted on Spinel again, execute
    // the unknown-keyword assertions so the divergence fails here.
    let data_expected = cruby_stdout(
        forwarding_spinel_native::DATA_SUPER_SOURCE,
        forwarding_spinel_native::DATA_SUPER_ASSERTIONS,
    );
    let (_, data_errors) = emit_and_run::real_blog()
        .write("app/lib/data_super.rb", forwarding_spinel_native::DATA_SUPER_SOURCE)
        .emit(BuildTarget::Spinel);
    if data_errors.is_empty() {
        let data_run = emit_and_run::real_blog()
            .write("app/lib/data_super.rb", forwarding_spinel_native::DATA_SUPER_SOURCE)
            .run_spinel_slim(&[], forwarding_spinel_native::DATA_SUPER_ASSERTIONS);
        data_run.assert_passes();
        assert_eq!(
            data_run.stdout, data_expected,
            "Spinel diverged from CRuby on Data.define super unknown keywords; stderr={}",
            data_run.stderr
        );
    }
    assert!(
        data_errors
            .iter()
            .any(|e| e.contains("keyword splat in ordinary super")),
        "expected Spinel to keep refusing Data.define super(**rest), got: {data_errors:?}"
    );

    // Shapes Spinel gets wrong stay refused on the Spinel target.
    for (source, needle) in [
        (
            forwarding_spinel_native::SPINEL_WRONG_ORDINARY_SUPER,
            "keyword splat in ordinary super",
        ),
        (
            forwarding_spinel_native::SPINEL_WRONG_FULL_SUPER,
            "full argument forwarding",
        ),
    ] {
        let (_, errors) = emit_and_run::real_blog()
            .write("app/lib/external_super_error.rb", source)
            .emit(BuildTarget::Spinel);
        assert!(
            errors.iter().any(|e| e.contains(needle)),
            "expected Spinel to keep refusing `{source}` with `{needle}`, got: {errors:?}"
        );
    }
}
