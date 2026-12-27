//! A class method an app writes to define methods (forem's
//! `Settings::Base.setting`, adapted from rails-settings-cached) is
//! expanded at each class-body call into the methods it defines. Its
//! arguments are captured as Ruby captures them: a literal is that
//! literal, any other value is evaluated once, where the call is.

use super::emit_and_run;

const BASE: &str = r###"class SettingsBase < ApplicationRecord
  self.abstract_class = true

  PROTECTED_KEYS = %w[var value].freeze

  class << self
    def setting(key, default: nil, type: :string)
      define_setting(key, default: default, type: type)
    end

    def keys
      @defined_settings.map { |s| s[:key] }
    end

    private

    def define_setting(key, default: nil, type: :string)
      key = key.to_s
      raise(ArgumentError, "Can't use '#{key}' as setting name") if key.in?(PROTECTED_KEYS)

      @defined_settings ||= []
      @defined_settings << { key: key, default: default, type: type }

      define_singleton_method(key) do |scope: nil|
        [1].each { |key| key.to_s }
        result = stored(key)
        result = default if result.nil?
        convert(type, result)
      end

      define_singleton_method(:"#{key}=") do |value|
        store(key, value)
        value
      end
    end

    def stored(key)
      (@values ||= {})[key]
    end

    def store(key, value)
      (@values ||= {})[key] = value.to_s
    end

    def convert(type, value)
      case type
      when :integer then value.to_i
      else value.to_s
      end
    end
  end
end
"###;

const SITE: &str = r#"class SiteConfig < SettingsBase
  self.table_name = :site_configs

  setting :community_name, type: :string, default: "Forem"
  setting :start_year, type: :integer, default: 2000 + 26
end
"#;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/models/settings_base.rb", BASE)
        .write("app/models/site_config.rb", SITE)
        .edit(
            "db/schema.rb",
            "  add_foreign_key",
            "  create_table \"site_configs\", force: :cascade do |t|\n    t.string \"var\"\n    t.text \"value\"\n  end\n\n  add_foreign_key",
        )
}

const ASSERTIONS: &str = r##"got = [SiteConfig.community_name, SiteConfig.start_year.to_s]
SiteConfig.community_name = "Dev"
SiteConfig.start_year = 2030
got = got + [SiteConfig.community_name, SiteConfig.start_year.to_s] + SiteConfig.keys
raise got.inspect unless got == ["Forem", "2026", "Dev", "2030", "community_name", "start_year"]
puts "class macros passed"
"##;

#[test]
fn a_setting_macro_defines_its_methods() {
    app().run_ruby(ASSERTIONS).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_setting_macro_defines_its_methods_on_spinel() {
    app().run_spinel(ASSERTIONS).assert_passes();
}

/// The macro itself is gone once each call of it expanded: Spinel refused the computed names in it, which nothing runs.
#[test]
fn an_expanded_macro_leaves_the_spinel_tree() {
    use roundhouse::project::BuildTarget;
    let (emitted, errors) = app().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let base = std::fs::read_to_string(emitted.join("app/models/settings_base.rb")).expect("the base class");
    assert!(!base.contains("define_setting") && base.contains("def self.stored"), "{base}");
    // Called when the program runs too: it stays, and is reported.
    let (_, errors) = app()
        .edit("app/models/article.rb", "class Article < ApplicationRecord", "class Article < ApplicationRecord\n  def self.add_setting(name) = SiteConfig.setting(name)\n")
        .emit(BuildTarget::Spinel);
    assert!(errors.iter().any(|e| e.contains("with a name computed when it runs")), "{errors:#?}");
    // So does one a plain class's own macro writes from text.
    let (_, errors) = app()
        .write(
            "app/models/setting_door.rb",
            "class SettingDoor\n  def self.opens(word)\n    class_eval(\"def self.#{word}(name); SiteConfig.setting(name); end\")\n  end\n\n  opens :add_setting\nend\n",
        )
        .emit(BuildTarget::Spinel);
    assert!(errors.iter().any(|e| e.contains("with a name computed when it runs")), "{errors:#?}");
}

/// A guard the call's arguments do not decide leaves the call as it was,
/// reported, rather than dropping the methods it would have defined.
#[test]
fn a_macro_it_cannot_run_is_reported() {
    let (_emitted, errors) = app()
        .edit("app/models/site_config.rb", "  setting :start_year", "  setting :nickname, type: (Time.now.year > 2000 ? :string : :integer)\n  setting :start_year")
        .edit("app/models/settings_base.rb", "      key = key.to_s\n", "      key = key.to_s\n      raise ArgumentError, \"bad type\" unless type == :string || type == :integer\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("`setting` defines methods this call does not expand")), "{errors:#?}");
}

/// The expansion runs the macro's writes to the class's own state in the
/// calling class's body, which no strict target carries.
#[test]
fn a_class_body_state_write_is_unsupported_on_strict_targets() {
    let refused = std::panic::catch_unwind(|| { app().emit(roundhouse::project::BuildTarget::Rust); }).expect_err("the Rust emit refuses");
    let message = refused.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(message.contains("class-instance-variable initialization is not supported"), "{message}");
}

/// A rescue list with a splat (`rescue ArgumentError, *ERRORS => e`) in a
/// definition's block is not an argument splat: the IR keeps it as written
/// (a `Splat` among the rescue clause's classes), so the expansion keeps
/// the definition instead of refusing the macro (#1044).
#[test]
fn a_definition_rescuing_a_splatted_error_list_is_expanded() {
    let (_emitted, errors) = app()
        .edit(
            "app/models/settings_base.rb",
            "    def keys\n",
            "    def guarded(name)\n      define_singleton_method(name) do |hash, key|\n        begin\n          hash.fetch(key)\n        rescue ArgumentError, *LOOKUP_ERRORS => e\n          \"rescued #{e.class}\"\n        end\n      end\n    end\n\n    def keys\n",
        )
        .edit("app/models/settings_base.rb", "  PROTECTED_KEYS", "  LOOKUP_ERRORS = [KeyError, IndexError].freeze\n\n  PROTECTED_KEYS")
        .edit("app/models/site_config.rb", "  setting :community_name", "  guarded :lookup\n  setting :community_name")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(!errors.iter().any(|e| e.contains("defines methods this call does not expand")), "{errors:#?}");
}

#[test]
fn a_definition_rescuing_a_splatted_error_list_runs() {
    app()
        .edit(
            "app/models/settings_base.rb",
            "    def keys\n",
            "    def guarded(name)\n      define_singleton_method(name) do |hash, key|\n        begin\n          hash.fetch(key)\n        rescue ArgumentError, *LOOKUP_ERRORS => e\n          \"rescued #{e.class}\"\n        end\n      end\n    end\n\n    def keys\n",
        )
        .edit("app/models/settings_base.rb", "  PROTECTED_KEYS", "  LOOKUP_ERRORS = [KeyError, IndexError].freeze\n\n  PROTECTED_KEYS")
        .edit("app/models/site_config.rb", "  setting :community_name", "  guarded :lookup\n  setting :community_name")
        .run_ruby(
            "got = [SiteConfig.lookup({ \"a\" => 1 }, \"a\").to_s, SiteConfig.lookup({}, \"b\")]\nraise got.inspect unless got == [\"1\", \"rescued KeyError\"]\nputs \"splat rescue passed\"\n",
        )
        .assert_passes();
}

/// Control: an argument splat in the same definition is still one the
/// expansion would erase, so the macro is still refused.
#[test]
fn a_definition_with_an_argument_splat_is_still_refused() {
    let (_emitted, errors) = app()
        .edit(
            "app/models/settings_base.rb",
            "    def keys\n",
            "    def guarded(name)\n      define_singleton_method(name) do |hash, key|\n        begin\n          hash.fetch(*[key])\n        rescue ArgumentError, *LOOKUP_ERRORS => e\n          \"rescued #{e.class}\"\n        end\n      end\n    end\n\n    def keys\n",
        )
        .edit("app/models/settings_base.rb", "  PROTECTED_KEYS", "  LOOKUP_ERRORS = [KeyError, IndexError].freeze\n\n  PROTECTED_KEYS")
        .edit("app/models/site_config.rb", "  setting :community_name", "  guarded :lookup\n  setting :community_name")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("`guarded` defines methods this call does not expand")), "{errors:#?}");
}

/// A macro reads a list its class inherits (`NAMES` on the root, the loop in the subclass), and a subclass that
/// shadows the name does not change what the inherited macro reads, as Ruby's lexical-then-ancestor lookup.
#[test]
fn an_inherited_list_constant_folds_from_where_the_macro_is_written() {
    let run = emit_and_run::real_blog()
        .write(
            "app/models/macro_root.rb",
            "class MacroRoot\n  NAMES = %i[alpha beta].freeze\nend\n",
        )
        .write(
            "app/models/macro_leaf.rb",
            "class MacroLeaf < MacroRoot\n  def self.install\n    NAMES.each do |n|\n      define_method(\"#{n}_name\") { n.to_s }\n    end\n  end\nend\n",
        )
        .write("app/models/macro_thing.rb", "class MacroThing < MacroLeaf\n  NAMES = %i[gamma].freeze\n  install\nend\n")
        .run_ruby(
            "t = MacroThing.new\ngot = [t.alpha_name, t.beta_name, t.respond_to?(:gamma_name)]\nraise \"got #{got.inspect}\" unless got == [\"alpha\", \"beta\", false]\nputs \"inherited constant passed\"\n",
        );
    run.assert_passes();
    assert!(run.stdout.contains("inherited constant passed"), "{}", run.stdout);
}

/// The class the macro is written in assigns the name a value that does not fold: that value hides the root's, so the
/// root's list is not read in its place and the macro is not expanded from it.
#[test]
fn a_nearer_unfoldable_list_hides_the_inherited_one() {
    let (_emitted, errors) = emit_and_run::real_blog()
        .write("app/models/macro_root.rb", "class MacroRoot\n  NAMES = %i[alpha beta].freeze\nend\n")
        .write(
            "app/models/macro_leaf.rb",
            "class MacroLeaf < MacroRoot\n  NAMES = ENV.fetch(\"NAMES\", \"gamma\").split(\",\").map(&:to_sym)\n\n  def self.install\n    NAMES.each do |n|\n      define_method(\"#{n}_name\") { n.to_s }\n    end\n  end\nend\n",
        )
        .write("app/models/macro_thing.rb", "class MacroThing < MacroLeaf\n  install\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("`install` defines methods this call does not expand")), "{errors:#?}");
}

/// A macro's default (`def self.install(names = NAMES)`) is read where the method is written, as Ruby evaluates it:
/// the root's list, though a subclass between assigns the name too.
#[test]
fn a_default_reads_its_methods_own_constant() {
    let run = emit_and_run::real_blog()
        .write(
            "app/models/macro_root.rb",
            "class MacroRoot\n  NAMES = %i[alpha].freeze\n\n  def self.install(names = NAMES)\n    names.each do |n|\n      define_method(\"#{n}_name\") { n.to_s }\n    end\n  end\nend\n",
        )
        .write("app/models/macro_leaf.rb", "class MacroLeaf < MacroRoot\n  NAMES = %i[beta].freeze\nend\n")
        .write("app/models/macro_thing.rb", "class MacroThing < MacroLeaf\n  install\nend\n")
        .run_ruby("t = MacroThing.new\ngot = [t.alpha_name, t.respond_to?(:beta_name)]\nraise \"got #{got.inspect}\" unless got == [\"alpha\", false]\nputs \"default constant passed\"\n");
    run.assert_passes();
    assert!(run.stdout.contains("default constant passed"), "{}", run.stdout);
}

/// discourse's `DiscoursePluginRegistry.define_register`: a plain class's
/// own macro guards on `respond_to?` of the name it defines, records it in
/// a class variable, aliases one singleton method under another name and
/// yields itself when given a block. The guard answers as the class body
/// sees it at that call, the record runs in the class body, and the alias
/// is a copy of the method as the run defined it.
const REGISTRY: &str = r##"class PluginRegistry
  @@register_names = Set.new

  def self.define_register(register_name, type)
    return if respond_to?(register_name)
    @@register_names << register_name

    define_singleton_method(register_name) do
      instance_variable_get(:"@#{register_name}") ||
        instance_variable_set(:"@#{register_name}", type.new)
    end

    define_method(register_name) { self.class.public_send(register_name) }
  end

  def self.define_filtered_register(register_name)
    return if respond_to?(register_name)
    define_register(register_name, Array)

    singleton_class.alias_method :"_raw_#{register_name}", :"#{register_name}"

    define_singleton_method(register_name) do
      public_send(:"_raw_#{register_name}").filter_map { |h| h[:value] if h[:enabled] }.uniq
    end

    define_singleton_method("register_#{register_name.to_s.singularize}") do |value, enabled|
      public_send(:"_raw_#{register_name}") << { enabled: enabled, value: value }
    end

    yield(self) if block_given?
  end

  define_register :javascripts, Set
  define_register :javascripts, Hash
  define_filtered_register :stylesheets
end
"##;

const REGISTRY_ASSERTIONS: &str = r##"PluginRegistry.javascripts << "a.js"
PluginRegistry.register_stylesheet("x.css", true)
PluginRegistry.register_stylesheet("y.css", false)
PluginRegistry.register_stylesheet("x.css", true)
got = [PluginRegistry.javascripts.to_a, PluginRegistry.new.javascripts.class.name, PluginRegistry.stylesheets, PluginRegistry._raw_stylesheets.size, PluginRegistry.class_variable_get(:@@register_names).to_a.map(&:to_s)]
raise got.inspect unless got == [["a.js"], "Set", ["x.css"], 3, ["javascripts", "stylesheets"]]
puts "registry macros passed"
"##;

fn registry_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/plugin_registry.rb", REGISTRY)
}

#[test]
fn a_registry_macro_guarded_on_respond_to_defines_its_methods() {
    let (_emitted, errors) = registry_app().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    registry_app().run_ruby(REGISTRY_ASSERTIONS).assert_passes();
}

/// A class that `extend`s a module the program does not define may answer
/// any name on its class side: the guard is not answered, and the call is
/// reported rather than expanded past a method the module may provide.
#[test]
fn a_registry_macro_beside_an_unknown_extend_is_reported() {
    let errors = emit_and_run::real_blog()
        .write("app/models/plugin_registry.rb", &REGISTRY.replacen("class PluginRegistry\n", "class PluginRegistry\n  extend Forwardable\n", 1))
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("`define_register` defines methods this call does not expand")), "{errors:#?}");
}

/// A macro of a base class in another file, whose stored value reads the
/// default its caller gave: the expansion's constants keep that order.
fn stored_field_app(above: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/models/stored_field.rb",
            "class StoredField\n  attr_reader :key, :default\n\n  def self.generate(key:, default:)\n    new(key, default)\n  end\n\n  def initialize(key, default)\n    @key = key\n    @default = default\n  end\nend\n",
        )
        .write(
            "app/models/stored_base.rb",
            "class StoredBase < ApplicationRecord\n  self.abstract_class = true\n\n  class << self\n    def field(key, default: nil)\n      key = key.to_s\n      field = ::StoredField.generate(key: key, default: default)\n      define_singleton_method(key) { field.default }\n    end\n  end\nend\n",
        )
        .write(
            "app/models/stored_setting.rb",
            &format!("class StoredSetting < StoredBase\n  self.table_name = \"articles\"\n{above}  field :site_name, default: ENV.fetch(\"PROBE_SITE_NAME\", \"Blog\")\nend\n"),
        )
}

const STORED_FIELD_CHECK: &str = "raise StoredSetting.site_name.inspect unless StoredSetting.site_name == \"Blog\"\nputs \"ok\"\n";

#[test]
fn a_macros_constant_follows_the_one_it_reads() {
    stored_field_app("").run_ruby(STORED_FIELD_CHECK).assert_passes();
}

/// The call stands further into its file than the macro into its own.
#[test]
fn a_macros_constant_follows_the_one_it_reads_far_down_a_file() {
    stored_field_app(&"  # a comment line above the call\n".repeat(60)).run_ruby(STORED_FIELD_CHECK).assert_passes();
}

/// The values are Ruby's. What a macro computes, and what it writes to the class between, keep the order the macro
/// ran them in, for each of its calls: written in another file or the class's own, called on a plain class or a
/// model, directly or from a Concern's block.
#[test]
fn a_macros_constants_and_class_state_keep_the_order_it_ran_them_in() {
    let steps = "  def self.install(name, given)\n    @value = given\n    held = @value.to_s\n    @value = held + \"!\"\n    last = @value.to_s\n    define_method(name) { [given, held, last] }\n  end\n";
    let filler = "  # A comment to move the call down its file.\n".repeat(40);
    emit_and_run::real_blog()
        .write("app/models/step_base.rb", &format!("class StepBase\n{steps}end\n"))
        .write("app/models/step_child.rb", "class StepChild < StepBase\n  install :one, 1\n  install :two, 1 + 1\nend\n")
        .write("app/models/step_far.rb", &format!("class StepFar < StepBase\n{filler}  install :one, 1\n  install :two, 2\nend\n"))
        .write("app/models/step_own.rb", &format!("class StepOwn\n{steps}\n  install :one, 1\n  install :two, 2\nend\n"))
        .write("app/models/concerns/stepped.rb", "module Stepped\n  extend ActiveSupport::Concern\n\n  included do\n    install :one, 1\n    install :two, 2\n  end\nend\n")
        .write("app/models/step_mixed.rb", "class StepMixed < StepBase\n  include Stepped\nend\n")
        .run_ruby("want = [[1, \"1\", \"1!\"], [2, \"2\", \"2!\"]]\n[StepChild, StepFar, StepOwn, StepMixed].each do |c|\n  got = [c.new.one, c.new.two]\n  raise \"#{c}: #{got.inspect}\" unless got == want\nend\nputs \"ok\"\n")
        .assert_passes();
}

/// A macro that uses a method it has just defined, or asks for one it defines next. The values are Ruby's.
#[test]
fn a_macro_uses_the_methods_it_has_defined_by_then() {
    for (define, call) in [("class_eval { def label = 4 }", "new.label"), ("attr_accessor :label", "new.label.inspect")] {
        let want = if define.starts_with("attr") { "\"nil\"" } else { "4" };
        let run = |body: String, want: &str| {
            emit_and_run::empty_app()
                .write("app/models/gauge.rb", &format!("class Gauge\n  def self.install(given)\n    define_method(:held) {{ given }}\n{body}  end\n\n  def self.seen\n    @seen\n  end\n\n  install 1\nend\n"))
                .run_ruby(&format!("got = [Gauge.seen, Gauge.new.held, Gauge.new.respond_to?(:label)]\nraise got.inspect unless got == [{want}, 1, true]\nputs \"ok\"\n"))
                .assert_passes();
        };
        run(format!("    {define}\n    @seen = {call}\n"), want);
        run(format!("    @seen = instance_methods(false).include?(:label)\n    {define}\n"), "false");
    }
}
