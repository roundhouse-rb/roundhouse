//! A class-body `self.data = [literal rows]` whose writer (an inherited class method, as active_hash's
//! `ActiveHash::Base.data=`) folds the rows' keys with `inject`, defines a reader per key with `define_method` guarded
//! by `instance_methods.include?`, defines a finder on `class << self; self; end` guarded by
//! `singleton_methods.include?`, and `insert`s each row; a `field` with a `default:` first writes it into a
//! class-side attribute Hash (`self.default_attributes ||= {}`, then `[]=`). The expansion defines those methods and runs the rest where the
//! call stood; plain Ruby with ActiveSupport passes the probe.

use super::emit_and_run;

const STATIC_BASE: &str = r#"class StaticBase
  class << self
    attr_accessor :default_attributes

    def the_meta_class
      class << self
        self
      end
    end

    def field_names
      @field_names ||= []
    end

    def all
      @records || []
    end

    def data=(rows)
      @records = nil
      auto_assign_fields(rows)
      rows.each do |row|
        insert new(row)
      end
    end

    def insert(record)
      @records ||= []
      @records << record
    end

    def auto_assign_fields(rows)
      (rows || []).inject([]) do |names, row|
        row.symbolize_keys!
        row.keys.each do |key|
          unless key.to_s == "id"
            names << key
          end
        end
        names
      end.uniq.each do |key|
        field key
      end
    end

    def field(name, options = {})
      name = name.to_sym
      field_names << name
      add_default_value(name, options[:default]) if options.key?(:default)
      define_reader(name, options[:default])
      define_finder(name)
    end

    def add_default_value(name, value)
      self.default_attributes ||= {}
      self.default_attributes[name] = value
    end

    def define_reader(name, default)
      unless instance_methods.include?(name)
        define_method(name) do
          attributes[name].nil? ? default : attributes[name]
        end
      end
    end

    def define_finder(name)
      method_name = :"find_by_#{name}"
      unless singleton_methods.include?(method_name)
        the_meta_class.instance_eval do
          define_method(method_name) do |value|
            all.detect { |record| record.public_send(name) == value }
          end
        end
      end
    end
  end

  attr_reader :attributes

  def initialize(attributes = {})
    @attributes = attributes
  end
end
"#;

/// The same base with its finder defined by `define_singleton_method`: the run-time `define_method` on
/// `the_meta_class` is reported on every target (as active_hash's own is), which keeps the Ruby lane from running.
const STATIC_BASE_RUNNABLE: &str = r#"class StaticBase
  class << self
    attr_accessor :default_attributes

    def the_meta_class
      class << self
        self
      end
    end

    def field_names
      @field_names ||= []
    end

    def all
      @records || []
    end

    def data=(rows)
      @records = nil
      auto_assign_fields(rows)
      rows.each do |row|
        insert new(row)
      end
    end

    def insert(record)
      @records ||= []
      @records << record
    end

    def auto_assign_fields(rows)
      (rows || []).inject([]) do |names, row|
        row.symbolize_keys!
        row.keys.each do |key|
          unless key.to_s == "id"
            names << key
          end
        end
        names
      end.uniq.each do |key|
        field key
      end
    end

    def field(name, options = {})
      name = name.to_sym
      field_names << name
      add_default_value(name, options[:default]) if options.key?(:default)
      define_reader(name, options[:default])
      define_finder(name)
    end

    def add_default_value(name, value)
      self.default_attributes ||= {}
      self.default_attributes[name] = value
    end

    def define_reader(name, default)
      unless instance_methods.include?(name)
        define_method(name) do
          attributes[name].nil? ? default : attributes[name]
        end
      end
    end

    def define_finder(name)
      method_name = :"find_by_#{name}"
      unless singleton_methods.include?(method_name)
        define_singleton_method(method_name) do |value|
          all.detect { |record| record.public_send(name) == value }
        end
      end
    end
  end

  attr_reader :attributes

  def initialize(attributes = {})
    @attributes = attributes
  end
end
"#;

const PLAN: &str = r#"class Plan < StaticBase
  field :tier, default: "free"

  self.data = [
    { id: 1, name: "basic", price: 100 },
    { id: 2, name: "pro", price: 300 }
  ]
end
"#;

const PROBE: &str = r#"got = [Plan.all.size, Plan.find_by_name("pro").price, Plan.field_names, Plan.all.first.name, Plan.respond_to?(:find_by_price), Plan.default_attributes, Plan.all.first.tier]
raise got.inspect unless got == [2, 300, [:tier, :name, :price], "basic", true, { tier: "free" }, "free"]
puts "probe passed"
"#;

const GEMS: &str = "vendor/bundle/ruby/3.4.0/gems";

/// The base ships in an installed gem, as active_hash's does: the Ruby family loads the gem itself, and the Spinel tree
/// compiles its source.
fn app() -> emit_and_run::Overlay {
    app_with(STATIC_BASE)
}

fn app_with(base: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("Gemfile.lock", "    debug (1.11.1)\n", "    static_base (1.0)\n    debug (1.11.1)\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  static_base\n")
        .write(".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n")
        .write(&format!("{GEMS}/static_base-1.0/lib/static_base.rb"), base)
        .write("app/models/plan.rb", PLAN)
}

#[test]
fn a_static_data_writer_defines_its_readers_and_finders_as_ruby_does() {
    // The Ruby tree loads the gem itself (`require "static_base"`), from where Bundler would put it.
    let lib = std::env::temp_dir().join(format!("roundhouse-static-base-{}", std::process::id())).join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("static_base.rb"), STATIC_BASE_RUNNABLE).unwrap();
    let run = app_with(STATIC_BASE_RUNNABLE).run_ruby_env(PROBE, &[("RUBYLIB", lib.to_str().unwrap())]);
    let _ = std::fs::remove_dir_all(lib.parent().unwrap());
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

/// On Spinel the gem's own writer keeps its run-time `define_method`s (reported there), but the class that calls it is
/// expanded: its `data=` call is not reported.
#[test]
fn a_static_data_writer_is_expanded_for_spinel() {
    let (emitted, errors) = app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.iter().all(|e| !e.contains("`data=`")), "{errors:#?}");
    // The finder `the_meta_class.instance_eval` defines is a class method, as on Ruby's singleton class.
    let plan = std::fs::read_to_string(emitted.join("app/models/plan.rb")).expect("plan.rb");
    assert!(plan.contains("def self.find_by_name(value)") && plan.contains("def name"), "{plan}");
}
