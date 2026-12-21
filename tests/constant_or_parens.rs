//! A constant written `FLAG = (a or b)` keeps its parentheses in the emitted file.

use roundhouse::ingest::ingest_library_classes;
use roundhouse::App;


/// `FLAG = (a or b)` written bare is `(FLAG = a) or b`: the constant would hold `a`.
#[test]
fn a_constant_holding_an_or_expression_keeps_its_parentheses() {
    let out = emitted_of("module Probe\n  FLAG = (ENV.key?(\"A\") or ENV.key?(\"B\"))\nend\n");
    assert!(out.contains("FLAG = (ENV.key?(\"A\") or ENV.key?(\"B\"))"), "{out}");
}

fn emitted_of(source: &str) -> String {
    let classes = ingest_library_classes(source.as_bytes(), "test.rb").expect("ingest");
    let mut app = App::new();
    for lc in classes {
        app.library_classes.push(lc);
    }
    roundhouse::emit::ruby::emit_library(&app)
        .into_iter()
        .filter(|f| f.path.extension().is_some_and(|e| e == "rb"))
        .map(|f| f.content)
        .collect::<Vec<_>>()
        .join("\n")
}
