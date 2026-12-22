//! `to_json` on a Float container that is no literal lowers to `ActiveSupport::JSON.encode_without_escape`
//! (as an untyped `to_json(escape: false)` does). Only the ruby family and spinel load that module, so a
//! strict target reports it the way it reports the module written by hand, instead of compiling a call
//! to nothing.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::project::BuildTarget;

const MODEL: &str = r#"class FloatPayload
  def self.walked
    h = { x: 1.5 }
    h[:y] = 2.5
    h.to_json
  end

  def self.unescaped
    h = { "a" => "<b>" }
    h.to_json(escape: false)
  end
end
"#;

fn overlay() -> emit_and_run::Overlay {
    emit_and_run::empty_app().write("app/models/float_payload.rb", MODEL)
}

#[test]
fn a_float_container_is_reported_on_strict_targets() {
    for target in [BuildTarget::Rust, BuildTarget::Go, BuildTarget::Typescript] {
        let (_, errors) = overlay().emit(target);
        let reported = errors.iter().filter(|e| e.contains("ActiveSupport::JSON is not available as a class/module value")).count();
        assert_eq!(reported, 1, "{target:?}: {errors:#?}");
    }
}

#[test]
fn a_float_container_and_an_unescaped_document_run_after_ruby_emission() {
    overlay()
        .run_ruby(
            "raise FloatPayload.walked unless FloatPayload.walked == '{\"x\":1.5,\"y\":2.5}'\n\
             raise FloatPayload.unescaped unless FloatPayload.unescaped == '{\"a\":\"<b>\"}'\n\
             puts \"ok\"\n",
        )
        .assert_passes();
}
