//! Selected by the native CI planner; its runner executes ignored native tests.
//!
//! The mounted column, lowered over the CarrierWave package and compiled by Spinel: a record takes an upload, the
//! column takes its name on save, the file lands in the store with its thumb, a reload reads it back, a disallowed extension is refused without
//! staging anything, and `remove_image!` deletes the files and clears the column.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/mount_uploader_lifecycle.rs"]
mod lifecycle;
#[path = "support/native_http.rs"]
mod native_http;
#[path = "support/scratch.rs"]
mod scratch;

const LOCK: &str = "GEM\n  remote: https://rubygems.org/\n  specs:\n    carrierwave (3.1.4)\n    rails (8.0.0)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  carrierwave\n  rails (~> 8.0)\n\nBUNDLED WITH\n   2.5.0\n";
const UPLOADER: &str = "class ImageUploader < CarrierWave::Uploader::Base\n  storage :file\n\n  def store_dir\n    \"uploads/#{model.id}\"\n  end\n\n  def extension_allowlist
    %w(jpg png)
  end

  version :thumb do\n    process :resize_to_fit => [10, 10]\n  end\n\n  def resize_to_fit(width, height)\n    File.write(current_path, \"#{width}x#{height}\")\n  end\nend\n";

const SCRIPT: &str = r#"
root = File.join(Dir.pwd, "carrierwave-root")
FileUtils.rm_rf(root)
FileUtils.mkdir_p(root)
CarrierWave.configure { |c| c.root = root }
src = File.join(root, "in.png")
File.write(src, "PNGDATA")
image = Image.new
image.image = { tempfile: src, filename: "My Pic.png" }
puts "staged=#{image.image.present?}"
image.save!
puts "url=#{image.image_url}"
puts "thumb=#{image.image_url(:thumb)}"
puts "stored=#{File.exist?(File.join(root, 'uploads/1/My_Pic.png'))}"
puts "thumb_made=#{File.read(File.join(root, 'uploads/1/thumb_My_Pic.png'))} original=#{File.read(File.join(root, 'uploads/1/My_Pic.png'))}"
again = Image.find(image.id)
puts "reloaded=#{again.image.url}"

bad = Image.new
bad.image = { tempfile: src, filename: "x.exe" }
error = bad.image_integrity_error
puts "refused=#{!error.nil?} staged=#{bad.image.present?}"
puts error.message unless error.nil?

image.remove_image!
puts "removed=#{image.image.present?} column=#{image.read_attribute(:image).inspect}"
puts "file=#{File.exist?(File.join(root, 'uploads/1/My_Pic.png'))} thumb=#{File.exist?(File.join(root, 'uploads/1/thumb_My_Pic.png'))}"
"#;

#[test]
#[ignore = "native CI suite; requires Spinel"]
fn a_mounted_uploader_stores_an_upload_and_reads_it_back_on_spinel() {
    let run = emit_and_run::empty_app()
        .write("Gemfile.lock", LOCK)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"images\", force: :cascade do |t|\n    t.string \"image\"\n  end\nend\n")
        .write("app/uploaders/image_uploader.rb", UPLOADER)
        .write("app/models/image.rb", "class Image < ApplicationRecord\n  mount_uploader :image, ImageUploader\nend\n")
        .run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert_eq!(
        run.stdout,
        "staged=true\nurl=/uploads/1/My_Pic.png\nthumb=/uploads/1/thumb_My_Pic.png\nstored=true\nthumb_made=10x10 original=PNGDATA\nreloaded=/uploads/1/My_Pic.png\n\
         refused=true staged=false\nYou are not allowed to upload \"exe\" files, allowed types: jpg, png\n\
         removed=false column=nil\nfile=false thumb=false\n"
    );
}

fn lifecycle_app() -> emit_and_run::Overlay {
    let mut app = emit_and_run::empty_app()
        .write("Gemfile.lock", LOCK)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"images\", force: :cascade do |t|\n    t.string \"image\"\n  end\nend\n");
    for (path, text) in lifecycle::LIFECYCLE_APP {
        app = app.write(path, text);
    }
    app
}

#[test]
#[ignore = "native CI suite; requires Spinel"]
fn a_mounted_uploader_keeps_its_files_through_a_record_s_life_on_spinel() {
    let run = lifecycle_app().run_spinel_with_db(lifecycle::LIFECYCLE);
    run.assert_passes();
    assert!(run.stdout.starts_with(lifecycle::LIFECYCLE_OUTPUT), "{}", run.stdout);
}

/// A browser's form through the server, whose thread for a request has a far smaller stack than the main program's:
/// the processors and the versions have to fit in it.
#[test]
#[ignore = "native CI suite; requires Spinel"]
fn a_form_posts_an_upload_to_the_native_server() {
    let (tree, errors) = lifecycle_app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "analysis/emission errors:\n{}", errors.join("\n"));
    native_http::build(&tree);
    let secret = tree.join("secret.png");
    std::fs::write(&secret, "SECRET").expect("write secret.png");
    let server = native_http::Server::start(&tree);
    let post = |disposition: &str, content: &str| {
        let body = format!("--BOUNDARY\r\nContent-Disposition: form-data; {disposition}\r\n\r\n{content}\r\n--BOUNDARY--\r\n");
        let response = server.post("/images", "multipart/form-data; boundary=BOUNDARY", &body);
        (response.status, response.body)
    };

    let stored = post("name=\"image[image]\"; filename=\"My Pic.png\"", "DATA");
    assert_eq!(stored, (200, "My_Pic.png /uploads/1/thumb_My_Pic.png".to_string()), "{}", server.log());
    assert_eq!(server.get("/uploads/1/thumb_My_Pic.png").body, "DATA+mark+10x20");
    // A text field naming a file of the server's is no upload.
    let path = post("name=\"image[image]\"", secret.to_str().unwrap());
    assert_eq!(path, (422, "Image can't be blank".to_string()), "{}", server.log());
    let refused = post("name=\"image[image]\"; filename=\"x.exe\"", "DATA");
    assert_eq!(refused.0, 422, "{}", server.log());
    assert!(refused.1.contains("not allowed to upload"), "{}", refused.1);
}

/// The package alone, compiled: an uploader's own API answers what the gem's does (tests/carrierwave_facade.rs).
#[test]
#[ignore = "native CI suite; requires Spinel"]
fn the_package_s_uploader_does_what_the_gem_s_does_on_spinel() {
    let dir = scratch::dir("carrierwave-uploader-spinel");
    let package = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime/gems/carrierwave/carrierwave.rb");
    std::fs::copy(package, dir.join("carrierwave.rb")).unwrap();
    let script = format!("require_relative \"carrierwave\"\n{}", include_str!("support/carrierwave_uploader.rb"));
    std::fs::write(dir.join("uploader.rb"), script).unwrap();
    let spinel = std::env::var("SPINEL").unwrap_or_else(|_| "spinel".to_string());
    let built = std::process::Command::new(spinel).args(["uploader.rb", "-o", "uploader"]).current_dir(&dir).output().expect("spinel");
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let out = std::process::Command::new(dir.join("uploader")).current_dir(&dir).output().expect("run");
    assert_eq!(String::from_utf8_lossy(&out.stdout), include_str!("support/carrierwave_uploader.txt"), "{}", String::from_utf8_lossy(&out.stderr));
}
