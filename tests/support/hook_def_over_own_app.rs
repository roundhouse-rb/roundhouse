//! A concern's `included do` def and the includer's own def of the name: the one that runs last stands, by the place of
//! the `include` (roundhouse#1828). Expected values are Rails 8.1.4's. Shared by `emit_and_run::hook_def_over_own`
//! (ruby) and `spinel_toolchain::hook_def_over_own`.

use super::emit_and_run;

/// The bodies every kind of includer takes, each with what its `label` and its other methods answer.
const BODIES: &[(&str, &str, &str)] = &[
    ("Before", "  def label\n    \"own\"\n  end\n\n  include Relabel\n", "[x.label]"),
    ("After", "  include Relabel\n\n  def label\n    \"own\"\n  end\n", "[x.label]"),
    ("Aliased", "  def label\n    \"own\"\n  end\n\n  alias saved label\n\n  include Relabel\n\n  alias_method \"later\", \"label\"\n", "[x.label, x.saved, x.later]"),
    ("Between", "  def label\n    \"own\"\n  end\n\n  include Relabel\n\n  alias hooked label\n\n  def label\n    \"last\"\n  end\n", "[x.label, x.hooked]"),
    ("Looped", "  def label\n    \"own\"\n  end\n\n  include Relabel\n\n  %w[label].each { |name| define_method(name) { \"looped\" } }\n", "[x.label]"),
    ("Outer", "  def label\n    \"own\"\n  end\n\n  include Wraps\n", "[x.label]"),
    ("Upper", "  def based\n    \"own\"\n  end\n\n  include Supers\n", "[x.based]"),
    ("Called", "  def label\n    \"own\"\n  end\n\n  def told\n    \"told \" + label\n  end\n\n  include Relabel\n", "[x.told]"),
];

const WANT: &str = r#"[["concern"], ["own"], ["concern", "own", "concern"], ["last", "concern"], ["looped"], ["concern"], ["over base"], ["told concern"]]"#;

pub fn app() -> emit_and_run::Overlay {
    let mut app = emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\n\n  def based\n    \"base\"\n  end\nend\n")
        .write("lib/plain_base.rb", "class PlainBase\n  def based\n    \"base\"\n  end\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/models/concerns/relabel.rb", "module Relabel\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"concern\"\n    end\n  end\nend\n")
        .write("app/models/concerns/wraps.rb", "module Wraps\n  extend ActiveSupport::Concern\n  include Relabel\nend\n")
        .write("app/models/concerns/supers.rb", "module Supers\n  extend ActiveSupport::Concern\n\n  included do\n    def based\n      \"over \" + super\n    end\n  end\nend\n")
        .write("app/controllers/before_controller.rb", "class BeforeController < ApplicationController\n  def label\n    \"own\"\n  end\n  alias saved label\n\n  include Relabel\n\n  def show\n    render json: { label: label, saved: saved }\n  end\nend\n")
        .write("app/controllers/after_controller.rb", "class AfterController < ApplicationController\n  include Relabel\n\n  def label\n    \"own\"\n  end\n\n  def show\n    render json: { label: label }\n  end\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/before\" => \"before#show\"\n  get \"/after\" => \"after#show\"\nend\n");
    let mut tables = String::new();
    for (name, body, _) in BODIES {
        let file = name.to_lowercase();
        app = app
            .write(&format!("lib/{file}_plain.rb"), &format!("class {name}Plain < PlainBase\n{body}end\n"))
            .write(&format!("app/models/{file}_record.rb"), &format!("class {name}Record < ApplicationRecord\n{body}end\n"));
        tables.push_str(&format!("  create_table \"{file}_records\", force: :cascade do |t|\n    t.string \"name\"\n  end\n"));
    }
    app.write("db/schema.rb", &format!("ActiveRecord::Schema.define do\n{tables}end\n"))
}

/// Every includer's answers against Rails'.
pub fn script() -> String {
    let mut out = String::new();
    for kind in ["Plain", "Record"] {
        out.push_str("got = []\n");
        for (name, _, read) in BODIES {
            out.push_str(&format!("x = {name}{kind}.new\ngot << {read}\n"));
        }
        out.push_str(&format!("raise \"{kind}: #{{got.inspect}}\" unless got.inspect == {WANT:?}\n"));
    }
    out
}
