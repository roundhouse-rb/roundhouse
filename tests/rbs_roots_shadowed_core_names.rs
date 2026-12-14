//! A class nested under a namespace that declares a core class's name: faker's `Faker::Time#date_with_random_time`
//! answers `::Time.local(…)`, and the sidecar wrote `-> Time`, which inside `module Faker; class Time` names
//! `Faker::Time`. Spinel trusted the seed and refused the build ("declared to return Faker__Time but this returns
//! Time"). A core name a nesting shadows is written rooted; one nothing shadows is written as before.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::emit::ruby::emit_library;
use roundhouse::ingest::ingest_app_from_tree;

fn sidecars() -> Vec<(String, String)> {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), b"ActiveRecord::Schema.define do\nend\n".to_vec()),
        (PathBuf::from("config/routes.rb"), b"Rails.application.routes.draw do\n  get \"/dials\", to: \"dials#index\"\nend\n".to_vec()),
        (PathBuf::from("app/controllers/dials_controller.rb"), b"class DialsController < ApplicationController\n  def index\n    render plain: \"#{Dial.noon.to_i} #{Dial.label}\"\n  end\nend\n".to_vec()),
        (
            PathBuf::from("lib/clock/time.rb"),
            b"module Clock\n  class Time\n    def self.noon\n      ::Time.at(43200)\n    end\n\n    def self.label\n      ::String.new(\"noon\")\n    end\n  end\nend\n".to_vec(),
        ),
        (PathBuf::from("lib/clock/string.rb"), b"module Clock\n  class String\n  end\nend\n".to_vec()),
        (PathBuf::from("lib/dial.rb"), b"class Dial\n  def self.noon\n    Clock::Time.noon\n  end\n\n  def self.label\n    Clock::Time.label\n  end\nend\n".to_vec()),
    ]
    .into_iter()
    .collect();
    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    emit_library(&app).into_iter().filter(|f| f.path.to_string_lossy().ends_with(".rbs")).map(|f| (f.path.to_string_lossy().into_owned(), f.content)).collect()
}

#[test]
fn a_core_name_the_nesting_declares_is_written_rooted() {
    let all = sidecars();
    let clock = all.iter().find(|(p, _)| p.ends_with("clock/time.rbs")).map(|(_, c)| c.clone()).expect("clock/time.rbs");
    assert!(clock.contains("def self.noon: () -> ::Time"), "{clock}");
    assert!(clock.contains("def self.label: () -> ::String"), "{clock}");
    let dial = all.iter().find(|(p, _)| p.ends_with("dial.rbs")).map(|(_, c)| c.clone()).expect("dial.rbs");
    assert!(dial.contains("def self.noon: () -> Time"), "{dial}");
}
