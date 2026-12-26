#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
#[path = "support/jvm_accessor_app.rs"]
mod jvm_accessor_app;

use roundhouse::project::BuildTarget;

#[test]
fn cruby_answers() {
    let run = jvm_accessor_app::probe_app().run_ruby("p Widget.accessor_answers\n");
    run.assert_passes();
    assert_eq!(run.stdout.lines().last(), Some(jvm_accessor_app::ANSWERS), "{}", run.stdout);
}

#[test]
fn a_property_whose_accessor_a_method_takes_is_internal() {
    let (emitted, errors) = jvm_accessor_app::probe_app().emit(BuildTarget::Kotlin);
    assert!(errors.is_empty(), "{errors:?}");
    let read = |p: &str| std::fs::read_to_string(emitted.join("src/main/kotlin/app").join(p)).unwrap();
    let widget = read("models/Widget.kt");
    for name in ["label", "shade", "isOpen", "count", "name"] {
        assert!(widget.contains(&format!("    internal open var {name}: ")), "{name}:\n{widget}");
    }
    assert!(widget.contains("    open var note: "), "{widget}");
    let probes = read("controllers/ProbesController.kt");
    assert!(probes.contains("    internal open var label: ") && probes.contains("    open var from: "), "{probes}");
    let application = read("controllers/ApplicationController.kt");
    assert!(application.contains("    internal open var pal: "), "{application}");
}

#[test]
fn a_method_with_a_runtime_accessors_signature_is_refused() {
    let app = |body: &str| {
        emit_and_run::real_blog()
            .edit("app/models/article.rb", "length: { minimum: 10 }\n", &format!("length: {{ minimum: 10 }}\n\n{body}"))
            .emit(BuildTarget::Kotlin)
            .1
    };
    let errors = app("  def get_id\n    5\n  end\n");
    assert!(errors.iter().any(|e| e.contains("`Article#get_id` has the JVM signature")), "{errors:?}");
    let errors = app("  def get_errors\n    [\"a\"]\n  end\n");
    assert!(errors.iter().any(|e| e.contains("`Article#get_errors` has the JVM signature")), "{errors:?}");
    assert!(app("  def get_id\n    \"five\"\n  end\n").is_empty());
}
