//! A macro that `class_eval`s a String holding the class's own state and `#{self.object_id}` (CarrierWave's
//! `add_config`). Expected values are ActiveSupport's.

use super::emit_and_run;

const SETTINGS: &str = r##"module Settings
  extend ActiveSupport::Concern

  included do
    add_config :root
    add_config :depth
  end

  module ClassMethods
    def add_config(name)
      class_eval <<-RUBY, __FILE__, __LINE__ + 1
        @#{name} = nil

        def self.#{name}(value=nil)
          @#{name} = value unless value.nil?
          return @#{name} if self.object_id == #{self.object_id} || defined?(@#{name})
          superclass.#{name}
        end
      RUBY
    end
  end
end
"##;

const STORE: &str = r#"class Store
  include Settings
end

class SubStore < Store
end
"#;

const SCRIPT: &str = r#"
raise "unset #{Store.root.inspect}" unless Store.root.nil?
Store.root("a")
Store.depth(1)
raise "inherited #{SubStore.root}" unless SubStore.root == "a"
SubStore.root("b")
raise "override #{[SubStore.root, Store.root]}" unless [SubStore.root, Store.root] == ["b", "a"]
raise "other #{SubStore.depth}" unless SubStore.depth == 1
puts "settings passed"
"#;

#[test]
fn a_config_macro_that_compares_object_ids_defines_its_readers() {
    let run = emit_and_run::real_blog()
        .write("app/models/settings.rb", SETTINGS)
        .write("app/models/store.rb", STORE)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("settings passed"), "{}", run.stdout);
}
