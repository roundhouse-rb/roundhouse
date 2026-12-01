#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/forwarding_spinel_native.rs"]
mod forwarding_spinel_native;

use std::process::Command;

fn native_result(source: &str, script: &str, expected: &str) {
    let output = Command::new("ruby")
        .args(["-e", &format!("{source}; {script}")])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
}

#[test]
fn compiled_keyword_producers_preserve_identity_order_and_single_evaluation() {
    let source = r#"
class Counter
  def initialize; @calls = 0; end
  def produce(factor); @calls += 1; {factor: factor, offset: @calls}; end
  def calls; @calls; end
end
class Probe
  def self.target(a,b,factor:,offset: 0,**,&block)
    result = (a-b)*factor+offset
    block ? block.call(result) : result
  end
  def self.call(...); target(...); end
  def self.run
    kw = {factor: 3}
    Probe.call(11,4,**kw)
  end
  def self.positional
    kw = {factor: 3}
    begin
      Probe.call(11,4,kw)
    rescue ArgumentError
      "positional"
    end
  end
  def self.mixed
    counter = Counter.new
    result = Probe.call(11,4,offset: 6,**counter.produce(5),factor: 7,**counter.produce(3))
    result*10+counter.calls
  end
  def self.transformed
    kw = {factor: 3}
    Probe.call(11,4,**kw) { |r| r*2+1 }
  end
end
"#;
    // Without keyword provenance run is an arity error; treating a positional
    // hash as keywords changes positional; duplication/order errors change mixed.
    let script = "puts Probe.run; puts Probe.positional; puts Probe.mixed; puts Probe.transformed";
    let expected = "21\npositional\n232\n43\n";
    native_result(source, script, expected);
    let run = emit_and_run::real_blog()
        .write("app/lib/probe.rb", source)
        .run_ruby(script);
    run.assert_passes();
    assert_eq!(run.stdout, expected);
    let emitted = std::fs::read_to_string(run.emitted.join("app/models/probe.rb")).unwrap();
    assert!(emitted.contains("Probe.call(11, 4, **kw)"), "{emitted}");
    assert!(emitted.contains("Probe.call(11, 4, kw)"), "{emitted}");
}

#[test]
fn keyword_producer_projection_keeps_ordinary_lowering_and_super_contracts() {
    let source = r#"
class Parent
  def call(...); 11; end
end
class Child < Parent
  def call; kw = {factor: 3}; super(7,**kw); end
end
class Sink
  def target(a,b,factor:); (a-b)*factor; end
end
class Probe
  def self.run; helper=Sink.new; kw={factor:3}; helper.target(11,4,**kw); end
  def self.hash; kw={factor:3}; {**kw}; end
end
"#;
    let script = "puts Probe.run; puts Child.new.call; puts Probe.hash[:factor]";
    native_result(source, script, "21\n11\n3\n");
    let run = emit_and_run::real_blog()
        .write("app/lib/probe.rb", source)
        .run_ruby(script);
    run.assert_passes();
    assert_eq!(run.stdout, "21\n11\n3\n");
    let child = std::fs::read_to_string(run.emitted.join("app/models/child.rb")).unwrap();
    assert!(child.contains("super(7, **kw)"), "{child}");
    let ordinary = std::fs::read_to_string(run.emitted.join("app/models/probe.rb")).unwrap();
    assert!(
        ordinary.contains("helper.target(11, 4, **kw)"),
        "{ordinary}"
    );
    let (neutral, errors) = emit_and_run::real_blog()
        .write("app/lib/probe.rb", source)
        .emit_target_neutral(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:?}");
    let ordinary = std::fs::read_to_string(neutral.join("app/models/probe.rb")).unwrap();
    assert!(!ordinary.contains("helper.target(11, 4, **kw)"), "{ordinary}");
}

#[test]
fn instance_keyword_normalization_uses_the_effective_last_definition() {
    let flat = "def target(factor: 2); factor*11; end";
    let full = "def target(...); Leaf.accept(...); end";
    for (first, last, expected) in [(flat, full, "21\n"), (full, flat, "33\n")] {
        let source = format!(
            "class Sink; {first}; {last}; end; class Leaf; def self.accept(factor:); factor*7; end; end; class Probe; def self.run; sink=Sink.new; sink.target(factor:3); end; end"
        );
        let script = "puts Probe.run";
        native_result(&source, script, expected);
        let run = emit_and_run::real_blog()
            .write("app/lib/probe.rb", &source)
            .run_ruby(script);
        run.assert_passes();
        assert_eq!(run.stdout, expected);
    }
}

#[test]
fn unknown_ordinary_super_abi_is_not_mislabeled_as_full_forwarding() {
    for (extra, relevant_full_selector) in [
        ("", false),
        ("class Other; def unrelated(...); 11; end; end", false),
        ("class Other; def initialize(...); end; end", true),
    ] {
        let source = format!("class Probe < StandardError; def initialize; options={{}}; super(**options); end; end; {extra}");
        let script = "puts Probe.new.message";
        native_result(&source, script, "Probe\n");
        let run = emit_and_run::real_blog()
            .write("app/lib/probe.rb", &source)
            .run_ruby(script);
        if relevant_full_selector {
            assert!(
                run.errors.iter().any(|e| e.contains("keyword producer")),
                "{:?}; actual={}; stderr={}",
                run.errors,
                run.stdout,
                run.stderr
            );
        } else {
            // Simply restoring Legacy would emit super(options), changing
            // Ruby's empty-keyword semantics: the message becomes "{}".
            assert!(run.errors.iter().any(|e| e.contains("ordinary super") && e.contains("argument ABI")), "{:?}", run.errors);
            assert!(!run.errors.iter().any(|e| e.contains("full forwarding")), "{:?}", run.errors);
        }
    }
}

#[test]
fn source_super_keyword_rest_keeps_verified_legacy_projection() {
    for (options, expected) in [("{}", "8\n"), ("{left:33,right:11}", "22\n")] {
        let source = format!("class Parent; def initialize(**options); @proof=options.fetch(:left,11)-options.fetch(:right,3); end; def proof; @proof; end; end; class Probe < Parent; def initialize; options={options}; super(**options); end; end");
        let script = "puts Probe.new.proof";
        native_result(&source, script, expected);
        let run = emit_and_run::real_blog()
            .write("app/lib/probe.rb", &source)
            .run_ruby(script);
        run.assert_passes();
        assert_eq!(run.stdout, expected);
    }
}

#[test]
fn compiled_keyword_producer_into_forwarding_operator_keeps_call_syntax() {
    let source = "class Sink; def ==(...); 11; end; end; class Probe; def self.run; kw={factor:3}; Sink.new.==(**kw); end; end";
    native_result(source, "puts Probe.run", "11\n");
    let run = emit_and_run::real_blog()
        .write("app/lib/probe.rb", source)
        .run_ruby("puts Probe.run");
    run.assert_passes();
    assert_eq!(run.stdout, "11\n");
}

#[test]
fn ordinary_keyword_producers_keep_ingest_rewrites_and_call_parentheses() {
    let source = "class Probe; def self.accept(options={}); options[:factor]; end; def self.parens; Probe.accept **{factor:3}; end; def self.reverse; options={factor:7}; defaults={factor:3}; options.reverse_merge(**defaults)[:factor]; end; end";
    let script = "puts Probe.parens; puts Probe.reverse";
    let native = Command::new("ruby")
        .args([
            "-ractive_support/core_ext/hash/reverse_merge",
            "-e",
            &format!("{source};{script}"),
        ])
        .output()
        .unwrap();
    assert!(
        native.status.success(),
        "{}",
        String::from_utf8_lossy(&native.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&native.stdout), "3\n7\n");
    let run = emit_and_run::real_blog()
        .write("app/lib/probe.rb", source)
        .run_ruby(script);
    run.assert_passes();
    assert_eq!(run.stdout, "3\n7\n");
}

#[test]
fn ordinary_exists_keyword_conditions_keep_the_query_rewrite() {
    let source = "class Probe; def self.present(id); Article.exists?(**{id:id}); end; end";
    let native_source = format!(
        "require 'active_record'; ActiveRecord::Base.establish_connection(adapter:'sqlite3',database:':memory:'); ActiveRecord::Schema.define {{ create_table :articles }}; class Article < ActiveRecord::Base; end; {source}; a=Article.create!; puts Probe.present(a.id); puts Probe.present(a.id+11)"
    );
    let native = Command::new("ruby")
        .args(["-e", &native_source])
        .output()
        .unwrap();
    assert!(
        native.status.success(),
        "{}",
        String::from_utf8_lossy(&native.stderr)
    );
    assert!(String::from_utf8_lossy(&native.stdout).ends_with("true\nfalse\n"));
    let run = emit_and_run::real_blog().write("app/lib/probe.rb", source)
        .run_ruby("a=Article.new; a.title='present'; a.body='long enough article body'; a.save; puts Probe.present(a.id); puts Probe.present(a.id+11)");
    run.assert_passes();
    assert_eq!(run.stdout, "true\nfalse\n");
}

#[test]
fn forwarding_packet_is_not_used_as_a_reverse_merge_receiver() {
    let source = "class Sink; def reverse_merge(a,b,factor:); (a-b)*factor; end; end; class Probe; def self.call(...); Sink.new.reverse_merge(...); end; end";
    native_result(source, "puts Probe.call(11,4,factor:3)", "21\n");
    let run = emit_and_run::real_blog()
        .write("app/lib/probe.rb", source)
        .run_ruby("puts Probe.call(11,4,factor:3)");
    run.assert_passes();
    assert_eq!(run.stdout, "21\n");
}

#[test]
fn full_declaration_with_an_erased_ingest_selector_is_refused() {
    for source in [
        "class Probe; def self.reverse_merge(...); 11; end; def self.run; Probe.reverse_merge(**{factor:3}); end; end",
        "class ExistsResult; def exists?; 7; end; end; class Probe; def self.exists?(...); 11; end; def self.where(options); ExistsResult.new; end; def self.run; Probe.exists?(**{factor:3}); end; end",
    ] {
        native_result(source, "puts Probe.run", "11\n");
        let run = emit_and_run::real_blog()
            .write("app/lib/probe.rb", source)
            .run_ruby("puts Probe.run");
        assert!(
            run.errors.iter().any(|e| e.contains("ingest-time")),
            "errors={:?}; actual={}; stderr={}",
            run.errors,
            run.stdout,
            run.stderr
        );
    }
}

#[test]
fn compiled_empty_and_optional_keyword_packets_survive_two_hops() {
    let source = "class Sink; def self.scale(n,factor:2,**); n*factor; end; end; class Probe; def self.call(...); Sink.scale(...); end; def self.bridge(...); call(...); end; def self.empty; kw={}; Probe.bridge(7,**kw); end; def self.present; kw={factor:3}; Probe.bridge(7,**kw); end; end";
    let script = "puts Probe.empty; puts Probe.present";
    native_result(source, script, "14\n21\n");
    let run = emit_and_run::real_blog()
        .write("app/lib/probe.rb", source)
        .run_ruby(script);
    run.assert_passes();
    assert_eq!(run.stdout, "14\n21\n");
}

#[test]
fn competing_ordinary_and_full_virtual_keyword_contracts_keep_native_packets() {
    let source = "class Sink; def self.leaf(factor:,extra:); factor-extra; end; end; class Parent; def run; kw={factor:11,extra:4}; target(**kw); end; def target(factor:); factor; end; end; class Child < Parent; def target(...); Sink.leaf(...); end; end";
    let script = "puts Child.new.run; begin; Parent.new.run; raise 'invalid parent packet accepted'; rescue ArgumentError; end";
    native_result(source, script, "7\n");
    let run = emit_and_run::real_blog()
        .write("app/lib/probe.rb", source)
        .run_ruby(script);
    run.assert_passes();
    assert_eq!(run.stdout, "7\n");
    let (_, errors) = emit_and_run::real_blog()
        .write("app/lib/probe.rb", source)
        .emit_target_neutral(roundhouse::project::BuildTarget::Ruby);
    assert!(
        errors.iter().any(|e| e.contains("keyword producer")),
        "{errors:?}"
    );
}

#[test]
fn keyword_producer_modifier_keeps_operand_grouping() {
    let source = "class Probe; def self.accept(...); 11; end; def self.run; kw={factor:3}; accept(**(kw rescue {factor:7})); end; end";
    native_result(source, "puts Probe.run", "11\n");
    let run = emit_and_run::real_blog()
        .write("app/lib/probe.rb", source)
        .run_ruby("puts Probe.run");
    run.assert_passes();
    assert_eq!(run.stdout, "11\n");
}

#[test]
fn native_forwarding_shapes_match_cruby_and_stay_refused_on_flattening_targets() {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use roundhouse::analyze::diagnose;
    use roundhouse::diagnostic::Severity;
    use roundhouse::ingest::ingest_app_from_tree;
    use roundhouse::project::{BuildTarget, target_files};

    // 1. CRuby oracle vs emitted Ruby and Spinel emission (0 errors).
    let native = Command::new("ruby")
        .args([
            "-e",
            &format!(
                "{}\n{}",
                forwarding_spinel_native::SOURCE,
                forwarding_spinel_native::ASSERTIONS
            ),
        ])
        .output()
        .expect("CRuby control");
    assert!(
        native.status.success(),
        "{}",
        String::from_utf8_lossy(&native.stderr)
    );
    let expected = String::from_utf8_lossy(&native.stdout).into_owned();

    let run = emit_and_run::real_blog()
        .write("app/lib/forwarding_shapes.rb", forwarding_spinel_native::SOURCE)
        .run_ruby(forwarding_spinel_native::ASSERTIONS);
    run.assert_passes();
    assert_eq!(run.stdout, expected, "stderr={}", run.stderr);

    let (_, spinel_errors) = emit_and_run::real_blog()
        .write("app/lib/forwarding_shapes.rb", forwarding_spinel_native::SOURCE)
        .emit(BuildTarget::Spinel);
    assert!(spinel_errors.is_empty(), "Spinel emit errors: {spinel_errors:?}");

    // 1b. Data.define `super(..., **rest)` / `super(**kw)` stays admitted on
    //     Ruby and JRuby (matching CRuby including unknown-keyword ArgumentError),
    //     and stays refused on Spinel.
    let data_native = Command::new("ruby")
        .args([
            "-e",
            &format!(
                "{}\n{}",
                forwarding_spinel_native::DATA_SUPER_SOURCE,
                forwarding_spinel_native::DATA_SUPER_ASSERTIONS
            ),
        ])
        .output()
        .expect("CRuby Data.define control");
    assert!(
        data_native.status.success(),
        "{}",
        String::from_utf8_lossy(&data_native.stderr)
    );
    let data_expected = String::from_utf8_lossy(&data_native.stdout).into_owned();
    let data_ruby = emit_and_run::real_blog()
        .write("app/lib/data_super.rb", forwarding_spinel_native::DATA_SUPER_SOURCE)
        .run_ruby(forwarding_spinel_native::DATA_SUPER_ASSERTIONS);
    data_ruby.assert_passes();
    assert_eq!(data_ruby.stdout, data_expected, "stderr={}", data_ruby.stderr);

    let mut jruby_data_app = ingest_app_from_tree(HashMap::from([(
        PathBuf::from("app/lib/data_super.rb"),
        forwarding_spinel_native::DATA_SUPER_SOURCE.as_bytes().to_vec(),
    )]))
    .expect("ingest Data.define for JRuby");
    let jruby_lower = roundhouse::session::analyze_and_lower_for(&mut jruby_data_app, BuildTarget::Jruby);
    let mut jruby_diags = diagnose(&jruby_data_app);
    jruby_diags.extend(jruby_lower);
    roundhouse::analyze::dedup_keyword_refusals(&mut jruby_diags);
    let jruby_kw: Vec<_> = jruby_diags
        .into_iter()
        .filter(|d| d.severity == Severity::Error && d.message.contains("keyword splat"))
        .collect();
    assert!(
        jruby_kw.is_empty(),
        "JRuby analyzer/lowering must admit Data.define super(**rest): {jruby_kw:?}"
    );

    let (_, spinel_data_errors) = emit_and_run::real_blog()
        .write("app/lib/data_super.rb", forwarding_spinel_native::DATA_SUPER_SOURCE)
        .emit(BuildTarget::Spinel);
    assert_eq!(
        spinel_data_errors
            .iter()
            .filter(|e| e.contains("keyword splat in ordinary super"))
            .count(),
        3,
        "Spinel must refuse all three Data.define super(**rest) sites: {spinel_data_errors:?}"
    );

    // 2. Class-scoped `possible_full_destination` applies on targets with
    //    native library keywords (Ruby/JRuby/Spinel).
    let scoped_src = r#"
class Unrelated
  def call(...); :unrelated; end
end
class Scoped
  def self.call(**kw); new.call(**kw); end
  def call(a:, b: 2); [a, b]; end
end
"#;
    for target in [BuildTarget::Ruby, BuildTarget::Jruby, BuildTarget::Spinel] {
        let mut scoped_app = ingest_app_from_tree(HashMap::from([(
            PathBuf::from("app/lib/scoped.rb"),
            scoped_src.as_bytes().to_vec(),
        )]))
        .expect("ingest scoped");
        let lower = roundhouse::session::analyze_and_lower_for(&mut scoped_app, target);
        let mut scoped_diags = diagnose(&scoped_app);
        scoped_diags.extend(lower);
        roundhouse::analyze::dedup_keyword_refusals(&mut scoped_diags);
        let kw_diags: Vec<_> = scoped_diags
            .into_iter()
            .filter(|d| d.severity == Severity::Error && d.message.contains("keyword splat"))
            .collect();
        assert!(
            kw_diags.is_empty(),
            "{target:?}: resolved receiver must not be poisoned by unrelated def call(...): {kw_diags:?}"
        );
    }

    // 3. Flattening targets keep refusing every shape that needs native `**` / `...`.
    for (label, source, needle) in [
        (
            "untyped fn.call(**opts) beside def call(...)",
            "class Other; def call(...); 1; end; end; class Probe; def run(fn, opts); fn.call(**opts); end; end",
            "keyword splat into full argument forwarding",
        ),
        (
            "def fwd(...) = target(...) called with **kw",
            "class Probe; def target(a:); a; end; def fwd(...); target(...); end; def go(kw); fwd(**kw); end; end",
            "keyword splat into full argument forwarding",
        ),
        (
            "def outer(**) = inner(**)",
            "class Probe; def inner(a:); a; end; def outer(**); inner(**); end; end",
            "anonymous keyword forwarding",
        ),
        (
            "Data.define subclass initialize calling super(a:, b:, **rest)",
            "BaseRec = Data.define(:a, :b, :c)\nclass SubRec < BaseRec; def initialize(a:, b: 1, **rest); super(a:, b:, **rest); end; end",
            "keyword splat in ordinary super",
        ),
    ] {
        for target in [
            BuildTarget::Go,
            BuildTarget::Rust,
            BuildTarget::Kotlin,
            BuildTarget::Swift,
            BuildTarget::Elixir,
        ] {
            let mut app = ingest_app_from_tree(HashMap::from([(
                PathBuf::from("app/lib/probe.rb"),
                source.as_bytes().to_vec(),
            )]))
            .expect("ingest");
            let lower = roundhouse::session::analyze_and_lower_for(&mut app, target);
            let mut diags = diagnose(&app);
            diags.extend(lower);
            roundhouse::analyze::dedup_keyword_refusals(&mut diags);
            let (_, emit_diags) = roundhouse::emit::diagnostics::scope(|| {
                target_files(&app, roundhouse::fixtures::real_blog(), target)
            });
            diags.extend(emit_diags);
            assert!(
                diags
                    .iter()
                    .any(|d| d.severity == Severity::Error && d.message.contains(needle)),
                "{target:?} must keep refusing {label} with `{needle}`, got: {diags:?}"
            );
        }
    }

    // 4. Shapes Spinel gets wrong stay refused on Spinel.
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

#[test]
fn flattening_targets_keep_base_refusals_for_scoped_receivers() {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use roundhouse::analyze::diagnose;
    use roundhouse::diagnostic::Severity;
    use roundhouse::ingest::ingest_app_from_tree;
    use roundhouse::project::{BuildTarget, target_files};

    for (label, source) in [
        (
            "scope_typed (new.call(**kw) beside def call(...))",
            "class UnrelatedCall; def call(...); :unrelated; end; end\nclass ScopedService; def self.call(**kw); new.call(**kw); end; def call(a:, b: 2); [:svc, a, b]; end; end\n",
        ),
        (
            "scope_proc (lambda fn.call(**opts) beside def call(...))",
            "class UnrelatedCallTwo; def call(...); :unrelated; end; end\nclass ProcRunner; def self.run(opts); fn = ->(a:, b: 2) { [:proc, a, b] }; fn.call(**opts); end; end\n",
        ),
        (
            "scope_extend (PlainHost.new.extend(ForwardingGo); obj.go(**kw) beside def go(...))",
            "module ForwardingGo; def go(...); target(...); end; def target(a:, b: 2); [:ext, a, b]; end; end\nclass OtherGo; def go(...); :other; end; end\nclass PlainHost; def label; :plain; end; end\nclass ExtendRunner; def self.run(kw); obj = PlainHost.new; obj.extend(ForwardingGo); obj.go(**kw); end; end\n",
        ),
    ] {
        for target in [BuildTarget::Go, BuildTarget::Rust] {
            let mut app = ingest_app_from_tree(HashMap::from([(
                PathBuf::from("app/lib/scope_probe.rb"),
                source.as_bytes().to_vec(),
            )]))
            .expect("ingest scope probe");
            let lower = roundhouse::session::analyze_and_lower_for(&mut app, target);
            let mut diags = diagnose(&app);
            diags.extend(lower);
            roundhouse::analyze::dedup_keyword_refusals(&mut diags);
            let (_, emit_diags) = roundhouse::emit::diagnostics::scope(|| {
                target_files(&app, roundhouse::fixtures::real_blog(), target)
            });
            diags.extend(emit_diags);
            assert!(
                diags.iter().any(|d| {
                    d.severity == Severity::Error
                        && d.message.contains("keyword splat into full argument forwarding")
                }),
                "{target:?} must keep site-level keyword refusal for {label}, got: {diags:?}"
            );
        }
    }
}
