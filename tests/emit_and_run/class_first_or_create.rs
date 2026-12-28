//! `first_or_create`, `first_or_create!` and `first_or_initialize` called on a model class, by name or bare in one of
//! its class methods: Rails delegates them to `all`. Each expected value is ActiveRecord 8.1.4's.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/models/setting.rb",
            r#"class Setting < ApplicationRecord
  self.table_name = "articles"
  validates :title, presence: true

  def self.instance
    first_or_create!(title: "One", body: "A long enough body")
  end

  def self.on_self
    self.first_or_create(title: "Self")
  end

  def self.bare
    first_or_create!
  end

  def self.from_block
    first_or_create(body: "given") { |setting| setting.title = "from the block" }
  end

  def self.built
    first_or_initialize(body: "given") { |setting| setting.title = "built" }
  end
end
"#,
        )
        .write(
            "app/models/pinned_setting.rb",
            r#"class PinnedSetting < ApplicationRecord
  self.table_name = "articles"
  default_scope { where(title: "pinned") }

  def self.instance
    first_or_create!(body: "A long enough body")
  end
end
"#,
        )
        .write(
            "app/models/own_setting.rb",
            r#"class OwnSetting < ApplicationRecord
  self.table_name = "articles"

  def self.first_or_create!(attributes = nil)
    "its own"
  end

  def self.instance
    first_or_create!(title: "One")
  end
end
"#,
        )
        .write(
            "app/models/setting_calls.rb",
            r#"class SettingCalls
  def self.named(title)
    Setting.first_or_create!(title: title)
  end

  def self.soft
    Setting.first_or_create
  end

  def self.unsaved
    Setting.first_or_initialize(title: "unsaved")
  end

  def self.scoped(body)
    Setting.where(body: body).instance
  end

  def self.scoped_on_self(body)
    Setting.where(body: body).on_self
  end

  def self.scoped_built(title)
    Setting.where(created_at: nil, title: title).built
  end

  def self.scoping(body)
    Setting.where(body: body).scoping { Setting.first_or_create!(title: "scoping") }
  end
end
"#,
        )
}

const SCRIPT: &str = r##"
def check(name, got, want)
  raise "#{name}: #{got.inspect}, Rails #{want.inspect}" unless got == want
end

def seen(record)
  [record.title, record.body, record.persisted?, Article.count]
end

def empty
  Article.delete_all
end

empty
invalid = begin
  Setting.bare
rescue ActiveRecord::RecordInvalid => e
  e.message
end
check "bang, invalid", [invalid, Article.count], ["Validation failed: Title can't be blank", 0]
check "invalid", seen(SettingCalls.soft), [nil, nil, false, 0]
check "initialize", seen(SettingCalls.unsaved), ["unsaved", nil, false, 0]
check "initialize, block", seen(Setting.built), ["built", "given", false, 0]

check "implicit self", seen(Setting.instance), ["One", "A long enough body", true, 1]
log = Db.capture_sql do
  check "found", seen(Setting.instance), ["One", "A long enough body", true, 1]
  check "found by name", seen(SettingCalls.named("Two")), ["One", "A long enough body", true, 1]
  check "found, no arguments", seen(Setting.bare), ["One", "A long enough body", true, 1]
  check "found, block not run", seen(Setting.from_block), ["One", "A long enough body", true, 1]
end
check "writes for a found row", log.grep(/\A\s*(INSERT|UPDATE)/i), []

empty
check "by name", seen(SettingCalls.named("Two")), ["Two", nil, true, 1]
empty
check "self", seen(Setting.on_self), ["Self", nil, true, 1]
empty
check "block", seen(Setting.from_block), ["from the block", "given", true, 1]

check "default scope", seen(PinnedSetting.instance), ["pinned", "A long enough body", true, 2]
check "default scope, found", seen(PinnedSetting.instance), ["pinned", "A long enough body", true, 2]

check "a relation's class method", seen(SettingCalls.scoped_on_self("scoped")), ["Self", "scoped", true, 3]
check "a relation's class method, found", seen(SettingCalls.scoped("scoped")), ["Self", "scoped", true, 3]
check "a relation's class method, block", seen(SettingCalls.scoped_built("absent")), ["built", "given", false, 3]
check "scoping", seen(SettingCalls.scoping("in scoping")), ["scoping", "in scoping", true, 4]

check "the class's own", [OwnSetting.instance, OwnSetting.first_or_create!], ["its own", "its own"]
puts "class first_or_create passed"
"##;

#[test]
fn a_model_class_answers_first_or_create_through_all() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("class first_or_create passed"), "{}", run.stdout);
}

/// No other runtime has them on the class: each call is reported, not emitted.
#[test]
fn the_other_targets_report_it() {
    use roundhouse::project::BuildTarget;
    let model = |body: &str| {
        emit_and_run::real_blog().write(
            "app/models/setting.rb",
            &format!("class Setting < ApplicationRecord\n  self.table_name = \"articles\"\n\n  def self.instance\n    {body}\n  end\nend\n"),
        )
    };
    let reported = |body: &str, target| {
        let (_tree, errors) = model(body).emit(target);
        errors.iter().any(|e| e.contains("first_or_create on a model class"))
    };
    for target in [BuildTarget::Spinel, BuildTarget::Typescript, BuildTarget::Rust] {
        for body in ["first_or_create!(title: \"One\")", "self.first_or_create", "Setting.first_or_create!", "first_or_initialize(title: \"One\")"] {
            assert!(reported(body, target), "{target:?}: {body}");
        }
    }
    assert!(!reported("first_or_initialize", BuildTarget::Spinel));
    assert!(!reported("first_or_create!(title: \"One\")", BuildTarget::Jruby));
}

/// A module the class extends is nearer than `ActiveRecord::Base`: its method runs, on a relation too, and its own type
/// is the call's.
#[test]
fn an_extended_module_keeps_its_own() {
    let run = emit_and_run::real_blog()
        .write(
            "app/models/finders.rb",
            r#"module Finders
  def first_or_create(attributes = nil)
    "module create"
  end

  def first_or_initialize(attributes = nil)
    "module initialize"
  end
end
"#,
        )
        .write(
            "app/models/setting.rb",
            r#"class Setting < ApplicationRecord
  extend Finders
  self.table_name = "articles"

  def self.made
    first_or_create(title: "x")
  end

  def self.built
    first_or_initialize(title: "x")
  end

  def self.titled
    where(title: "x")
    first_or_create(title: "x")
  end
end
"#,
        )
        .write(
            "app/models/setting_calls.rb",
            r#"class SettingCalls
  def self.direct
    [Setting.made, Setting.built, Setting.first_or_create.upcase, Setting.first_or_initialize.upcase]
  end

  def self.scoped
    Setting.where(body: "b").titled
  end
end
"#,
        )
        .run_ruby(
            r##"
Article.delete_all
got = SettingCalls.direct + [SettingCalls.scoped, Article.count]
want = ["module create", "module initialize", "MODULE CREATE", "MODULE INITIALIZE", "module create", 0]
raise "#{got.inspect}, Rails #{want.inspect}" unless got == want
"##,
        );
    run.assert_passes();
}

/// The type of a method the extended module itself includes is the call's too.
#[test]
fn a_module_the_extended_one_includes_keeps_its_own() {
    let run = emit_and_run::real_blog()
        .write("app/models/inner.rb", "module Inner\n  def first_or_create(attributes = nil)\n    \"inner\"\n  end\nend\n")
        .write("app/models/finders.rb", "module Finders\n  include Inner\nend\n")
        .write("app/models/setting.rb", "class Setting < ApplicationRecord\n  extend Finders\n  self.table_name = \"articles\"\nend\n")
        .write("app/models/setting_calls.rb", "class SettingCalls\n  def self.go\n    Setting.first_or_create.upcase\n  end\nend\n")
        .run_ruby("raise SettingCalls.go.inspect unless SettingCalls.go == \"INNER\"\n");
    run.assert_passes();
}

/// An inherited class method calls the method of the class it runs on, on the class and on its relation.
#[test]
fn an_inherited_method_calls_the_subclass_own() {
    let run = emit_and_run::real_blog()
        .write(
            "app/models/finders.rb",
            "module Finders\n  def first_or_create!(attributes = nil)\n    \"module\"\n  end\nend\n",
        )
        .write(
            "app/models/base_setting.rb",
            r#"class BaseSetting < ApplicationRecord
  self.abstract_class = true

  def self.instance
    first_or_create!(body: "A long enough body")
  end

  def self.on_self
    self.first_or_create!(body: "A long enough body")
  end
end
"#,
        )
        .write("app/models/child_setting.rb", "class ChildSetting < BaseSetting\n  extend Finders\n  self.table_name = \"articles\"\nend\n")
        .write(
            "app/models/own_setting.rb",
            "class OwnSetting < BaseSetting\n  self.table_name = \"articles\"\n\n  def self.first_or_create!(attributes = nil)\n    \"own\"\n  end\nend\n",
        )
        .write("app/models/plain_setting.rb", "class PlainSetting < BaseSetting\n  self.table_name = \"articles\"\nend\n")
        .write(
            "app/models/setting_calls.rb",
            r#"class SettingCalls
  def self.overridden
    [
      ChildSetting.instance, ChildSetting.where(body: "b").instance, ChildSetting.where(body: "b").on_self,
      OwnSetting.instance, OwnSetting.where(body: "b").instance, OwnSetting.where(body: "b").on_self
    ]
  end

  def self.plain(title)
    PlainSetting.where(title: title).instance
  end
end
"#,
        )
        .run_ruby(
            r##"
Article.delete_all
got = SettingCalls.overridden + [Article.count]
want = ["module", "module", "module", "own", "own", "own", 0]
raise "#{got.inspect}, Rails #{want.inspect}" unless got == want
SettingCalls.plain("kept")
SettingCalls.plain("other")
SettingCalls.plain("other")
raise Article.count.to_s unless Article.count == 2
"##,
        );
    run.assert_passes();
}

/// Through a `has_many`, the record joins the owner's list, and an unsaved owner refuses it.
#[test]
fn a_class_method_called_on_an_association_creates_in_it() {
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/comment.rb",
            "  belongs_to :article\n",
            "  belongs_to :article\n\n  def self.made\n    first_or_create(commenter: \"c\", body: \"b\")\n  end\n",
        )
        .write("app/models/setting_calls.rb", "class SettingCalls\n  def self.go(article)\n    article.comments.made\n  end\nend\n")
        .run_ruby(
            r##"
Comment.delete_all
Article.delete_all
article = Article.create!(title: "t", body: "A long enough body")
article.comments.to_a
made = SettingCalls.go(article)
got = [made.article_id == article.id, article.comments.to_a.size, SettingCalls.go(article).id == made.id, Comment.count]
raise "#{got.inspect}, Rails [true, 1, true, 1]" unless got == [true, 1, true, 1]
begin
  SettingCalls.go(Article.new(title: "new"))
  raise "an unsaved owner created a comment"
rescue ActiveRecord::RecordNotSaved
end
raise Comment.count.to_s unless Comment.count == 1
"##,
        );
    run.assert_passes();
}

fn reports(overlay: emit_and_run::Overlay) -> usize {
    let (_tree, errors) = overlay.emit(roundhouse::project::BuildTarget::Spinel);
    errors.iter().filter(|e| e.contains("first_or_create on a model class")).count()
}

const PLAIN: &str = "class Setting < ApplicationRecord\n  self.table_name = \"articles\"\n\n  def self.instance\n    first_or_create!(title: \"One\")\n  end\nend\n";

/// Only the model's class method is reported: not a controller's own method of the name, and not a model's or a
/// module's that answers the call.
#[test]
fn a_method_of_the_apps_own_is_not_reported() {
    let controller = emit_and_run::real_blog().write(
        "app/controllers/settings_controller.rb",
        "class SettingsController < ApplicationController\n  def index\n    render plain: first_or_create!\n  end\n\n  private\n\n  def first_or_create!\n    \"custom\"\n  end\nend\n",
    );
    assert_eq!(reports(controller), 0);
    let extended = emit_and_run::real_blog()
        .write("app/models/finders.rb", "module Finders\n  def first_or_create!(attributes = nil)\n    \"module\"\n  end\nend\n")
        .write("app/models/setting.rb", &PLAIN.replace("  self.table", "  extend Finders\n  self.table"))
        .write("app/models/setting_calls.rb", "class SettingCalls\n  def self.go\n    Setting.first_or_create!\n  end\nend\n");
    assert_eq!(reports(extended), 0);
    // Defined in one file, reopened in another.
    for (own, class) in [("class Finder\n", "Finder"), ("class Setting < ApplicationRecord\n  self.table_name = \"articles\"\n", "Setting")] {
        let reopened = emit_and_run::real_blog()
            .write("app/models/first_file.rb", &format!("{own}  def self.first_or_create!(attributes = nil)\n    \"own\"\n  end\nend\n"))
            .write("app/models/second_file.rb", &format!("class {class}\n  def self.instance\n    first_or_create!\n  end\nend\n"))
            .write("app/models/setting_calls.rb", &format!("class SettingCalls\n  def self.go\n    {class}.first_or_create!\n  end\nend\n"));
        assert_eq!(reports(reopened), 0, "{class}");
    }
}

/// Another class's method of the name answers nothing here, and a receiver that is one of two classes is both.
#[test]
fn a_call_only_rails_answers_is_reported() {
    let unrelated = emit_and_run::real_blog()
        .write("app/models/setting.rb", PLAIN)
        .write("app/models/lead.rb", "class Lead\n  def first_or_create!(attributes = nil)\n    \"lead\"\n  end\nend\n");
    assert_eq!(reports(unrelated), 1);
    let either = emit_and_run::real_blog().write(
        "app/models/setting_calls.rb",
        "class SettingCalls\n  def self.go(flag)\n    (flag ? Article : Comment).first_or_create!\n  end\nend\n",
    );
    assert_eq!(reports(either), 1);
    let default = emit_and_run::real_blog().write(
        "app/models/setting.rb",
        &PLAIN.replace("instance\n    first_or_create!(title: \"One\")", "instance(record = first_or_create!(title: \"One\"))\n    record"),
    );
    assert_eq!(reports(default), 1);
}
