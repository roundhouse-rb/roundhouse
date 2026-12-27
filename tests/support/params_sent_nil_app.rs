//! The app `tests/emit_and_run/params_sent_nil.rs` and its Spinel twin share: models built from permitted params whose
//! keys a JSON body sends as null (#2921).

use super::emit_and_run;

const CONTROLLER: &str = r#"class GizmosController < ApplicationController
  skip_forgery_protection

  # `as_json` keeps this list as a value map, the others are records.
  def mapped
    render json: { as_json: mapped_params.as_json, model: Gizmo.new(mapped_params).note }
  end

  def built
    show(Gizmo.new(gizmo_params))
  end

  def defaulted
    show(Gizmo.new(params.require(:gizmo).permit(:name, :note, :size).reverse_merge(note: "fallback")))
  end

  def compacted
    show(Gizmo.new(params.require(:gizmo).permit(:name, :note, :size).compact))
  end

  def compact_defaulted
    show(Gizmo.new(params.require(:gizmo).permit(:name, :note, :size).compact.reverse_merge(note: "fallback")))
  end

  # Handed on to a method that takes any attributes, as Campfire's `Rooms::Open.create_for(room_params, users:)` is.
  def handed
    show(BigGizmo.create_for(params.require(:gizmo).permit(:name, :note)))
  end

  private

  def show(gizmo)
    render json: { name: gizmo.name, note: gizmo.note, size: gizmo.size, on: gizmo.on, ratio: gizmo.ratio }
  end

  def mapped_params
    params.require(:gizmo).permit(:label, :note).reverse_merge(note: "fallback")
  end

  def gizmo_params
    params.require(:gizmo).permit(:name, :note, :size, :on, :ratio)
  end
end
"#;

/// Path, JSON body and what Rails 8.1.4 answers.
pub const CASES: &[(&str, &str, &str)] = &[
    ("/gizmos/mapped", r#"{"gizmo":{"label":"a","note":null}}"#, r#"{"as_json":{"note":null,"label":"a"},"model":null}"#),
    ("/gizmos/mapped", r#"{"gizmo":{"label":"a"}}"#, r#"{"as_json":{"note":"fallback","label":"a"},"model":"fallback"}"#),
    (
        "/gizmos/built",
        r#"{"gizmo":{"name":null,"note":null,"size":null,"on":null,"ratio":null}}"#,
        r#"{"name":null,"note":null,"size":null,"on":null,"ratio":null}"#,
    ),
    ("/gizmos/built", r#"{"gizmo":{"name":"a","size":"3"}}"#, r#"{"name":"a","note":"dflt","size":3,"on":true,"ratio":1.5}"#),
    (
        "/gizmos/defaulted",
        r#"{"gizmo":{"name":"a","note":null}}"#,
        r#"{"name":"a","note":null,"size":5,"on":true,"ratio":1.5}"#,
    ),
    (
        "/gizmos/compacted",
        r#"{"gizmo":{"name":"a","note":null,"size":null}}"#,
        r#"{"name":"a","note":"dflt","size":5,"on":true,"ratio":1.5}"#,
    ),
    ("/gizmos/handed", r#"{"gizmo":{"name":"a","note":null}}"#, r#"{"name":"a","note":null,"size":5,"on":true,"ratio":1.5}"#),
    ("/gizmos/handed", r#"{"gizmo":{"name":"a"}}"#, r#"{"name":"a","note":"dflt","size":5,"on":true,"ratio":1.5}"#),
    (
        "/gizmos/compact_defaulted",
        r#"{"gizmo":{"name":"a","note":null,"size":null}}"#,
        r#"{"name":"a","note":"fallback","size":5,"on":true,"ratio":1.5}"#,
    ),
];

pub fn app() -> emit_and_run::Overlay {
    let routes: String = ["mapped", "built", "defaulted", "compacted", "compact_defaulted", "handed"]
        .map(|a| format!("  post \"/gizmos/{a}\", to: \"gizmos#{a}\"\n"))
        .concat();
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"comments\", force: :cascade do |t|\n",
            "  create_table \"gizmos\", force: :cascade do |t|\n    t.string \"name\"\n    t.string \"label\"\n    t.string \"note\", default: \"dflt\"\n    t.integer \"size\", default: 5\n    t.boolean \"on\", default: true\n    t.float \"ratio\", default: 1.5\n    t.string \"type\"\n    t.integer \"maker_id\"\n  end\n\n  create_table \"comments\", force: :cascade do |t|\n",
        )
        .edit("config/routes.rb", "  root \"articles#index\"\n", &format!("  root \"articles#index\"\n{routes}"))
        .write("app/models/gizmo.rb", "class Gizmo < ApplicationRecord\n  class << self\n    def create_for(attributes)\n      transaction { create!(attributes) }\n    end\n  end\nend\n")
        .write("app/models/big_gizmo.rb", "class BigGizmo < Gizmo\nend\n")
        .write("app/controllers/gizmos_controller.rb", CONTROLLER)
}
