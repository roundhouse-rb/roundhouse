//! A class can define `def self.to_entity(record, lookup: nil)` beside
//! `def to_entity(lookup: nil)`. The signature table has one entry per
//! (class, name) and both sides read it, so the last signature read
//! typed both bodies: the class method's `record` came out as the
//! instance method's keyword `lookup` (`Hash?`), and every call on it
//! was a dispatch on that.
//!
//! A signature that would apply to the wrong side is dropped instead;
//! the method is inferred as before.

use roundhouse::ident::{ClassId, Symbol};
use roundhouse::ingest::sorbet_sig::ingest_sorbet_signatures;

fn declared(source: &str, class: &str) -> Vec<String> {
    let mut names: Vec<String> = ingest_sorbet_signatures(source.as_bytes())
        .remove(&ClassId(Symbol::new(class)))
        .unwrap_or_default()
        .keys()
        .map(|k| k.as_str().to_string())
        .collect();
    names.sort();
    names
}

#[test]
fn a_name_defined_on_both_sides_keeps_neither_signature() {
    let source = r#"class Entity
  class << self
    #: (Record, ?lookup: Hash[Integer, Integer]?) -> Integer
    def to_entity(record, lookup: nil); 1; end

    #: (Record) -> Integer
    def only_class(record); 1; end
  end

  #: (?lookup: Hash[Integer, Integer]?) -> Integer
  def to_entity(lookup: nil); 1; end

  #: (Record) -> Integer
  def only_instance(record); 1; end
end
"#;
    assert_eq!(declared(source, "Entity"), vec!["only_class", "only_instance"]);
}

#[test]
fn a_sorbet_sig_and_a_self_def_of_the_same_name_are_ambiguous_too() {
    let source = r#"class Entity
  sig { params(record: Record).returns(Integer) }
  def self.build(record); 1; end

  sig { params(lookup: T.nilable(Integer)).returns(Integer) }
  def build(lookup = nil); 1; end
end
"#;
    assert_eq!(declared(source, "Entity"), Vec::<String>::new());
}

/// A `sig` in a branch of a class-body `if` annotates the `def` after it.
/// Only one branch runs, so a name is typed only when every branch that
/// defines it gives the same signature: `prefix` here, not `label`
/// (two signatures), nor `suffix` (one branch has none).
#[test]
fn a_load_time_branch_types_a_name_its_branches_agree_on() {
    let source = r#"class Banner
  if Rails.env.development?
    sig { returns(String) }
    def prefix; "dev "; end

    sig { returns(String) }
    def label; "x"; end

    sig { returns(String) }
    def suffix; "!"; end
  else
    sig do
      returns(String)
    end
    def prefix; ""; end

    sig { returns(Integer) }
    def label; 1; end

    def suffix; "."; end
  end
end
"#;
    assert_eq!(declared(source, "Banner"), vec!["prefix"]);
}

/// The agreement covers everything a branch defines, however it does:
/// `twice` is defined twice with one signature and stays typed; `nested`
/// is defined without a `sig` in an inner branch, `held` by `private`
/// without one, and `Banner::Part#name` with two signatures, so none of
/// them is typed. `Banner::Only` exists in one branch and keeps its
/// signature. A `defined?(Rails::Console)` branch annotates nothing, so
/// the class body's `shown` keeps its own.
#[test]
fn a_load_time_branch_agrees_over_everything_its_branches_define() {
    let source = r#"class Banner
  sig { returns(String) }
  def shown; "x"; end

  if defined?(Rails::Console)
    sig { returns(Integer) }
    def shown; 1; end
  end

  if Rails.env.development?
    sig { returns(String) }
    def twice; "a"; end

    sig { returns(String) }
    def twice; "b"; end

    sig { returns(String) }
    def nested; "a"; end

    sig { returns(String) }
    def held; "a"; end

    class Part
      sig { returns(String) }
      def name; "a"; end
    end

    class Only
      sig { returns(String) }
      def name; "a"; end
    end
  else
    sig { returns(String) }
    def twice; "c"; end

    if ENV["QUIET"]
      def nested; 1; end
    else
      def nested; 2; end
    end

    private def held; 1; end

    class Part
      sig { returns(Integer) }
      def name; 1; end
    end
  end
end
"#;
    assert_eq!(declared(source, "Banner"), vec!["shown", "twice"]);
    assert_eq!(declared(source, "Banner::Part"), Vec::<String>::new());
    assert_eq!(declared(source, "Banner::Only"), vec!["name"]);
}

/// What a branch cannot settle stays inferred: `replaced`, whose signed
/// definition a later unsigned one replaces in its branch; `token`, whose
/// branches spell the class differently (`::Token`, `Token`), so they can
/// name different classes; `accessed`, an accessor named by a String in
/// one branch; `later`, which the first `if` leaves unsettled and a later
/// `if` without `else` cannot settle; and `first`, defined without a
/// signature before such an `if`. `kept` agrees and stays typed. An
/// abstract `sig` in a branch, which keeps the branch refused, declares
/// nothing abstract.
#[test]
fn a_load_time_branch_types_only_what_every_path_settles() {
    let source = r#"class Outer
  class Token; end

  def first; 1; end

  if Rails.env.development?
    sig { returns(String) }
    def replaced; "a"; end
    def replaced; 1; end

    sig { returns(::Token) }
    def token; ::Token.new; end

    sig { returns(String) }
    def accessed; "a"; end

    sig { returns(String) }
    def kept; "a"; end
  else
    sig { returns(String) }
    def replaced; "b"; end

    sig { returns(Token) }
    def token; Token.new; end

    attr_reader "accessed"

    sig { returns(String) }
    def kept; "b"; end
  end

  if ENV["A"]
    sig { returns(String) }
    def later; "a"; end
  else
    def later; 1; end
  end

  if ENV["B"]
    sig { returns(String) }
    def later; "b"; end

    sig { returns(Integer) }
    def first; 2; end
  end
end
"#;
    assert_eq!(declared(source, "Outer"), vec!["kept"]);
    let stubbed = "module Stubbed\n  if ENV[\"A\"]\n    sig { abstract.returns(String) }\n    def stub; end\n  end\nend\n";
    let (_, abstracts) = roundhouse::ingest::sorbet_sig::ingest_sorbet_declarations(stubbed.as_bytes());
    assert!(abstracts.values().all(|names| names.is_empty()), "{abstracts:?}");
}

/// What one opening of a class leaves unsettled stays so in a later
/// opening in the same file: `value`, defined without a signature first,
/// is not typed by a branch without `else` further down; `fresh`, which
/// nothing defined before, is.
#[test]
fn a_later_opening_does_not_settle_what_an_earlier_one_left_open() {
    let source = r#"class Part
  def value; "old"; end
end

class Part
  if ENV["A"]
    sig { returns(Integer) }
    def value; 1; end

    sig { returns(Integer) }
    def fresh; 1; end
  end
end
"#;
    assert_eq!(declared(source, "Part"), vec!["fresh"]);
}

/// A branch types a name over an earlier definition only where it is sure
/// to replace it, and only with what that definition declared:
/// `value`, defined without a signature, is replaced in the first branch
/// only when an inner `if` without `else` runs, so it stays inferred,
/// while `whole`, replaced on both paths of an inner `if`/`else`, is
/// typed. `token` repeats its earlier type in a branch without `else`
/// but spells the class differently (`::Token`, then `Token`), so it is
/// inferred; `same` spells it the same way and stays typed. A branch
/// with a `sig` that does more than annotate (`sig(register!)`) is
/// refused when the file is read and types nothing: `registered`, not
/// even where nothing came before, and so is one with a statement that
/// is not a definition, as a bare `private` (`hidden`). `sig(:final)`
/// still annotates.
#[test]
fn a_load_time_branch_types_only_what_it_surely_replaces() {
    let source = r#"class Outer
  class Token; end

  def value; 1; end
  def whole; 1; end

  sig { returns(::Token) }
  def token; ::Token.new; end

  sig { returns(::Token) }
  def same; ::Token.new; end

  if ENV["A"]
    if ENV["B"]
      sig { returns(String) }
      def value; "b"; end
    end

    if ENV["B"]
      sig { returns(String) }
      def whole; "b"; end
    else
      sig { returns(String) }
      def whole; "c"; end
    end
  else
    sig { returns(String) }
    def value; "c"; end

    sig { returns(String) }
    def whole; "d"; end
  end

  if ENV["C"]
    sig { returns(Token) }
    def token; Token.new; end

    sig { returns(::Token) }
    def same; ::Token.new; end

    sig(:final) { returns(String) }
    def final; "f"; end
  end

  if ENV["D"]
    sig(register!) { returns(String) }
    def registered; "r"; end
  end

  if ENV["E"]
    private

    sig { returns(String) }
    def hidden; "h"; end
  end
end
"#;
    assert_eq!(declared(source, "Outer"), vec!["final", "same", "whole"]);
}

/// A branch's `sig` annotates only where the class reader admits the
/// branch as a conditional definition: a library class does, so
/// `Banner#label` is typed; a model refuses it (survey mode records the
/// refusal and goes on), so `Report#label` is left to inference.
#[test]
fn a_branch_signature_holds_only_where_its_class_admits_the_branch() {
    use roundhouse::ingest::{ingest_app_from_tree, survey, IngestError};
    let branch = "  if ENV[\"A\"]\n    sig { returns(String) }\n    def label; \"a\"; end\n  else\n    sig { returns(String) }\n    def label; \"b\"; end\n  end\n";
    let report = format!("class Report < ApplicationRecord\n  def label; 1; end\n\n{branch}end\n");
    let banner = format!("class Banner\n{branch}end\n");
    let files = [
        ("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"reports\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n"),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
        ("app/models/report.rb", report.as_str()),
        ("lib/banner.rb", banner.as_str()),
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
    ];
    survey::activate();
    let result = ingest_app_from_tree(
        files.iter().map(|(path, text)| (std::path::PathBuf::from(path), text.as_bytes().to_vec())).collect(),
    );
    let refused: Vec<String> = survey::drain()
        .iter()
        .filter_map(|gap| match gap {
            IngestError::Unsupported { file, message } => Some(format!("{file}: {message}")),
            _ => None,
        })
        .collect();
    assert!(refused.iter().any(|gap| gap.contains("report.rb") && gap.contains("conditional")), "{refused:?}");
    let app = result.expect("survey ingest recovers");
    let label = |class: &str| {
        app.rbs_signatures.get(&ClassId(Symbol::new(class))).and_then(|methods| methods.get(&Symbol::new("label"))).cloned()
    };
    assert!(label("Banner").is_some(), "Banner#label keeps its signature");
    assert_eq!(label("Report"), None);
}

/// What a later definition, a written spelling or the method's side
/// leaves unsettled stays inferred:
/// - `replaced`, typed by a branch and then defined again without a `sig`;
/// - `unread`, defined again in one branch under a `sig` the reader
///   cannot read for it (a parameter the method lacks);
/// - `pair`, whose branches write `[::Token, Token]` and `[Token, ::Token]`;
/// - `boxed` (`::Box[Integer]`, `Box[Integer]`) and `klass`
///   (`T.class_of(::Token)`, `T.class_of(Token)`), written differently;
/// - `value`, an `attr_reader` on the instance side, whose branches sign
///   `def self.value`.
///
/// `hidden`, signed before `private def` in both branches, keeps its type.
#[test]
fn a_load_time_branch_types_nothing_a_later_definition_or_spelling_unsettles() {
    let source = r#"class Outer
  class Token; end
  class Box; end

  attr_reader :value

  if ENV["A"]
    sig { returns(String) }
    def replaced; "a"; end

    sig { returns(String) }
    def unread; "a"; end

    sig { params(x: Integer).returns(Integer) }
    def unread; 1; end

    sig { returns([::Token, Token]) }
    def pair; end

    sig { returns(::Box[Integer]) }
    def boxed; end

    sig { returns(T.class_of(::Token)) }
    def klass; end

    sig { returns(String) }
    def self.value; "a"; end

    sig { returns(String) }
    private def hidden; "a"; end
  else
    sig { returns(String) }
    def replaced; "b"; end

    sig { returns(String) }
    def unread; "b"; end

    sig { returns([Token, ::Token]) }
    def pair; end

    sig { returns(Box[Integer]) }
    def boxed; end

    sig { returns(T.class_of(Token)) }
    def klass; end

    sig { returns(String) }
    def self.value; "b"; end

    sig { returns(String) }
    private def hidden; "b"; end
  end

  def replaced; 1; end
end
"#;
    assert_eq!(declared(source, "Outer"), vec!["hidden"]);
}

/// A relative name means what the lexical nesting makes it: `Token` in
/// `class Outer; class Part` and in `class Outer::Part` may be two
/// classes, so a branch without `else` in the second does not settle a
/// `value` the first signed.
#[test]
fn a_relative_name_from_another_nesting_does_not_settle_a_method() {
    let source = r#"class Outer
  class Part
    sig { returns(Token) }
    def value; Token.new; end
  end
end

class Outer::Part
  if ENV["A"]
    sig { returns(Token) }
    def value; Token.new; end
  end
end
"#;
    assert_eq!(declared(source, "Outer::Part"), Vec::<String>::new());
}

/// Across files: a branch's signature holds only where the file holding
/// it is read (`b.rb` is refused for its bare `private`, though `a.rb`
/// opens `Banner` with an admitted branch), and one that not every path
/// through the branch settles holds only while no other file defines the
/// method (`Widget#label`, defined in `a.rb` too); `Widget#fresh`, which
/// only the branch defines, keeps it.
#[test]
fn a_branch_signature_holds_only_for_its_own_file_and_definition() {
    use roundhouse::ingest::{ingest_app_from_tree, survey};
    let files = [
        ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
        (
            "lib/a.rb",
            "class Banner\n  def label; 1; end\n\n  if ENV[\"A\"]\n    def other; 1; end\n  end\nend\n\nclass Widget\n  def label; 1; end\nend\n",
        ),
        (
            "lib/b.rb",
            "class Banner\n  if ENV[\"A\"]\n    sig { returns(String) }\n    def label; \"a\"; end\n  else\n    sig { returns(String) }\n    def label; \"b\"; end\n  end\n\n  if ENV[\"B\"]\n    private\n\n    def bad; 1; end\n  end\nend\n",
        ),
        (
            "lib/c.rb",
            "class Widget\n  if ENV[\"A\"]\n    sig { returns(String) }\n    def label; \"a\"; end\n\n    sig { returns(String) }\n    def fresh; \"f\"; end\n  end\nend\n",
        ),
    ];
    survey::activate();
    let result = ingest_app_from_tree(
        files.iter().map(|(path, text)| (std::path::PathBuf::from(path), text.as_bytes().to_vec())).collect(),
    );
    survey::drain();
    let app = result.expect("survey ingest recovers");
    let signature = |class: &str, method: &str| {
        app.rbs_signatures.get(&ClassId(Symbol::new(class))).and_then(|methods| methods.get(&Symbol::new(method))).cloned()
    };
    assert_eq!(signature("Banner", "label"), None);
    assert_eq!(signature("Widget", "label"), None);
    assert!(signature("Widget", "fresh").is_some(), "Widget#fresh keeps its signature");
}
