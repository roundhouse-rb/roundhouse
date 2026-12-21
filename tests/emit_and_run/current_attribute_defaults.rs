//! A CurrentAttributes class as Rails builds it: `attribute` takes a
//! `default:` (a literal, or a callable run on each reset), `reset` keeps
//! the instance and reassigns each attribute its default, and an
//! app-written reader or `reset` reaches the generated method with `super`.

use super::emit_and_run;

const CURRENT: &str = "class Current < ActiveSupport::CurrentAttributes
  attribute :user, :label
  attribute :theme, default: \"light\"
  attribute :tags, default: -> { [] }
  attribute :mode, default: \"first\"
  attribute :mode, default: \"second\"
  attribute :greeting, default: -> { return \"hi\" }
  attr_accessor :resets

  def label
    super || \"guest\"
  end

  def reset
    super
    self.resets = (resets || 0) + 1
  end
end
";

const SCRIPT: &str = r#"
raise "default theme: #{Current.theme.inspect}" unless Current.theme == "light"
before = Current.instance
raise "reader super: #{Current.label.inspect}" unless Current.label == "guest"
Current.label = "x"
raise "set label: #{Current.label.inspect}" unless Current.label == "x"
Current.tags << "a"
Current.reset
raise "after reset: #{Current.label.inspect}" unless Current.label == "guest"
raise "reset replaced the instance" unless Current.instance.equal?(before)
raise "callable default not rerun: #{Current.tags.inspect}" unless Current.tags.empty?
raise "reset override: #{Current.instance.resets.inspect}" unless Current.instance.resets == 1
raise "redeclared default: #{Current.mode.inspect}" unless Current.mode == "second"
raise "returned default: #{Current.greeting.inspect}" unless Current.greeting == "hi"
puts "current attributes OK"
"#;

#[test]
fn current_attribute_defaults_reset_and_super_match_rails() {
    emit_and_run::real_blog().write("app/models/current.rb", CURRENT).run_ruby(SCRIPT).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn current_attribute_defaults_reset_and_super_match_rails_on_spinel() {
    emit_and_run::real_blog().write("app/models/current.rb", CURRENT).run_spinel(SCRIPT).assert_passes();
}

/// A default with no fresh-copy shape here (a constant Rails would `dup`)
/// is reported, not dropped.
#[test]
fn an_unreproduced_default_is_reported() {
    let (_emitted, errors) = emit_and_run::real_blog()
        .write("app/models/current.rb", "class Current < ActiveSupport::CurrentAttributes\n  THEME = \"light\"\n  attribute :theme, default: THEME\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(!errors.is_empty(), "a constant default must not vanish silently");
}

/// Defaults whose meaning would change once inlined into the instance's
/// reset: the callable's `self` and helpers are the class's, and a nested
/// literal is shared by Rails' shallow `dup`.
#[test]
fn a_default_inlining_would_change_is_reported() {
    for default in ["-> { self }", "-> { helper }", "-> { @x }", "[[]]", "{ a: [] }", "-> { return 1 if Time.now.year > 0; 2 }"] {
        let source = format!("class Current < ActiveSupport::CurrentAttributes\n  attribute :theme, default: {default}\nend\n");
        let (_emitted, errors) = emit_and_run::real_blog()
            .write("app/models/current.rb", &source)
            .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(!errors.is_empty(), "`default: {default}` must be reported");
    }
}

/// A local the callable closed over in the class body is unbound inside the reset.
#[test]
fn a_default_capturing_a_class_body_local_is_reported() {
    let (_emitted, errors) = emit_and_run::real_blog()
        .write("app/models/current.rb", "class Current < ActiveSupport::CurrentAttributes\n  list = []\n  attribute :theme, default: -> { list }\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(!errors.is_empty(), "a captured local must be reported");
}

/// `Current.article ||= …` is a write of the attribute, and here the only
/// one: the attribute was typed `nil`, and what is read through it was
/// untyped.
#[test]
fn an_attribute_written_only_by_or_assign_takes_the_written_type() {
    let run = emit_and_run::real_blog()
        .write("app/models/current.rb", "class Current < ActiveSupport::CurrentAttributes\n  attribute :article, :first\n\n  def title = article&.title\nend\n")
        .write(
            "app/models/reader.rb",
            "class Reader\n  def self.open(title)\n    Current.article ||= Article.find_by(title: title)\n    Current.article&.body\n  end\n\n  def self.first_title\n    ::Current.first ||= Article.order(:id).first\n    ::Current.first&.title\n  end\n\n  def self.shout = Current.title&.upcase\nend\n",
        )
        .run_ruby(
            "Article.destroy_all\nArticle.create!(title: \"one\", body: \"the first body\")\nArticle.create!(title: \"two\", body: \"the second body\")\ngot = [Reader.shout, Reader.open(\"none\"), Reader.open(\"one\"), Reader.open(\"two\"), Reader.shout, Reader.first_title]\nraise got.inspect unless got == [nil, nil, \"the first body\", \"the first body\", \"ONE\", \"one\"]\nputs \"or-assigned attribute passed\"\n",
        );
    run.assert_passes();
    let current = std::fs::read_to_string(run.emitted.join("sig/app/models/current.rbs")).expect("current.rbs");
    assert!(current.contains("def article: () -> Article?"), "{current}");
    assert!(current.contains("def first: () -> Article?"), "a rooted `::Current` is the same class:\n{current}");
}
