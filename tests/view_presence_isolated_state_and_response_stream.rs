//! Tests for:
//! 1. `.presence` lowering inside ERB `<% ... %>` statements (`rewrite_predicates`).
//! 2. `ActiveSupport::IsolatedExecutionState` mixed Symbol/String key storage.
//! 3. `ActionController::Base#stream` returning body chunks.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::project::BuildTarget;

#[test]
fn view_statement_presence_lowers_to_active_support_presence() {
    let files: Vec<(&str, &str)> = vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/form\", to: \"forms#show\"\nend\n",
        ),
        (
            "app/controllers/forms_controller.rb",
            "class FormsController < ApplicationController\n  def show\n    @typed = {}\n  end\nend\n",
        ),
        (
            "app/views/forms/show.html.erb",
            "<% typed = @typed || {} %>\n<% chosen = typed[:mode].presence || \"app\" %>\n<p><%= chosen %></p>\n",
        ),
    ];
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let view_lcs = roundhouse::lower::lower_views_to_library_classes(&app.views, &app, Vec::new());
    app.library_classes.extend(view_lcs);
    let rendered = roundhouse::emit::ruby::emit_library(&app)
        .into_iter()
        .filter(|f| f.path.to_string_lossy().contains("forms"))
        .map(|f| f.content)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rendered.contains("ActiveSupport.presence("),
        "expected `<% chosen = typed[:mode].presence || ... %>` to lower to ActiveSupport.presence:\n{rendered}"
    );
    assert!(
        !rendered.contains("typed[:mode].presence"),
        "expected no raw `.presence` dispatch left in lowered view:\n{rendered}"
    );
}

#[test]
fn action_controller_stream_rust_emission_does_not_move_body() {
    let files: Vec<(&str, &str)> = vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ];
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Rust);
    let emitted = roundhouse::emit::rust::emit(&app)
        .into_iter()
        .map(|f| f.content)
        .collect::<Vec<_>>()
        .join("\n");
    let stream_pos = emitted.find("fn stream(&self)").expect("emitted Rust stream method");
    let stream_snippet = &emitted[stream_pos..(stream_pos + 220).min(emitted.len())];
    assert!(
        !stream_snippet.contains("vec![self.body]"),
        "stream must not move self.body out of &self (E0507):\n{stream_snippet}"
    );
    assert!(
        stream_snippet.contains("self.response_body()"),
        "expected stream to clone body via self.response_body():\n{stream_snippet}"
    );
}
