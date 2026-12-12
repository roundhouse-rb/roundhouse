//! `serialize :col, coder: YAML` (Rails' `YAMLColumn`, which Rails 7.1+ apps write for the implicit coder older Rails
//! gave them) and `type: Array`/`type: Hash` over YAML or JSON (Rails' `ColumnSerializer` with an object class): NULL
//! reads a new Array or Hash, an empty one is written NULL, a value of another class raises
//! `SerializationTypeMismatch`, stored text without a `---` marker still loads as YAML (`- sage` an Array, `not yaml`
//! a String), and a value the safe loader would refuse (a Time) is refused at the dump. A `where` value of the coder's
//! object class (any value under a plain YAML coder) is one serialized value, an Array not an `IN` list and a Hash not
//! another table's conditions. Each was reported unsupported. `WANT` is Rails 8.1.4's answer to `SCRIPT` over the same
//! schema and model.

use super::emit_and_run;

const APPLICATION_RECORD: &str = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";

const SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "posts", force: :cascade do |t|
    t.text "options"
    t.text "meta"
    t.text "plain"
    t.string "jarr"
    t.text "jhash"
  end
end
"#;

const POST: &str = r#"class Post < ApplicationRecord
  serialize :options, type: Array, coder: YAML
  serialize :meta, type: ::Hash, coder: ::YAML
  serialize :plain, coder: Psych
  serialize :jarr, type: Array, coder: JSON
  serialize :jhash, type: Hash, coder: JSON

  def tags = options.map(&:to_s)

  # (literal conditions: a `where` of these is folded to SQL where its value is known)
  def self.folded = [where(plain: "str").count, where(options: ["sage"]).count, where(meta: {"a" => 1}).count, where(options: []).count]
  def folded_here = [Post.where(plain: "str").count, Post.where(options: ["sage"]).count, Post.where(meta: {"a" => 1}).count]
end
"#;

const SCRIPT: &str = r#"def raw(id, c)
  ActiveRecord::Base.connection.select_value("select #{c} from posts where id = #{id}")
end
got = []
p0 = Post.new
got << p0.options << p0.meta << p0.plain << p0.jarr << p0.jhash
p0.save!
got << raw(p0.id, "options") << raw(p0.id, "meta") << raw(p0.id, "plain") << raw(p0.id, "jarr") << raw(p0.id, "jhash")
p1 = Post.create!(options: ["sage", :x], meta: {"a" => 1}, plain: "str", jarr: [1, "x"], jhash: {"k" => [2]})
got << raw(p1.id, "options") << raw(p1.id, "meta") << raw(p1.id, "plain") << raw(p1.id, "jarr") << raw(p1.id, "jhash")
r = Post.find(p1.id)
got << r.options.dup << r.meta << r.plain << r.jarr << r.jhash
r.options << "more"
r.save!
got << raw(p1.id, "options")
r.update!(options: [])
got << raw(p1.id, "options")
ActiveRecord::Base.connection.execute("update posts set plain = 'not yaml' where id = #{p1.id}")
got << Post.find(p1.id).plain
b = Post.new
begin
  b.options = "x"
  got << :assigned
rescue ActiveRecord::SerializationTypeMismatch
  got << :mismatch
end
begin
  b.jhash = [1]
  got << :assigned
rescue ActiveRecord::SerializationTypeMismatch
  got << :mismatch
end
ActiveRecord::Base.connection.execute("update posts set options = '--- foo' where id = #{p1.id}")
begin
  got << Post.find(p1.id).options
rescue ActiveRecord::SerializationTypeMismatch
  got << :mismatch
end
got << Post.where(plain: "str").count
got << Post.new(options: [:a, "b"]).tags
ActiveRecord::Base.connection.execute("update posts set options = '- sage', plain = 'not yaml' where id = #{p1.id}")
m = Post.find(p1.id)
got << m.options << m.plain
begin
  Post.create!(plain: Time.at(0))
  got << :written
rescue Psych::DisallowedClass, NotImplementedError
  # (Rails' `safe_dump` raises DisallowedClass. Spinel's psych checks only Symbols, so its emitter refuses the Time with
  # NotImplementedError: either way nothing is written. `a_time_is_disallowed_at_the_dump` pins the Rails class on Ruby.)
  got << :refused
end
Post.delete_all
Post.create!(options: ["sage"], meta: {"a" => 1}, plain: ["x", "y"], jarr: [1], jhash: {"k" => 1})
Post.create!(options: [], meta: {}, plain: "s")
got << Post.where(options: ["sage"]).count << Post.where(options: []).count << Post.where(meta: {"a" => 1}).count
got << Post.where(meta: {}).count << Post.where.not(meta: {}).count << Post.where(plain: ["x", "y"]).count
got << Post.where(jarr: [1]).count << Post.where(jhash: {"k" => 1}).count << Post.where(options: [["sage"], []]).count
got << Post.where("posts.options" => []).count << Post.where("posts.options" => ["sage"]).count
Post.delete_all
got << Post.where(options: ["a"]).first_or_initialize.options << Post.where(meta: {"a" => 1}).first_or_initialize.meta
got << Post.where(meta: {"a" => 1}).create!.reload.meta << Post.where(plain: ["p"]).first_or_initialize.plain << Post.where(jarr: [1, 2]).first_or_initialize.jarr
Post.delete_all
one = Post.create!(options: ["sage"], meta: {"a" => 1}, plain: "str")
got << Post.folded << one.folded_here
"#;

const WANT: &str = r#"[[], {}, nil, [], {}, nil, nil, nil, nil, nil, "---\n- sage\n- :x\n", "---\na: 1\n", "--- str\n", "[1,\"x\"]", "{\"k\":[2]}", ["sage", :x], {"a" => 1}, "str", [1, "x"], {"k" => [2]}, "---\n- sage\n- :x\n- more\n", nil, "not yaml", :mismatch, :mismatch, :mismatch, 0, ["a", "b"], ["sage"], "not yaml", :refused, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1, 1, ["a"], {"a" => 1}, {"a" => 1}, ["p"], [1, 2], [1, 1, 1, 0], [1, 1, 1]]"#;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("db/schema.rb", SCHEMA)
        .write("app/models/post.rb", POST)
}

fn checked(script: &str) -> String {
    format!("{script}raise \"got: #{{got.inspect}}\" unless got.inspect == {WANT:?}\nputs \"serialize yaml passed\"\n")
}

#[test]
fn a_yaml_or_typed_serialize_reads_and_writes_as_rails_does() {
    app().run_ruby(&checked(SCRIPT)).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_yaml_or_typed_serialize_reads_and_writes_as_rails_does_on_spinel() {
    app().run_spinel_with_db(&checked(SCRIPT)).assert_passes();
}

/// A target without the Ruby family's runtime refuses each declaration rather than read the column's stored text.
#[test]
fn a_strict_target_refuses_a_yaml_or_typed_serialize() {
    let (_tree, errors) = app().emit(roundhouse::project::BuildTarget::Typescript);
    for col in ["options", "meta", "plain", "jarr", "jhash"] {
        assert!(errors.iter().any(|e| e.contains(&format!("`serialize :{col}`"))), "{col}: {errors:?}");
    }
}

/// What these coders do not model stays reported: a `type:` other than Array or Hash, a `type:` over an app's coder, a
/// `default:` over a stdlib coder, a bare positional `YAML`, and a bare `YAML`, `Psych`, `Array` or `Hash` the model
/// shadows with a constant of its own (Ruby reads `coder: YAML` after `YAML = Args` as `Args`).
#[test]
fn an_unmodelled_yaml_or_typed_serialize_stays_reported() {
    for decl in [
        "serialize :options, type: OpenStruct, coder: YAML",
        "serialize :options, type: Array, coder: Args",
        "serialize :options, coder: YAML, default: []",
        "serialize :options, type: Array, coder: JSON, default: [1]",
        "serialize :options, YAML",
        "YAML = Args\n  serialize :options, coder: YAML",
        "Psych = Args\n  serialize :options, type: Array, coder: Psych",
        "module YAML\n  end\n  serialize :options, coder: YAML",
        "Array = Hash\n  serialize :options, type: Array, coder: JSON",
        "Hash = Array\n  serialize :options, type: Hash, coder: ::YAML",
    ] {
        let errors = emit_and_run::empty_app()
            .write("app/models/application_record.rb", APPLICATION_RECORD)
            .write("db/schema.rb", SCHEMA)
            .write("app/models/args.rb", "class Args\n  def self.load(data) = data\n\n  def self.dump(data) = data\nend\n")
            .write("app/models/post.rb", &format!("class Post < ApplicationRecord\n  {decl}\nend\n"))
            .check_errors();
        assert!(errors.iter().any(|e| e.contains("serialize")), "{decl}: {errors:?}");
    }
}

/// The rooted `::YAML` and `::Array` name the stdlib's whatever the model shadows, so they stay claimed.
#[test]
fn a_rooted_yaml_or_array_is_claimed_past_a_shadow() {
    let errors = emit_and_run::empty_app()
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("db/schema.rb", SCHEMA)
        .write("app/models/args.rb", "class Args\n  def self.load(data) = data\n\n  def self.dump(data) = data\nend\n")
        .write(
            "app/models/post.rb",
            "class Post < ApplicationRecord\n  YAML = Args\n  Array = Hash\n  serialize :options, type: ::Array, coder: ::YAML\nend\n",
        )
        .check_errors();
    assert!(!errors.iter().any(|e| e.contains("serialize")), "{errors:?}");
}

/// A constant an ancestor defines is the name's too in its subclasses (`ApplicationRecord::Array = Hash` makes
/// `type: Array` a Hash there), as a nested `module YAML` or `class Array` does, so the declaration stays reported;
/// the rooted `::Array` and `::YAML` do not.
#[test]
fn a_name_an_ancestor_shadows_stays_reported() {
    let app = |ancestor_body: &str, decl: &str| {
        emit_and_run::empty_app()
            .write("app/models/application_record.rb", &format!("class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\n{ancestor_body}end\n"))
            .write("db/schema.rb", SCHEMA)
            .write("app/models/post.rb", &format!("class Post < ApplicationRecord\n  {decl}\nend\n"))
            .check_errors()
    };
    for (ancestor_body, decl) in [
        ("  Array = ::Hash\n", "serialize :options, type: Array, coder: JSON"),
        ("  YAML = ::JSON\n", "serialize :options, coder: YAML"),
        ("  module YAML\n  end\n", "serialize :options, coder: YAML"),
        ("  module Psych\n  end\n", "serialize :options, coder: Psych"),
        ("  class Array\n  end\n", "serialize :options, type: Array, coder: JSON"),
        ("  class Hash\n  end\n", "serialize :options, type: Hash, coder: ::YAML"),
    ] {
        let errors = app(ancestor_body, decl);
        assert!(errors.iter().any(|e| e.contains("serialize")), "{ancestor_body}{decl}: {errors:?}");
    }
    for (ancestor_body, decl) in [
        ("  module YAML\n  end\n", "serialize :options, coder: ::YAML"),
        ("  class Array\n  end\n", "serialize :options, type: ::Array, coder: JSON"),
    ] {
        let errors = app(ancestor_body, decl);
        assert!(!errors.iter().any(|e| e.contains("serialize")), "{ancestor_body}{decl}: {errors:?}");
    }
}

/// Rails' `safe_dump` names the class it refuses: `Psych::DisallowedClass`, which Spinel's psych (it checks only Symbols
/// before its emitter refuses with `NotImplementedError`) does not match, so the exact class is pinned on Ruby alone.
#[test]
fn a_time_is_disallowed_at_the_dump() {
    let script = r#"begin
  Post.create!(plain: Time.at(0))
  raise "written"
rescue Psych::DisallowedClass => e
  raise "wrong message: #{e.message}" unless e.message.include?("Time")
end
puts "disallowed"
"#;
    app().run_ruby(script).assert_passes();
}

/// A module an owner `extend`s is on its singleton class's ancestry, which constant lookup does not read: with
/// `Tools::JSON` defined, a bare `JSON` in the class body is still the stdlib's under `extend Tools`, and is `Tools::JSON`
/// under `include Tools`, `prepend Tools` or their `send` spellings.
#[test]
fn only_an_included_or_prepended_module_shadows_a_name() {
    let errors = |hook: &str| {
        emit_and_run::empty_app()
            .write("app/models/application_record.rb", APPLICATION_RECORD)
            .write("db/schema.rb", SCHEMA)
            .write("app/models/tools.rb", "module Tools\n  def noted(*) = nil\n\n  module JSON\n  end\nend\n")
            .write("app/models/post.rb", &format!("class Post < ApplicationRecord\n  {hook}\n  serialize :options, type: Array, coder: JSON\nend\n"))
            .check_errors()
    };
    let extended = errors("extend Tools");
    assert!(extended.is_empty(), "extend Tools: {extended:?}");
    // (a `send` is itself reported, so only whether the `serialize` is)
    let sent = errors("send(:extend, Tools)");
    assert!(!sent.iter().any(|e| e.contains("serialize")), "send(:extend, Tools): {sent:?}");
    for hook in ["include Tools", "prepend Tools", "send(:include, Tools)"] {
        let errors = errors(hook);
        assert!(errors.iter().any(|e| e.contains("serialize")), "{hook}: {errors:?}");
    }
}

const UNSCOPE_SCHEMA: &str = "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"posts\", force: :cascade do |t|\n    t.string \"title\"\n    t.string \"jarr\"\n    t.text \"other\"\n  end\nend\n";

const UNSCOPE_SCRIPT: &str = r#"got = []
got << Post.where(title: "x").unscope(where: :title).first_or_initialize.title
got << Post.where(jarr: [1]).unscope(where: :jarr).first_or_initialize.jarr
got << Post.where(title: "x").where(other: "o").unscope(where: :title).first_or_initialize.then { |r| [r.title, r.other] }
got << Post.where(jarr: [1]).unscope(where: :jarr).create!.reload.jarr
got << Post.where(jarr: [1]).first_or_initialize.jarr
raise "got: #{got.inspect}" unless got.inspect == '[nil, [], [nil, "o"], [], [1]]'
puts "unscoped seeds passed"
"#;

fn unscope_app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("db/schema.rb", UNSCOPE_SCHEMA)
        .write("app/models/post.rb", "class Post < ApplicationRecord\n  serialize :jarr, type: Array, coder: JSON\nend\n")
}

/// A record built through a relation takes its attributes from the conditions that remain: `unscope(where:)` of a
/// column drops that column's seed, a plain one's and an Array coded column's, and leaves the others'. The expected
/// values are Rails 8.1.4's.
#[test]
fn an_unscoped_column_seeds_nothing() {
    unscope_app().run_ruby(UNSCOPE_SCRIPT).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn an_unscoped_column_seeds_nothing_on_spinel() {
    unscope_app().run_spinel_with_db(UNSCOPE_SCRIPT).assert_passes();
}
