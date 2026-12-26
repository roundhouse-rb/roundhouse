#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
#[path = "support/false_or_default_app.rs"]
mod false_or_default_app;

use roundhouse::project::BuildTarget;

fn article(target: BuildTarget, path: &str) -> String {
    let (emitted, errors) = false_or_default_app::probe_app().emit(target);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::read_to_string(emitted.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn assert_holds(text: &str, lines: &[&str]) {
    for line in lines {
        assert!(text.contains(line), "no `{line}` in:\n{text}");
    }
}

#[test]
fn cruby_answers() {
    let run = false_or_default_app::probe_app().run_ruby("p Article.or_answers\n");
    run.assert_passes();
    assert_eq!(run.stdout.lines().last(), Some(false_or_default_app::ANSWERS), "{}", run.stdout);
}

#[test]
fn kotlin_tests_false_too() {
    assert_holds(&article(BuildTarget::Kotlin, "src/main/kotlin/app/models/Article.kt"), &[
        "return (rhTruthy(flag) ?: \"none\")",
        "return (rhTruthy(maybe(n)) ?: \"d\")",
        "return (rhTruthy(tri(n)) ?: true)",
        "v = rhTruthy(v) ?: \"filled\"",
        " > 1L || ",
    ]);
}

#[test]
fn swift_tests_false_too() {
    assert_holds(&article(BuildTarget::Swift, "Sources/App/app/models/Article.swift"), &[
        "return (RhBool.truthy(flag) ?? \"none\")",
        "return (RhBool.truthy(maybe(n)) ?? \"d\")",
        "return (RhBool.truthy(tri(n)) ?? true)",
        " > 1 as Any?) ?? \"d\")",
        "v = RhBool.truthy(v) ?? \"filled\"",
        " > 1 || ",
    ]);
}

#[test]
fn csharp_tests_false_too() {
    assert_holds(&article(BuildTarget::CSharp, "app/models/Article.cs"), &[
        "return (RhRuntime.Truthy(flag) ?? \"none\");",
        "return (RhRuntime.Truthy(Maybe(n)) ?? \"d\");",
        "return (RhRuntime.Truthy(Tri(n)) ?? true);",
        "return (RhRuntime.Truthy((object?)(",
        "v = RhRuntime.Truthy(v) ?? \"filled\";",
        " > 1L || ",
    ]);
}

#[test]
fn a_text_left_side_keeps_the_nil_coalesce() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit("app/models/article.rb", "length: { minimum: 10 }\n", "length: { minimum: 10 }\n\n  def heading\n    title || \"untitled\"\n  end\n")
        .emit(BuildTarget::Kotlin);
    assert!(errors.is_empty(), "{errors:?}");
    let text = std::fs::read_to_string(emitted.join("src/main/kotlin/app/models/Article.kt")).unwrap();
    assert!(text.contains("(this.title ?: \"untitled\")"), "{text}");
}
