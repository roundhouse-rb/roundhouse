//! Calls a model's own `respond_to?` guards, against what Rails 8.1.4 answers (`guarded_calls/oracle.rb`).

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    let class = |name: &str| {
        let models = include_str!("guarded_calls/models.rb");
        let from = models.find(&format!("class {name} ")).expect("the model");
        let to = models[from..].find("\nend\n").expect("its end") + from + 5;
        models[from..to].to_string()
    };
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", include_str!("guarded_calls/schema.rb"))
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/concerns/syncs.rb", include_str!("guarded_calls/syncs.rb"))
        .write("app/models/user.rb", &class("User"))
        .write("app/models/item.rb", &class("Item"))
        // Of no model's: it says nothing of `Post#note_ids`.
        .write("app/models/concerns/margins.rb", "module Margins\n  def note_ids = [\"margin\"]\nend\n")
        .write("app/models/note.rb", &class("Note"))
        .write("app/models/post.rb", &class("Post"))
        .write("app/models/ranked_post.rb", &class("RankedPost"))
        // Outside app/models, so no model: the registry has no parent for the one below it.
        .write("app/services/post_kind.rb", &class("PostKind"))
        .write("app/models/deep_post.rb", &class("DeepPost"))
}

pub fn script() -> String {
    format!(
        r##"{}
WANT = {:?}.split("\n")
raise "#{{LINES.size}} lines, want #{{WANT.size}}" unless LINES.size == WANT.size
apart = WANT.zip(LINES).reject {{ |want, got| want == got }}
raise apart.map {{ |want, got| "want #{{want}}\n got #{{got}}" }}.join("\n") unless apart.empty?
puts "guarded calls passed"
"##,
        include_str!("guarded_calls/probe.rb"),
        include_str!("guarded_calls/rails.txt")
    )
}
