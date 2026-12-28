//! `config/storage.yml`'s Disk `root:` reaches the emitted disk service.
//! The service always used `storage/files`, so an app whose file names
//! another root did not find the uploads that Rails had written there.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const STORAGE_YML: &str = r#"test:
  service: Disk
  root: <%= Rails.root.join("tmp/uploads") %>

local:
  service: Disk
  root: <%= Rails.root.join("storage") %>

volume:
  service: Disk
  root: ABSOLUTE_ROOT

computed:
  service: Disk
  root: <%= ENV.fetch("UPLOADS") %>
"#;

fn environment(service: &str) -> String {
    format!("Rails.application.configure do\n  config.active_storage.service = :{service} # uploads\nend\n")
}

fn app(volume: &str) -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema.define do\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/storage.yml", &STORAGE_YML.replace("ABSOLUTE_ROOT", volume))
        .write("config/environments/test.rb", &environment("test"))
        .write("config/environments/development.rb", &environment("local"))
        .write("config/environments/production.rb", &environment("volume"))
        .write("config/environments/staging.rb", &environment("computed"))
}

fn script(volume: &str) -> String {
    format!(
        r##"
volume = {volume:?}
service = ActiveStorage::Blob.service
{{ "test" => "tmp/uploads", "development" => "storage", "" => "storage", "production" => volume, "staging" => "storage/files" }}.each do |env, root|
  Rails.env_name = env
  raise "#{{env}}: #{{service.path_for("abcdef")}}" unless service.path_for("abcdef") == "#{{root}}/ab/cd/abcdef"
end

Rails.env_name = "production"
service.upload("abcdef", "bytes")
raise "not in the volume" unless File.binread("#{{volume}}/ab/cd/abcdef") == "bytes"
"##
    )
}

fn volume(lane: &str) -> String {
    let dir = std::env::temp_dir().join(format!("roundhouse-storage-yml-{lane}-{}", std::process::id()));
    dir.to_str().expect("utf-8 temp dir").to_string()
}

#[test]
fn each_environment_stores_files_under_the_root_of_its_disk_service() {
    let volume = volume("ruby");
    let run = app(&volume).run_ruby(&script(&volume));
    let _ = std::fs::remove_dir_all(&volume);
    run.assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn each_environment_stores_files_under_the_root_of_its_disk_service_on_spinel() {
    let volume = volume("spinel");
    let run = app(&volume).run_spinel(&script(&volume));
    let _ = std::fs::remove_dir_all(&volume);
    run.assert_passes();
}
