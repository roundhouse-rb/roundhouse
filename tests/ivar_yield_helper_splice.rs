//! `ingest::ivar_yield_helpers` splices a helper that only sets view ivars around a bare `yield` into the template,
//! and leaves a call it cannot splice as Ruby runs it to its previous handling: a block that leaves early (`next`), and
//! an argument the block reassigns (Ruby read it once, at the call).

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::emit::ruby;
use roundhouse::ingest::ingest_app_from_tree;

fn emitted_view(template: &str) -> String {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), b"ActiveRecord::Schema.define do\nend\n".to_vec()),
        (PathBuf::from("config/routes.rb"), b"Rails.application.routes.draw do\n  get \"/viewers\", to: \"viewers#index\"\nend\n".to_vec()),
        (PathBuf::from("app/controllers/viewers_controller.rb"), b"class ViewersController < ApplicationController\n  def index\n    @viewer = \"Ann\"\n  end\nend\n".to_vec()),
        (
            PathBuf::from("app/helpers/viewers_helper.rb"),
            b"module ViewersHelper\n  def as_viewer name\n    @viewer = name\n    yield\n    @viewer = nil\n  end\nend\n".to_vec(),
        ),
        (PathBuf::from("app/views/viewers/index.html.erb"), template.as_bytes().to_vec()),
    ]
    .into_iter()
    .collect();
    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    ruby::emit_spinel(&app)
        .into_iter()
        .find(|f| f.path.to_string_lossy().ends_with("views/viewers/index.rb"))
        .map(|f| f.content)
        .expect("view emitted")
}

#[test]
fn a_literal_argument_is_spliced() {
    let out = emitted_view("<% as_viewer \"Bob\" do %><p><%= @viewer %></p><% end %>\n");
    assert!(out.contains("viewer = \"Bob\""), "{out}");
}

#[test]
fn a_block_that_leaves_early_is_not_spliced() {
    let out = emitted_view("<% as_viewer \"Bob\" do %><% next %><p>x</p><% end %>\n");
    assert!(!out.contains("viewer = \"Bob\""), "{out}");
}

#[test]
fn an_argument_the_block_reassigns_is_not_spliced() {
    let out = emitted_view("<% name = \"Cy\" %><% as_viewer name do %><% name = \"Di\" %><p><%= @viewer %></p><% end %>\n");
    assert!(!out.contains("viewer = name"), "{out}");
}

#[test]
fn a_block_that_redoes_is_not_spliced() {
    let out = emitted_view("<% as_viewer \"Bob\" do %><% redo if false %><p>x</p><% end %>\n");
    assert!(!out.contains("viewer = \"Bob\""), "{out}");
}
