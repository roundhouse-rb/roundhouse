//! A form object over records it holds in `attr_accessor`s: it delegates
//! to them, and collects their errors into its own with `errors.import`.
//! The shape is mei's `PostForm`.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "topics", force: :cascade do |t|
    t.string "title"
  end
  create_table "posts", force: :cascade do |t|
    t.string "content"
    t.integer "topic_id"
  end
end
"#;

const FORM: &str = r#"class PostForm
  include ActiveModel::Model

  attr_accessor :topic, :post
  delegate :title, :shout, to: :topic
  delegate :content, to: :post

  def valid?
    validity = true
    errors.clear
    [post, topic].each do |object|
      if !object.valid?
        validity = false
        object.errors.each do |error|
          errors.import(error)
        end
      end
    end
    validity
  end
end
"#;

fn app(form: &str) -> emit_and_run::Overlay {
    app_at("app/models/post_form.rb", form)
}

fn app_at(path: &str, form: &str) -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write(
            "app/models/topic.rb",
            "class Topic < ApplicationRecord\n  has_many :posts\n  validates :title, presence: true\n\n  def shout\n    \"#{title}!\"\n  end\nend\n",
        )
        .write("app/models/post.rb", "class Post < ApplicationRecord\n  validates :content, presence: true\nend\n")
        .write(path, form)
}

const SCRIPT: &str = r#"form = PostForm.new(topic: Topic.new(title: "Hi"), post: Post.new(content: "Body"))
raise "delegated: #{[form.title, form.shout, form.content].inspect}" unless [form.title, form.shout, form.content] == ["Hi", "Hi!", "Body"]
raise "valid: #{form.errors.inspect}" unless form.valid?
form.topic = Topic.new(title: "")
form.post = Post.new(content: "")
2.times do
  raise "should be invalid" if form.valid?
  raise "messages: #{form.errors.inspect}" unless form.errors == ["Content can't be blank", "Title can't be blank"]
  attributes = form.error_details.map { |e| e.attribute }
  raise "details: #{attributes.inspect}" unless attributes == ["content", "title"]
end
form.topic = Topic.new(title: "Back")
form.post = Post.new(content: "Again")
raise "still invalid" unless form.valid? && form.errors.empty?
puts "form object passed"
"#;

#[test]
fn a_form_object_delegates_to_its_accessors_and_imports_their_errors() {
    let run = app(FORM).run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("form object passed"));
}

/// The same class where mei keeps it. A result class above it in the file
/// is carried too.
#[test]
fn a_form_object_in_app_services_runs_as_in_app_models() {
    for module in ["Model", "API"] {
        let form = FORM.replace("ActiveModel::Model", &format!("ActiveModel::{module}"));
        let run = app_at("app/services/post_form.rb", &format!("{form}\nclass PostFormResult\n  def ok\n    \"yes\"\n  end\nend\n"))
            .run_ruby(&format!("{SCRIPT}raise 'beside' unless PostFormResult.new.ok == 'yes'\nputs 'beside passed'\n"));
        run.assert_passes();
        assert!(run.stdout.contains("beside passed"), "{module}: {}", run.stdout);
    }
}

/// A subclass of a form outside `app/models`, in another directory.
#[test]
fn a_subclass_of_a_form_outside_app_models_is_a_form() {
    emit_and_run::empty_app()
        .write("app/forms/base_form.rb", "class BaseForm\n  include ActiveModel::Model\n  attr_accessor :name\n  validates :name, presence: true\nend\n")
        .write("app/services/signup_form.rb", "class SignupForm < BaseForm\n  attr_accessor :email\n  validates :email, presence: true\nend\n")
        .run_ruby("f = SignupForm.new(name: '', email: '')\nraise 'valid' if f.valid?\nraise f.errors.inspect unless f.errors == [\"Name can't be blank\", \"Email can't be blank\"]\nraise 'invalid' unless SignupForm.new(name: 'a', email: 'b').valid?\nputs 'ok'\n")
        .assert_passes();
}

/// Its own constructor and ivars are kept (discourse's `Wizard::StepUpdater`).
#[test]
fn a_form_in_lib_keeps_its_own_initialize() {
    emit_and_run::empty_app()
        .write("lib/step_updater.rb", "class StepUpdater\n  include ActiveModel::Model\n  attr_accessor :refresh_required, :fields\n\n  def initialize(user, fields)\n    @user = user\n    @refresh_required = false\n    @fields = fields\n  end\n\n  def update\n    errors.add(:base, \"no user\") if @user.nil?\n  end\n\n  def success?\n    @errors.blank?\n  end\nend\n")
        .run_ruby("s = StepUpdater.new(nil, [1])\nraise 'before' unless s.success? && s.fields == [1]\ns.update\nraise 'after' if s.success?\nraise s.errors.inspect unless s.errors == ['no user']\nputs 'ok'\n")
        .assert_passes();
}

/// `attr_writer` alone gives the delegate nothing to read.
#[test]
fn a_delegate_to_a_writer_only_attribute_stays_an_error() {
    let errors = app("class PostForm\n  include ActiveModel::Model\n  attr_writer :topic\n  delegate :title, to: :topic\nend\n").check_errors();
    assert!(errors.iter().any(|e| e.contains("delegate")), "{errors:?}");
}

/// The untyped object may be an instance of a class whose `errors` is a
/// record's, handed on: it has no `error_details` to iterate, so the
/// import stays refused rather than failing as it runs.
#[test]
fn an_import_stays_an_error_beside_another_class_that_answers_errors() {
    let errors = app(FORM)
        .write("app/models/wrapper.rb", "class Wrapper\n  def initialize(topic)\n    @topic = topic\n  end\n\n  def errors\n    @topic.errors\n  end\nend\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("import")), "{errors:?}");
}

/// The name rebound in the block is not what the collection yielded.
#[test]
fn an_import_of_a_rebound_name_stays_an_error() {
    let errors = app(&FORM.replace("          errors.import(error)\n", "          error = topic.wrap(error)\n          errors.import(error)\n")).check_errors();
    assert!(errors.iter().any(|e| e.contains("import")), "{errors:?}");
}

/// A tableless model's own `errors` hands on another's too, while its
/// `error_details` stay empty: iterating those would lose the errors.
#[test]
fn an_import_stays_an_error_beside_a_model_that_overrides_errors() {
    let errors = app(FORM)
        .write("app/models/draft.rb", "class Draft\n  include ActiveModel::Model\n  attr_accessor :topic\n\n  def errors\n    topic.errors\n  end\nend\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("import")), "{errors:?}");
}

/// An `errors` of Strings cannot be what `import` takes, so it is no rival.
#[test]
fn an_import_is_grounded_beside_a_class_whose_errors_are_strings() {
    let errors = app(FORM)
        .write("app/models/importer.rb", "class Importer\n  def errors\n    [\"bad row\"]\n  end\nend\n")
        .check_errors();
    assert!(errors.is_empty(), "{errors:?}");
}

/// Elements that may be errors, or that nothing types, are a rival's.
#[test]
fn an_import_stays_an_error_beside_a_class_whose_errors_may_be_errors() {
    for body in ["t = Topic.new(title: \"\")\n    t.valid?\n    t.errors.objects", "@errors ||= []"] {
        let errors = app(FORM)
            .write("app/models/wrapper.rb", &format!("class Wrapper\n  include ActiveModel::Model\n  attr_accessor :x\n\n  def errors\n    {body}\n  end\nend\n"))
            .check_errors();
        assert!(errors.iter().any(|e| e.contains("import")), "{body}: {errors:?}");
    }
}

/// `@errors` is the framework's in a form's subclass, and beside the app's own write of it.
#[test]
fn a_read_of_the_errors_ivar_sees_what_the_framework_wrote() {
    emit_and_run::empty_app()
        .write("app/forms/base_form.rb", "class BaseForm\n  include ActiveModel::Model\n  attr_accessor :name\n  validates :name, presence: true\nend\n")
        .write("app/forms/signup_form.rb", "class SignupForm < BaseForm\n  def ok?\n    valid?\n    @errors.blank?\n  end\nend\n")
        .write("app/services/step_form.rb", "class StepForm\n  include ActiveModel::Model\n  attr_accessor :user\n\n  def initialize(user)\n    @user = user\n    @errors = nil\n  end\n\n  def update\n    errors.add(:base, \"no user\") if @user.nil?\n  end\n\n  def success?\n    @errors.blank?\n  end\nend\n")
        .run_ruby("raise 'inherited' if SignupForm.new(name: '').ok?\nraise 'named' unless SignupForm.new(name: 'a').ok?\ns = StepForm.new(nil)\nraise 'before' unless s.success?\ns.update\nraise 'after' if s.success?\nputs 'ok'\n")
        .assert_passes();
}

/// A file's classes and constants written beside the form, where the
/// library walk took them before the form was a model.
#[test]
fn what_a_file_writes_beside_its_form_is_kept() {
    for dir in ["app/services", "lib"] {
        emit_and_run::empty_app()
            .write(&format!("{dir}/submit_form.rb"), "SubmissionError = Class.new(StandardError)\nLIMITS = [1, 2].freeze\nOutcome = Data.define(:code)\nclass SubmitForm\n  include ActiveModel::Model\n  attr_accessor :name\n\n  def submit\n    raise SubmissionError, \"no name\" if name.nil?\n    Outcome.new(code: LIMITS.last)\n  end\nend\n")
            .run_ruby("raise 'code' unless SubmitForm.new(name: 'a').submit.code == 2\nbegin\n  SubmitForm.new.submit\n  raise 'passed'\nrescue SubmissionError => e\n  raise e.message unless e.message == 'no name'\nend\nputs 'ok'\n")
            .assert_passes();
    }
}

/// The module that makes a parent a form may follow another in one `include`.
#[test]
fn a_subclass_inherits_from_a_parent_that_includes_two_modules_at_once() {
    emit_and_run::empty_app()
        .write("app/forms/base_form.rb", "class BaseForm\n  include ActiveModel::Attributes, ActiveModel::Model\n  attribute :name, :string\n  validates :name, presence: true\nend\n")
        .write("app/forms/signup_form.rb", "class SignupForm < BaseForm\n  attr_accessor :email\nend\n")
        .run_ruby("f = SignupForm.new(name: '', email: 'e')\nraise 'valid' if f.valid?\nraise f.email.inspect unless f.email == 'e'\nputs 'ok'\n")
        .assert_passes();
}

/// A nested class whose `errors` another file's opening defines.
#[test]
fn a_nested_class_reads_the_errors_another_opening_defines() {
    emit_and_run::empty_app()
        .write("app/services/host.rb", "class Host\n  def host\n    1\n  end\n\n  class Form\n    include ActiveModel::Model\n    attr_accessor :title\n\n    def problems\n      errors\n    end\n  end\nend\n")
        .write("app/services/host_more.rb", "class Host\n  class Form\n    def errors\n      [\"x\"]\n    end\n  end\nend\n")
        .run_ruby("raise 'problems' unless Host::Form.new(title: 'a').problems == ['x']\nputs 'ok'\n")
        .assert_passes();
}

/// An import the block may not reach is no evidence of what the collection yields.
#[test]
fn an_import_the_block_may_skip_stays_an_error() {
    for (from, to) in [
        ("          errors.import(error)\n", "          errors.import(error) if error.respond_to?(:attribute)\n"),
        ("          errors.import(error)\n", "          next if topic.nil?\n          errors.import(error)\n"),
        ("          errors.import(error)\n", "          error = topic.wrap(error) if topic\n          errors.import(error)\n"),
    ] {
        let errors = app(&FORM.replace(from, to)).check_errors();
        assert!(errors.iter().any(|e| e.contains("import")), "{to}: {errors:?}");
    }
}

/// A model's own `errors` reader answers what its initializer wrote, not the framework's list.
#[test]
fn a_class_with_its_own_errors_reader_over_its_ivar_is_a_string_collection() {
    let errors = app(FORM)
        .write(
            "app/models/rows.rb",
            "class Rows\n  include ActiveModel::Model\n  attr_accessor :name\n\n  def initialize\n    @errors = [\"bad row\"]\n  end\n\n  def errors\n    @errors\n  end\nend\n",
        )
        .check_errors();
    assert!(errors.is_empty(), "{errors:?}");
}

/// Beside a top-level constant, a sibling of the form's module stays.
#[test]
fn a_class_beside_the_form_in_its_module_survives_a_file_level_constant() {
    emit_and_run::empty_app()
        .write("app/services/signup.rb", "LIMIT = 1\n\nmodule Forms\n  class Signup\n    include ActiveModel::Model\n    attr_accessor :name\n\n    def limit\n      LIMIT\n    end\n  end\n\n  class Result\n    def ok\n      \"yes\"\n    end\n  end\nend\n")
        .run_ruby("raise 'limit' unless Forms::Signup.new(name: 'a').limit == 1\nraise 'result' unless Forms::Result.new.ok == 'yes'\nputs 'ok'\n")
        .assert_passes();
}

/// A nested class under a superclass that has `errors` reads it.
#[test]
fn a_nested_class_reads_the_errors_its_superclass_has() {
    emit_and_run::empty_app()
        .write("app/services/base_form.rb", "class BaseForm\n  include ActiveModel::Model\n  attr_accessor :name\nend\n")
        .write("app/services/host.rb", "class Host\n  def host\n    1\n  end\n\n  class Form < BaseForm\n    include ActiveModel::Model\n    attr_accessor :title\n\n    def problems\n      errors\n    end\n  end\nend\n")
        .run_ruby("raise 'problems' unless Host::Form.new(title: 'a').problems == []\nputs 'ok'\n")
        .assert_passes();
}

/// A reader that forwards to the inherited one shares its state: a failed validation still shows in `@errors`.
#[test]
fn an_errors_reader_that_calls_super_keeps_the_frameworks_state() {
    emit_and_run::empty_app()
        .write("app/forms/base_form.rb", "class BaseForm\n  include ActiveModel::Model\n  attr_accessor :name\n  validates :name, presence: true\nend\n")
        .write("app/forms/child_form.rb", "class ChildForm < BaseForm\n  def reset\n    @errors = nil\n  end\n\n  def errors\n    super\n  end\n\n  def ok?\n    valid?\n    @errors.blank?\n  end\nend\n")
        .run_ruby("raise 'blank' if ChildForm.new(name: '').ok?\nraise 'named' unless ChildForm.new(name: 'a').ok?\nputs 'ok'\n")
        .assert_passes();
}

/// A `next` of a block inside the block is that block's own.
#[test]
fn a_nested_blocks_next_does_not_hide_the_import() {
    let errors = app(&FORM.replace("          errors.import(error)\n", "          [1].each { |n| next if n }\n          errors.import(error)\n")).check_errors();
    assert!(errors.is_empty(), "{errors:?}");
}

/// The `errors` a module the nested class includes defines is the one it reads.
#[test]
fn a_nested_class_reads_the_errors_an_included_module_defines() {
    emit_and_run::empty_app()
        .write("app/services/error_reader.rb", "module ErrorReader\n  def errors\n    [\"x\"]\n  end\nend\n")
        .write("app/services/host.rb", "class Host\n  def host\n    1\n  end\n\n  class Form\n    include ActiveModel::Model\n    include ErrorReader\n    attr_accessor :title\n\n    def problems\n      errors\n    end\n  end\nend\n")
        .run_ruby("raise 'problems' unless Host::Form.new(title: 'a').problems == ['x']\nputs 'ok'\n")
        .assert_passes();
}

/// A form whose `errors` calls `super` answers the framework's reader, which has the `error_details` an import is
/// lowered to: it is no rival, with or without an `@errors` of its own.
#[test]
fn an_import_is_grounded_beside_a_form_whose_errors_calls_super() {
    for body in [
        "  def errors\n    super\n  end\n",
        "  def initialize\n    @errors = [\"bad row\"]\n  end\n\n  def errors\n    super\n  end\n",
    ] {
        let errors = app(FORM)
            .write("app/models/signup.rb", &format!("class Signup\n  include ActiveModel::Model\n  attr_accessor :name\n\n{body}end\n"))
            .check_errors();
        assert!(errors.is_empty(), "{body}: {errors:?}");
    }
}

/// A superclass reopened later to include a module that defines `errors`.
#[test]
fn a_nested_class_reads_the_errors_a_later_opening_of_its_superclass_includes() {
    emit_and_run::empty_app()
        .write("app/services/error_reader.rb", "module ErrorReader\n  def errors\n    [\"x\"]\n  end\nend\n")
        .write("app/services/base.rb", "class Base\n  def base\n    1\n  end\nend\n")
        .write("app/services/base_more.rb", "class Base\n  include ErrorReader\nend\n")
        .write("app/services/host.rb", "class Host\n  def host\n    1\n  end\n\n  class Form < Base\n    include ActiveModel::Model\n    attr_accessor :title\n\n    def problems\n      errors\n    end\n  end\nend\n")
        .run_ruby("raise 'problems' unless Host::Form.new(title: 'a').problems == ['x']\nputs 'ok'\n")
        .assert_passes();
}
