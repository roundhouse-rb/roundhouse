//! String conversions without shared runtime preserve named unsupported diagnostics.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, DiagnosticKind};
use roundhouse::ingest::ingest_app_from_tree;

fn failures(body: &str) -> Vec<String> {
    let controller = format!("class ThingsController < ApplicationController\n{body}\nend\n");
    let files: Vec<(&str, &str)> = vec![
        ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
        (
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        ),
        ("app/controllers/things_controller.rb", controller.as_str()),
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/things\", to: \"things#index\"\nend\n",
        ),
    ];
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    diagnose(&app)
        .into_iter()
        .filter_map(|d| match d.kind {
            DiagnosticKind::SendDispatchFailed { method, recv_ty } => Some(format!(
                "{}#{}",
                roundhouse::ide::render_ty(&recv_ty),
                method.as_str()
            )),
            DiagnosticKind::Unsupported { construct, detail, .. } => Some(format!("{construct}: {detail}")),
            _ => None,
        })
        .collect()
}

#[test]
fn missing_string_conversion_runtimes_are_refused() {
    let f = failures(
        "  def index\n    a = \"2020-01-01\".to_date\n    b = \"12:00\".to_time\n    c = \"1.5\".to_d / 100\n    d = \"now\".in_time_zone\n    e = \"x\".to_json\n    f = \"x\".as_json\n    render plain: \"x\"\n  end",
    );
    // Not `to_d`: `lower::bigdecimal` spells it through the runtime's `loose_to_d` (tests/emit_and_run/string_to_d.rs).
    // Not `in_time_zone`: the Ruby family parses it in the app's zone, and strict targets report it at emit (tests/emit_and_run/string_in_time_zone.rs).
    // Not `to_date`: `lower::time_calendar` spells it `value_to_date` (tests/emit_and_run/rails_nilable_receivers.rs).
    assert!(!f.iter().any(|d| d.contains("to_date")), "{f:?}");
    for name in ["to_time", "as_json"] {
        assert!(f.iter().any(|d| d.contains(name)), "missing {name}: {f:?}");
    }
}

#[test]
fn params_do_not_certify_missing_conversion_runtimes() {
    let f = failures(
        "  def index\n    a = params[:start_date]&.to_date\n    b = params[:percent].to_d / 100\n    c = params[:at].to_time\n    d = params[:time]&.in_time_zone\n    e = params[:tags].as_json\n    render plain: \"x\"\n  end",
    );
    // `to_d` and `to_date` on a param answer through the runtime; the others still have none.
    assert!(!f.iter().any(|d| d.ends_with("#to_d") || d.contains("to_date")), "{f:?}");
    for name in ["to_time", "in_time_zone"] {
        assert!(f.iter().any(|d| d.contains(name)), "missing {name}: {f:?}");
    }
}

#[test]
fn a_collection_answers_as_json() {
    let f = failures(
        "  def index\n    a = [1, 2].as_json\n    b = { a: 1 }.as_json\n    render plain: \"x\"\n  end",
    );
    assert!(f.is_empty(), "as_json dispatch failures: {f:?}");
}
