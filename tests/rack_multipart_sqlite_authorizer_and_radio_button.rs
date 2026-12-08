//! Tests for:
//! 1. `Rack::BadRequest` and `Rack::Multipart::*` exception constants & runtime hierarchy.
//! 2. `SQLite3::AuthorizationException` and `SQLite3::Database#authorizer=`.
//! 3. `radio_button_tag` view helper lowering (inline HTML, no runtime helper dispatch).

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::diagnostic::Severity;
use roundhouse::project::BuildTarget;

fn app_from_files(files: &[(&str, &str)]) -> roundhouse::App {
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    Analyzer::new(&app).analyze(&mut app);
    app
}

fn error_messages(app: &roundhouse::App) -> Vec<String> {
    let mut msgs: Vec<String> = app
        .routes
        .diagnostics
        .iter()
        .chain(diagnose(app).iter())
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.message.clone())
        .collect();
    msgs.sort();
    msgs
}

#[test]
fn rack_multipart_errors_and_sqlite3_authorizer_check_and_emit_cleanly() {
    let mut app = app_from_files(&[
        (
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  get "/check", to: "checks#show"
end
"##,
        ),
        (
            "app/services/multipart_guard.rb",
            r##"
class MultipartGuard
  REASONS = {
    Rack::Multipart::BoundaryTooLongError => "boundary",
    Rack::Multipart::MultipartPartLimitError => "too_many_parts",
    Rack::Multipart::MultipartTotalPartLimitError => "too_many_parts"
  }.freeze

  def self.classify
    begin
      "ok"
    rescue Rack::BadRequest => error
      REASONS.find { |klass, _| error.is_a?(klass) }&.last || "invalid_fields"
    end
  end
end
"##,
        ),
        (
            "app/services/ro_database.rb",
            r##"
class RoDatabase
  ALLOWED = [19, 20, 21, 31, 33].freeze

  def self.run(path, sql)
    db = SQLite3::Database.new(path)
    begin
      db.authorizer = ->(action, *) { ALLOWED.include?(action) ? 0 : 1 }
      db.execute(sql)
      "ok"
    rescue SQLite3::AuthorizationException
      "denied"
    ensure
      db.close
    end
  end
end
"##,
        ),
        (
            "app/controllers/checks_controller.rb",
            r##"
class ChecksController < ApplicationController
  def show
    @chosen = "app"
    @replacing = true
    _guard = MultipartGuard.classify
    _db = RoDatabase.run(":memory:", "SELECT 1")
  end
end
"##,
        ),
        (
            "app/views/checks/show.html.erb",
            r##"
<div class="modes">
  <label><%= radio_button_tag :github_mode, "app", @chosen == "app", id: "github_mode_app_#{@replacing ? "swap" : "new"}" %> App</label>
  <label><%= radio_button_tag :color, "blue", false, class: "pick" %> Blue</label>
</div>
"##,
        ),
    ]);

    assert_eq!(
        error_messages(&app),
        Vec::<String>::new(),
        "expected Rack::BadRequest, Rack::Multipart::*, SQLite3::AuthorizationException, and radio_button_tag to check with zero errors"
    );

    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let view_lcs = roundhouse::lower::lower_views_to_library_classes(&app.views, &app, Vec::new());
    let rendered = view_lcs
        .iter()
        .map(|lc| format!("{lc:?}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rendered.contains("<input type=\\\"radio\\\" name=\\\"github_mode\\\"")
            || rendered.contains("<input type=\"radio\" name=\"github_mode\""),
        "expected radio_button_tag to inline <input type=\"radio\">: {rendered}"
    );
    assert!(
        rendered.contains("color_blue"),
        "expected default radio_button_tag id to sanitize name_value: {rendered}"
    );
    assert!(
        !rendered.contains("radio_button_tag"),
        "expected radio_button_tag not to survive lowering: {rendered}"
    );
}
