//! `Rails.root.join("public/cli", file).file?` and `.directory?`: Pathname
//! predicates on `Rails.root` / `Rails.public_path`.
//!
//! `Rails.root` and `Rails.public_path` answer runtime/ruby/rails.rb's
//! `Rails::AppPath`, which carried `exist?` but neither `file?` nor
//! `directory?`, so checking whether a joined path is a regular file or a
//! directory failed dispatch at check time (`no known method file? on
//! Rails::AppPath`) and would raise NoMethodError at runtime. The targets
//! without the ruby-family runtime refuse both calls by name, whichever arm
//! of their receiver is the app path.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::project::BuildTarget;

const PROBE: &str = r#"module PathPredicates
  def self.check(rel)
    path = Rails.root.join(rel)
    [path.exist?, path.file?, path.directory?]
  end

  def self.roots
    [
      Rails.root.file?,
      Rails.root.directory?,
      Rails.public_path.file?,
      Rails.public_path.directory?,
      Rails.public_path.join("hello.txt").file?,
      Rails.public_path.join("hello.txt").directory?,
    ]
  end
end
"#;

#[test]
fn app_path_file_and_directory_predicates_match_pathname() {
    let controller = r##"class DownloadsController < ApplicationController
  def check
    path = Rails.root.join("public", params[:file].to_s)
    render plain: "#{path.file?},#{path.directory?}"
  end
end
"##;
    let app = || {
        emit_and_run::empty_app()
            .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
            .write("app/controllers/downloads_controller.rb", controller)
            .write("app/lib/path_predicates.rb", PROBE)
    };
    let errors = app().check_errors();
    assert!(
        errors.is_empty(),
        "check refused file?/directory? on Rails::AppPath:\n{}",
        errors.join("\n")
    );

    let run = app().run_ruby(
        r#"require "pathname"
Dir.mkdir("public") unless Dir.exist?("public")
File.write("public/hello.txt", "hi")
Dir.mkdir("public/nested") unless Dir.exist?("public/nested")

root = Pathname(Dir.pwd)
pub = root.join("public")
rels = ["public/hello.txt", "public/nested", "public/missing.txt"]

got = rels.map { |rel| PathPredicates.check(rel) }
want = rels.map { |rel| p = root.join(rel); [p.exist?, p.file?, p.directory?] }
raise "check mismatch: got=#{got.inspect} want=#{want.inspect}" unless got == want

got_roots = PathPredicates.roots
want_roots = [
  root.file?,
  root.directory?,
  pub.file?,
  pub.directory?,
  pub.join("hello.txt").file?,
  pub.join("hello.txt").directory?,
]
raise "roots mismatch: got=#{got_roots.inspect} want=#{want_roots.inspect}" unless got_roots == want_roots
puts "app_path predicates passed"
"#,
    );
    run.assert_passes();
    assert!(run.stdout.contains("app_path predicates passed"), "{}", run.stdout);
}

/// The targets without the ruby-family runtime.
const STRICT: [BuildTarget; 10] = [
    BuildTarget::Crystal, BuildTarget::CSharp, BuildTarget::Elixir, BuildTarget::Go, BuildTarget::Kotlin,
    BuildTarget::Python, BuildTarget::Rust, BuildTarget::Swift, BuildTarget::Typescript, BuildTarget::TypescriptWorker,
];

/// A receiver that may be the app path, nullable or in a union, is refused
/// on every strict target for both `file?` and `directory?`.
#[test]
fn every_strict_target_refuses_file_and_directory_on_any_app_path_arm() {
    let schema = "ActiveRecord::Schema.define do\n  create_table \"probes\" do |t|\n    t.string \"name\"\n  end\nend\n";
    let record = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";
    let probe = "class Probe < ApplicationRecord\n  \
                 def self.file_nullable(value) = value.file?\n  \
                 def self.file_with_string(value) = value.file?\n  \
                 def self.file_with_pathname(value) = value.file?\n  \
                 def self.file_reflective = Rails.root.public_send(:file?)\n  \
                 def self.dir_nullable(value) = value.directory?\n  \
                 def self.dir_with_string(value) = value.directory?\n  \
                 def self.dir_with_pathname(value) = value.directory?\n  \
                 def self.dir_reflective = Rails.root.send(\"directory?\")\n\
                 end\n";
    let sig = "class Probe < ApplicationRecord\n  \
               def self.file_nullable: (Rails::AppPath?) -> bool\n  \
               def self.file_with_string: (Rails::AppPath | String) -> bool\n  \
               def self.file_with_pathname: (Rails::AppPath | Pathname) -> bool\n  \
               def self.dir_nullable: (Rails::AppPath?) -> bool\n  \
               def self.dir_with_string: (Rails::AppPath | String) -> bool\n  \
               def self.dir_with_pathname: (Rails::AppPath | Pathname) -> bool\n\
               end\n";
    for target in STRICT {
        let (_, errors) = emit_and_run::empty_app()
            .write("db/schema.rb", schema)
            .write("app/models/application_record.rb", record)
            .write("app/models/probe.rb", probe)
            .write("sig/probe.rbs", sig)
            .emit(target);
        let wanted_file = format!("Rails::AppPath#file? not supported ({})", target.as_str());
        let wanted_dir = format!("Rails::AppPath#directory? not supported ({})", target.as_str());
        assert_eq!(
            errors.iter().filter(|e| e.contains(&wanted_file)).count(),
            4,
            "{}: {errors:?}",
            target.as_str()
        );
        assert_eq!(
            errors.iter().filter(|e| e.contains(&wanted_dir)).count(),
            4,
            "{}: {errors:?}",
            target.as_str()
        );
    }
}
