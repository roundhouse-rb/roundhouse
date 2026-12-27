//! A subclass of a model (`class Gadget < Widget`): STI over a `type`
//! column, or plain inheritance without one. It is a library class, so
//! the model walk that reports an unmodelled class-body call never saw
//! its body. The declarations a pass models stay clean and run; the
//! others are errors, where they were dropped with zero errors. Expected
//! values are ActiveRecord 8.1.4's (sqlite3, the same schema and models).

fn app(type_column: bool, gadget: &str) -> super::emit_and_run::Overlay {
    let ty = if type_column { "    t.string \"type\"\n" } else { "" };
    super::emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            &format!("ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"title\"\n{ty}  end\nend\n"),
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/widget.rb", "class Widget < ApplicationRecord\n  def self.labelled(name) = name\nend\n")
        .write("app/models/gadget.rb", gadget)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
}

/// What a pass models or the emit writes back: Rails' own `inheritance_column`, an app module's `extend` and its macro,
/// a constant, `attr_accessor`, `delegate`, `validates`, a bare-symbol callback, `private`, and a class method the
/// parent defines.
#[test]
fn a_subclasss_modelled_declarations_stay_clean_and_run() {
    let run = app(
        true,
        "class Gadget < Widget\n  self.inheritance_column = \"type\"\n  extend Tagging\n  tag_with :shiny\n  LIMIT = 3\n  attr_accessor :note\n  delegate :size, to: :title\n  validates :title, presence: true\n  after_save :mark\n  labelled :gadget\n\n  def marked? = @marked == true\n\n  private\n\n  def mark = @marked = true\nend\n",
    )
    .write("app/models/tagging.rb", "module Tagging\n  def tag_with(name) = (@tags ||= []) << name\n\n  def tags = @tags\nend\n")
    .run_ruby(
        r##"g = Gadget.new
got = [g.valid?, Gadget::LIMIT, Gadget.tags]
raise "new: #{got.inspect}" unless got == [false, 3, [:shiny]]
g.title = "abc"
g.note = "n"
g.save!
got = [g.marked?, g.size, g.note, g.type]
raise "saved: #{got.inspect}" unless got == [true, 3, "n", "Gadget"]
"##,
    );
    run.assert_passes();
}

/// A body statement the Ruby tree writes back where the source has it (a global write) is no unmodelled call.
#[test]
fn a_subclasss_body_statement_stays_clean_and_runs() {
    let run = app(true, "class Gadget < Widget\n  $gadget_loaded = true\nend\n").run_ruby(
        r##"Gadget.new
raise "loaded: #{$gadget_loaded.inspect}" unless $gadget_loaded == true
"##,
    );
    run.assert_passes();
}

/// What no pass models is an error on a subclass, with a `type` column or without, and on a subclass's subclass,
/// whose callbacks the STI fold does not reach.
#[test]
fn an_unmodelled_declaration_on_a_subclass_is_an_error() {
    let cases = [
        ("frobnicate :x", "frobnicate"),
        ("before_save :mark, if: :ready?", "before_save"),
        ("after_save { self.title = \"x\" }", "after_save"),
        ("has_many :parts", "has_many"),
        ("scope :titled, -> { where.not(title: nil) }", "scope"),
        ("belongs_to :title, class_name: \"Widget\", foreign_key: :title", "belongs_to"),
    ];
    for type_column in [true, false] {
        for (line, name) in cases {
            // `sti_belongs_to` runs it.
            if type_column && matches!(name, "scope" | "belongs_to") {
                continue;
            }
            let errors = app(type_column, &format!("class Gadget < Widget\n  {line}\n\n  def mark = nil\n  def ready? = true\nend\n")).check_errors();
            let want = format!("`{name}` in the body of `Gadget`, a subclass of a model, is not modelled");
            assert!(errors.iter().any(|e| e.contains(&want)), "{line} (type column: {type_column})\n{errors:#?}");
        }
    }
    // Sent to the subclass's own constant, as `self.` would be.
    for line in ["Gadget.has_many :parts", "::Gadget.has_many :parts"] {
        let errors = app(true, &format!("class Gadget < Widget\n  {line}\nend\n")).check_errors();
        assert!(errors.iter().any(|e| e.contains("`has_many` in the body of `Gadget`, a subclass of a model")), "{line}\n{errors:#?}");
    }
    let errors = app(true, "class Gadget < Widget\nend\n")
        .write("app/models/gizmo.rb", "class Gizmo < Gadget\n  after_save :mark\n\n  def mark = nil\nend\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("`after_save` in the body of `Gizmo`, a subclass of a model")), "{errors:#?}");
    // Rails turns STI back on for `Gadget` alone: `Gadget.count` is its own rows, `Widget`'s finders load each row as a
    // `Widget`. The output filters nothing and dispatches `Widget`'s rows on `type`.
    let errors = app(true, "class Gadget < Widget\n  self.inheritance_column = \"type\"\nend\n")
        .write("app/models/widget.rb", "class Widget < ApplicationRecord\n  self.inheritance_column = nil\nend\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("`inheritance_column=` in the body of `Gadget`, a subclass of a model")), "{errors:#?}");
}
