//! `serialize :col, coder: Coder, default: …` with a coder class of the app's or a gem's (solid_queue's
//! `RecurringTask`, `serialize :arguments, coder: Arguments, default: []`): Rails reads the column through
//! `Coder.load` (a NULL too, a new record's through `default:`), writes it through `Coder.dump`, a value the coder reads
//! NULL as written NULL, and keeps a change made in place. It was dropped, so the column read its raw text.
//! `WANT` is Rails 8.1.4's answer.

use super::emit_and_run;

const ARGS: &str = r#"class Args
  def self.load(data)
    data.nil? ? [] : JSON.parse(data)
  end

  def self.dump(data)
    JSON.generate(Array(data))
  end
end
"#;

const TASK: &str = r#"class Task < ApplicationRecord
  serialize :arguments, coder: Args, default: []
end
"#;

const SEEDED: &str = r#"class Seeded < ApplicationRecord
  self.table_name = "tasks"
  serialize :arguments, coder: Args, default: [9]
end
"#;

const COUNTED: &str = r#"class Counted < ApplicationRecord
  self.table_name = "tasks"
  serialize :arguments, coder: Args, default: 9
end
"#;

const LAZY: &str = r#"class Lazy < ApplicationRecord
  self.table_name = "tasks"
  serialize :arguments, coder: Args, default: -> { [7] }
end
"#;

const BOXED: &str = r#"class Boxed < ApplicationRecord
  self.table_name = "boxes"
  serialize :arguments, coder: Args
end
"#;

const MY_CODERS: &str = r#"module MyCoders
  class JSON
    def self.load(data)
      data.nil? ? [:none] : data.split(",")
    end

    def self.dump(data)
      Array(data).join(",")
    end
  end
end
"#;

const CODED: &str = r#"class Coded < ApplicationRecord
  self.table_name = "tasks"
  serialize :arguments, coder: MyCoders::JSON
end
"#;

const SCOPED: &str = r#"class ScopedArgs < ApplicationRecord
  self.table_name = "tasks"
  serialize :arguments, coder: Args
  default_scope { where(arguments: "x") }
end
"#;

const APPLICATION_RECORD: &str = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";

const SCHEMA: &str = r#"ActiveRecord::Schema.define do
  create_table "tasks", force: :cascade do |t|
    t.text "arguments"
    t.string "name"
  end
  create_table "boxes", force: :cascade do |t|
    t.text "arguments", default: "[1]"
  end
end
"#;

const SCRIPT: &str = r#"def raw(id)
  ActiveRecord::Base.connection.select_value("select arguments from tasks where id = #{id}")
end
got = []
t = Task.new(name: "a")
got << t.arguments
t.save!
got << raw(t.id)
t2 = Task.create!(name: "b", arguments: [1, "x"])
got << raw(t2.id)
got << Task.find(t2.id).arguments
r = Task.find(t2.id)
r.arguments << 2
r.save!
got << Task.find(t2.id).arguments
n = Task.new(name: "n", arguments: nil)
got << n.arguments
n.save!
got << raw(n.id)
e = Seeded.new(name: "e")
got << e.arguments
e.save!
got << raw(e.id)
got << Seeded.find(n.id).arguments
g = Seeded.new(name: "g")
g.save!
got << raw(g.id)
h = Seeded.new(name: "h", arguments: nil)
got << h.arguments
h.save!
got << raw(h.id)
got << Counted.new.arguments
got << Lazy.new.arguments
h2 = Seeded.new(name: "h2")
h2.arguments
h2.arguments = nil
got << h2.arguments
h2.save!
got << raw(h2.id)
b = Boxed.new
got << b.arguments
b.save!
got << ActiveRecord::Base.connection.select_value("select arguments from boxes where id = #{b.id}")
c = Coded.new(arguments: ["a", "b"])
c.save!
got << raw(c.id)
got << Coded.find(c.id).arguments
got << Coded.new.arguments
sa = ScopedArgs.new(name: "sa")
got << sa.arguments
sa.save!
got << raw(sa.id)
"#;

const WANT: &str = r#"[[], nil, "[1,\"x\"]", [1, "x"], [1, "x", 2], [], nil, [9], "[9]", [], "[9]", [], nil, [9], [7], [], nil, [1], "[1]", "a,b", ["a", "b"], [:none], ["x"], "[\"x\"]"]"#;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("db/schema.rb", SCHEMA)
        .write("app/models/args.rb", ARGS)
        .write("app/models/task.rb", TASK)
        .write("app/models/seeded.rb", SEEDED)
        .write("app/models/counted.rb", COUNTED)
        .write("app/models/lazy.rb", LAZY)
        .write("app/models/boxed.rb", BOXED)
        .write("app/models/my_coders.rb", MY_CODERS)
        .write("app/models/coded.rb", CODED)
        .write("app/models/scoped_args.rb", SCOPED)
}

#[test]
fn a_coder_class_serializes_its_column_as_rails_does() {
    app().run_ruby(&format!("{SCRIPT}raise \"got: #{{got.inspect}}\" unless got.inspect == {WANT:?}\nputs \"serialize coder passed\"\n")).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_coder_class_serializes_its_column_as_rails_does_on_spinel() {
    app().run_spinel_with_db(&format!("{SCRIPT}raise \"got: #{{got.inspect}}\" unless got.inspect == {WANT:?}\nputs \"serialize coder passed\"\n")).assert_passes();
}

/// A target without the Ruby family's runtime refuses the declaration rather than read the column's stored text.
#[test]
fn a_strict_target_refuses_a_coder_class() {
    let (_tree, errors) = app().emit(roundhouse::project::BuildTarget::Typescript);
    assert!(errors.iter().any(|e| e.contains("through a coder class")), "{errors:?}");
}

/// A `serialize` with no column stays the reported gap rather than stopping the build.
#[test]
fn a_bare_serialize_stays_reported() {
    let errors = emit_and_run::empty_app()
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("db/schema.rb", SCHEMA)
        .write("app/models/task.rb", "class Task < ApplicationRecord\n  serialize\nend\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("serialize")), "{errors:?}");
}

/// A Proc default that calls a method without a receiver reads the class there (Rails calls it with the class as
/// self): it is not moved into the record's reader, and stays reported.
#[test]
fn a_proc_default_that_reads_its_self_stays_reported() {
    let (_tree, errors) = emit_and_run::empty_app()
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("db/schema.rb", SCHEMA)
        .write("app/models/args.rb", ARGS)
        .write("app/models/task.rb", "class Task < ApplicationRecord\n  serialize :arguments, coder: Args, default: -> { initial }\n\n  def self.initial = [3]\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("serialize")), "{errors:?}");
    // ...nor a `proc { … }` one, nor one that keeps state on its self (`@seed ||= …`)
    // ...nor a constant or a call (Rails evaluates it once, at the declaration), nor a `method(:initial)`
    for default in [
        "proc { initial }",
        "-> { @seed ||= [3] }",
        "->(seed = initial) { seed }",
        "-> { [1].map(&method(:initial)) }",
        "Task::SEED",
        "Task.initial",
    ] {
        let (_tree, errors) = emit_and_run::empty_app()
            .write("app/models/application_record.rb", APPLICATION_RECORD)
            .write("db/schema.rb", SCHEMA)
            .write("app/models/args.rb", ARGS)
            .write("app/models/task.rb", &format!("class Task < ApplicationRecord\n  serialize :arguments, coder: Args, default: {default}\n\n  def self.initial = [3]\nend\n"))
            .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("serialize")), "{default}: {errors:?}");
    }
}

/// A coder class without its own `load` and `dump` is one Rails builds with `new(attr_name, type)` and asks through
/// its instance: not claimed, so the declaration stays reported.
#[test]
fn a_coder_class_with_instance_methods_stays_reported() {
    let (_tree, errors) = emit_and_run::empty_app()
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("db/schema.rb", SCHEMA)
        .write("app/models/args.rb", "class Args\n  def initialize(attr, type)\n  end\n\n  def load(data) = data\n\n  def dump(data) = data\nend\n")
        .write("app/models/task.rb", "class Task < ApplicationRecord\n  serialize :arguments, coder: Args\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("serialize")), "{errors:?}");
}

/// solid_queue's `serialize :arguments, coder: Arguments, default: []` in `SolidQueue::RecurringTask`: a coder named
/// from the model's namespace, its `load` and `dump` in `class << self`, is the class Ruby resolves there.
#[test]
fn a_coder_named_from_the_models_namespace_is_claimed() {
    let app = emit_and_run::empty_app()
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"solid_queue_recurring_tasks\", force: :cascade do |t|\n    t.text \"arguments\"\n  end\nend\n")
        .write("app/models/solid_queue/recurring_task/arguments.rb", "module SolidQueue\n  class RecurringTask::Arguments\n    class << self\n      def load(data)\n        data.nil? ? [] : data.split(\",\")\n      end\n\n      def dump(data)\n        Array(data).join(\",\")\n      end\n    end\n  end\nend\n")
        .write("app/models/solid_queue/recurring_task.rb", "module SolidQueue\n  class RecurringTask < ApplicationRecord\n    self.table_name = \"solid_queue_recurring_tasks\"\n    serialize :arguments, coder: Arguments, default: []\n  end\nend\n");
    app.run_ruby("t = SolidQueue::RecurringTask.create!(arguments: [\"a\", \"b\"])\ngot = [SolidQueue::RecurringTask.new.arguments, SolidQueue::RecurringTask.find(t.id).arguments, ActiveRecord::Base.connection.select_value(\"select arguments from solid_queue_recurring_tasks where id = #{t.id}\")]\nraise \"got: #{got.inspect}\" unless got == [[], [\"a\", \"b\"], \"a,b\"]\nputs \"relative coder passed\"\n").assert_passes();
}
