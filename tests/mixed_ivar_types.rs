#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
#[path = "support/mixed_ivar_app.rs"]
mod mixed_ivar_app;

use roundhouse::project::BuildTarget;

fn assert_files(target: BuildTarget, files: &[(&str, &[&str])]) {
    let (emitted, errors) = mixed_ivar_app::probe_app().emit(target);
    assert!(errors.is_empty(), "{errors:?}");
    for (path, lines) in files {
        let text = std::fs::read_to_string(emitted.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        for line in *lines {
            assert!(text.contains(line), "{path}: no `{line}` in:\n{text}");
        }
    }
}

#[test]
fn cruby_answers() {
    let run = mixed_ivar_app::probe_app().run_ruby("p Widget.tag_answers\n");
    run.assert_passes();
    assert_eq!(run.stdout.lines().last(), Some(mixed_ivar_app::ANSWERS), "{}", run.stdout);
}

#[test]
fn kotlin_declares_the_open_type_and_casts_a_narrowed_read() {
    assert_files(BuildTarget::Kotlin, &[
        ("src/main/kotlin/app/models/Widget.kt", &[
            "var nameTag: Any? = null",
            "var state: Any? = null",
            "var steady: String = \"\"",
            "var factor: Any? = null",
            "this.nameTag = 2L\n        return (nameTag as Long)",
            "return (nameTag as Long) + 1L",
            "\"tag=${nameTag}\"",
        ]),
        ("src/main/kotlin/app/controllers/ProbesController.kt", &["var tag: Any? = null", "Probes.show((tag as String)", "Probes.count((tag as Long)"]),
        ("src/main/kotlin/app/controllers/ApplicationController.kt", &["var boss: Any? = null"]),
    ]);
}

#[test]
fn swift_declares_the_open_type_and_casts_a_narrowed_read() {
    assert_files(BuildTarget::Swift, &[
        ("Sources/App/app/models/Widget.swift", &[
            "var nameTag: Any? = nil",
            "var state: Any? = nil",
            "var steady: String = \"\"",
            "var rate: Any? = nil",
            "var factor: Double = 0.0",
            "let __rhRet = 2\n            self.nameTag = __rhRet\n            return __rhRet",
            "return (nameTag as! Int) + 1",
        ]),
        ("Sources/App/app/controllers/ProbesController.swift", &["var tag: Any? = nil", "Probes.show((tag as! String)", "Probes.count((tag as! Int)"]),
        ("Sources/App/app/controllers/ApplicationController.swift", &["var boss: Any? = nil"]),
    ]);
}

#[test]
fn csharp_declares_the_open_type_and_casts_a_narrowed_read() {
    assert_files(BuildTarget::CSharp, &[
        ("app/models/Widget.cs", &[
            "object? NameTag { get; set; } = null;",
            "object? State { get; set; } = null;",
            "string Steady { get; set; } = \"\";",
            "object? Rate { get; set; } = null;",
            "double Factor { get; set; } = 0.0;",
            "var __rhRet = 2L;\n        this.NameTag = __rhRet;\n        return __rhRet;",
            "return ((long)NameTag!) + 1L;",
        ]),
        ("app/controllers/ProbesController.cs", &["object? Tag { get; set; } = null;", "Probes.Show(((string)Tag!)", "Probes.Count(((long)Tag!)"]),
        ("app/controllers/ApplicationController.cs", &["object? Boss { get; set; } = null;"]),
    ]);
}
