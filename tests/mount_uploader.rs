//! CarrierWave's `mount_uploader :image, ImageUploader` in a model body.
//!
//! The column holds the stored filename, but the attribute reads back as the
//! uploader (`image.versions`, `image.url`). The call is the gem's own class
//! method: Spinel writes its methods out over the package it carries, and every
//! other tree, which has no CarrierWave to load, refuses it by name.
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{self, BuildTarget};
use roundhouse::App;

#[path = "support/mount_uploader_lifecycle.rs"]
mod lifecycle;
#[path = "support/scratch.rs"]
mod scratch;
use lifecycle::{LIFECYCLE, LIFECYCLE_APP, LIFECYCLE_OUTPUT};

const LOCK: &str = "GEM\n  remote: https://rubygems.org/\n  specs:\n    carrierwave (3.1.4)\n    rails (8.0.0)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  carrierwave\n  rails (~> 8.0)\n\nBUNDLED WITH\n   2.5.0\n";
const SCHEMA: &str = "ActiveRecord::Schema.define do\n  create_table \"images\", force: :cascade do |t|\n    t.string \"image\"\n  end\nend\n";
const APPLICATION_RECORD: &str = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";
const UPLOADER: &str = "class ImageUploader < CarrierWave::Uploader::Base\nend\n";
const IMAGE: &str = "class Image < ApplicationRecord\n  mount_uploader :image, ImageUploader\n\n  def versions_size\n    image.versions.size\n  end\n\n  def thumb\n    image_url\n  end\nend\n";

fn app(lock: Option<&str>) -> App {
    app_with(lock, IMAGE)
}

/// An app of the schema, the lockfile and `files`, analyzed.
fn app_from(files: &[(&str, &str)]) -> App {
    let base = [("Gemfile.lock", LOCK), ("db/schema.rb", SCHEMA), ("app/models/application_record.rb", APPLICATION_RECORD)];
    let tree: HashMap<PathBuf, Vec<u8>> =
        base.iter().chain(files).map(|(p, t)| (PathBuf::from(p), t.as_bytes().to_vec())).collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    Analyzer::new(&app).analyze(&mut app);
    app
}

fn app_with(lock: Option<&str>, model: &str) -> App {
    let mut files = vec![
        ("db/schema.rb", SCHEMA),
        ("app/models/application_record.rb", APPLICATION_RECORD),
        ("app/uploaders/image_uploader.rb", UPLOADER),
        ("app/models/image.rb", model),
    ];
    if let Some(lock) = lock {
        files.push(("Gemfile.lock", lock));
    }
    let tree: HashMap<PathBuf, Vec<u8>> = files.iter().map(|(p, t)| (PathBuf::from(p), t.as_bytes().to_vec())).collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    Analyzer::new(&app).analyze(&mut app);
    app
}

#[test]
fn the_mounted_attribute_reads_as_the_uploader_not_the_column() {
    let app = app(Some(LOCK));
    let failures: Vec<String> =
        diagnose(&app).into_iter().filter(|d| d.code() == "send_dispatch_failed").map(|d| d.message).collect();
    assert!(failures.is_empty(), "image is typed as its uploader: {failures:?}");
}

#[test]
fn without_carrierwave_in_the_lockfile_the_call_is_not_claimed() {
    let app = app(None);
    let refused = diagnose(&app).into_iter().filter(|d| d.code() == "unsupported").collect::<Vec<_>>();
    assert!(refused.iter().any(|d| d.message.contains("mount_uploader")), "{refused:?}");
}

/// The app as the CLI hands a target: analyzed and lowered for it.
fn lowered(target: BuildTarget, model: &str) -> App {
    let mut app = app_with(Some(LOCK), model);
    roundhouse::session::analyze_and_lower_for(&mut app, target);
    app
}

fn mount_refusals(target: BuildTarget, model: &str) -> Vec<String> {
    let app = lowered(target, model);
    let (_, diagnostics) = roundhouse::emit::diagnostics::scope(|| project::target_files(&app, Path::new("."), target));
    diagnostics.into_iter().map(|d| d.message).filter(|m| m.contains("mount_uploader")).collect()
}

fn image_model(target: BuildTarget, model: &str) -> String {
    let files = project::target_files(&lowered(target, model), Path::new("."), target).expect("emit");
    files.iter().find(|(p, _)| p == "app/models/image.rb").expect("model emitted").1.clone()
}

#[test]
fn spinel_writes_the_mounted_column_over_the_package_s_mounter() {
    let model = image_model(BuildTarget::Spinel, IMAGE);
    assert!(!model.contains("mount_uploader"), "the call is lowered, not replayed:\n{model}");
    for wanted in [
        "@_image_mounter ||= CarrierWave::Mounter.new(self, :image, ImageUploader)",
        "def image\n    _image_mounter.uploader",
        "def image=(new_file)\n    _image_mounter.cache(new_file)",
        "def image_url(version = nil)",
        "def remove_image!",
        "def before_save\n    _write_image_identifier",
        "def after_save\n    _store_image",
        "def after_update_commit\n    _image_committed",
        "def after_destroy_commit\n    _image_destroyed",
        "def after_rollback\n    _image_rolled_back",
        "def _read_image_raw",
    ] {
        assert!(model.contains(wanted), "missing {wanted:?}:\n{model}");
    }
    assert!(mount_refusals(BuildTarget::Spinel, IMAGE).is_empty());
}

/// The gem's methods sit in a module the class includes, so the model's own `def` of one is the method Ruby finds.
#[test]
fn a_method_the_model_defines_itself_is_kept() {
    let model = image_model(BuildTarget::Spinel, "class Image < ApplicationRecord\n  mount_uploader :image, ImageUploader\n\n  def image_url\n    \"mine\"\n  end\nend\n");
    assert!(model.contains("def image_url\n"), "{model}");
    assert_eq!(model.matches("def image_url").count(), 1, "{model}");
}

#[test]
fn spinel_still_refuses_the_forms_it_does_not_lower() {
    let many = IMAGE.replace("mount_uploader :image, ImageUploader", "mount_uploaders :image, ImageUploader");
    let refused = mount_refusals(BuildTarget::Spinel, &many);
    assert!(refused.iter().any(|m| m.contains("does not carry")), "{refused:?}");
}

/// The Ruby trees carry their own ActiveSupport, beside which the one carrierwave requires does not load: a clean emit
/// there was a tree that raised `uninitialized constant CarrierWave` as it booted.
#[test]
fn the_ruby_family_refuses_the_mount_and_the_uploader() {
    for target in [BuildTarget::Ruby, BuildTarget::Jruby] {
        let app = lowered(target, IMAGE);
        let (_, diagnostics) = roundhouse::emit::diagnostics::scope(|| project::target_files(&app, Path::new("."), target));
        let messages: Vec<String> = diagnostics.into_iter().map(|d| d.message).collect();
        assert!(messages.iter().any(|m| m.contains("`mount_uploader` in the body of `Image`")), "{messages:?}");
        assert!(messages.iter().any(|m| m.contains("`ImageUploader` is a CarrierWave uploader")), "{messages:?}");
    }
}

#[test]
fn a_version_reads_as_a_method_of_the_uploader() {
    let model = "class Image < ApplicationRecord\n  mount_uploader :image, ImageUploader\n\n  def small\n    image.thumb.url\n  end\nend\n";
    let app = app_from(&[("app/uploaders/image_uploader.rb", "class ImageUploader < CarrierWave::Uploader::Base\n  version :thumb do\n    process :mark\n  end\n  def mark\n  end\nend\n"), ("app/models/image.rb", model)]);
    let failures: Vec<String> =
        diagnose(&app).into_iter().filter(|d| d.code() == "send_dispatch_failed").map(|d| d.message).collect();
    assert!(failures.is_empty(), "{failures:?}");
}

/// Each form of an uploader's body the package does not run is named, none passed through to fail as the class loads or
/// to be dropped; the ones it does run are not.
#[test]
fn spinel_refuses_the_uploader_forms_the_package_does_not_carry() {
    let refusals = |body: &str| -> Vec<String> {
        let uploader = format!("class ImageUploader < CarrierWave::Uploader::Base\n{body}\nend\n");
        let mut app = app_from(&[("app/uploaders/image_uploader.rb", &uploader), ("app/models/image.rb", IMAGE)]);
        roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
        roundhouse::lower::mount_uploader::uploader_refusals(&app).into_iter().map(|(_, why)| why).collect()
    };
    for (body, names) in [
        ("  storage :fog", "`storage`"),
        ("  process convert: \"png\"", "`process convert:`"),
        ("  process resize_to_fill: [10, 10, \"Center\"]", "`process resize_to_fill:`"),
        ("  process mark: [1], if: ->(img, opts) { true }", "a condition"),
        ("  version :thumb, from_version: :big do\n  end", "`from_version:`"),
        ("  version :thumb do\n    storage :file\n  end", "anything but `process`"),
        ("  version :thumb do\n    version :mini do\n    end\n  end", "anything but `process`"),
        ("  before :cache, :check", "`before`"),
        ("  include CarrierWave::MiniMagick", "MiniMagick"),
        ("  def content_type_allowlist\n    /image\\//\n  end", "`content_type_allowlist`"),
        ("  def size_range\n    1..5\n  end", "`size_range`"),
    ] {
        let found = refusals(body);
        assert!(found.iter().any(|m| m.contains(names)), "{body}\n{found:?}");
    }
    let carried = "  storage :file\n  process :mark, :mark, if: :big?\n  process resize_to_fit: [10, 10]\n  version :thumb, unless: :big? do\n    process resize_to_fit: [5, 5]\n  end\n  version :plain\n  def extension_allowlist\n    %w(png)\n  end";
    assert_eq!(refusals(carried), Vec::<String>::new());
}

/// A permitted column a mounted uploader holds is a file on the params class, and a value given to `new` or `update`
/// reaches the uploader as it is: as Strings, the upload was dropped and a text field named a file on the server.
#[test]
fn spinel_hands_the_uploader_the_file_of_a_form() {
    let controller = "class ImagesController < ApplicationController\n  def create\n    @image = Image.new(image_params)\n    @image.save\n    head :ok\n  end\n\n  private\n\n  def image_params\n    params.require(:image).permit(:image, :remove_image, :image_cache)\n  end\nend\n";
    let mut app = app_from(&[
        ("app/uploaders/image_uploader.rb", UPLOADER),
        ("app/models/image.rb", "class Image < ApplicationRecord\n  mount_uploader :image, ImageUploader\n  validates :image, presence: true\nend\n"),
        ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
        ("app/controllers/images_controller.rb", controller),
        ("config/routes.rb", "Rails.application.routes.draw do\n  resources :images, only: [:create]\nend\n"),
    ]);
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let files = project::target_files(&app, Path::new("."), BuildTarget::Spinel).expect("emit");
    let all = |needle: &str| files.iter().any(|(p, c)| p.starts_with("app/") && c.contains(needle));
    let model = &files.iter().find(|(p, _)| p == "app/models/image.rb").expect("model").1;
    assert!(all("ActionDispatch::Http::UploadedFile.from_params(sub, \"image\")"));
    assert!(!model.contains("attrs[:image]&.to_s"), "{model}");
    for wanted in ["self.image = attrs[:image] if attrs.key?(:image)", "instance.remove_image = p.remove_image", "instance.image_cache = p.image_cache", "if image.blank?", "@_image_mounter = nil"] {
        assert!(model.contains(wanted), "missing {wanted:?}:\n{model}");
    }
}

/// A subclass of the mounting model takes the file too, and one of an uploader keeps its own processors beside the ones
/// it inherits.
#[test]
fn spinel_carries_an_inherited_mount_and_an_inherited_uploader() {
    let mut files = LIFECYCLE_APP.to_vec();
    let controller = "class PhotosController < ApplicationController\n  def create\n    @photo = Photo.new(photo_params)\n    @photo.save\n    head :ok\n  end\n\n  private\n\n  def photo_params\n    params.require(:photo).permit(:image)\n  end\nend\n";
    files.extend([
        ("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"images\", force: :cascade do |t|\n    t.string \"type\"\n    t.string \"image\"\n  end\nend\n"),
        ("app/models/photo.rb", "class Photo < Image\nend\n"),
        ("app/uploaders/big_uploader.rb", "class BigUploader < ImageUploader\n  process :grow\n  version :huge\n\n  def grow\n  end\nend\n"),
        ("app/controllers/photos_controller.rb", controller),
        ("config/routes.rb", "Rails.application.routes.draw do\n  resources :images, only: [:create]\n  resources :photos, only: [:create]\nend\n"),
    ]);
    let mut app = app_from(&files);
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let files = project::target_files(&app, Path::new("."), BuildTarget::Spinel).expect("emit");
    let file = |name: &str| &files.iter().find(|(path, _)| path.ends_with(name)).unwrap_or_else(|| panic!("no {name}")).1;
    assert!(file("models/photo_params.rb").contains("ActionDispatch::Http::UploadedFile.from_params(sub, \"image\")"));
    let uploader = file("models/big_uploader.rb");
    for wanted in ["  process :grow\n", "  version :huge\n", "      grow()\n", "      mark()\n", "small?(@file)", "versions[:huge]"] {
        assert!(uploader.contains(wanted), "{wanted}\n{uploader}");
    }
}

/// A request's thread on Spinel has no room for the frame of a `send` whose name is only known at run time.
#[test]
fn spinel_writes_out_the_calls_an_uploader_s_body_names() {
    let mut app = app_from(LIFECYCLE_APP);
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let files = project::target_files(&app, Path::new("."), BuildTarget::Spinel).expect("emit");
    let uploader = &files.iter().find(|(path, _)| path.ends_with("models/image_uploader.rb")).expect("uploader").1;
    for wanted in [
        "if name == :mark && params.length == 0\n      mark()\n",
        "if name == :resize_to_fit && params.length == 2\n      resize_to_fit(params[0], params[1])\n",
        "small?(@file)",
    ] {
        assert!(uploader.contains(wanted), "{wanted}\n{uploader}");
    }
}

/// A replacement a transaction rolls back: its files go, the record's own stay. Not in the shared script: a small app
/// on Spinel raises NoMethodError for the runtime's own `_rolled_back` at any rollback, an uploader or not.
const ROLLBACK: &str = r#"
image = Image.new(image: upload.call("first.png"))
image.save
begin
  ActiveRecord::Base.transaction do
    image.update(image: upload.call("undone.png"))
    raise "undo"
  end
rescue RuntimeError => e
  puts "rolled back: #{e.message} stored=#{stored.call}"
end
"#;

const ROLLBACK_OUTPUT: &str = "rolled back: undo stored=/uploads/4/first.png /uploads/4/thumb_first.png\n";

/// The rest of a record's life, from a form's params to its destroy: `support/mount_uploader_lifecycle.rb`, which
/// Spinel runs too.
#[test]
fn the_lowered_model_keeps_its_files_through_a_record_s_life_on_cruby() {
    let mut app = app_from(LIFECYCLE_APP);
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    roundhouse::lower::mount_uploader::lower(&mut app);
    let files = project::target_files(&app, Path::new("."), BuildTarget::Ruby).expect("emit");
    let dir = scratch::dir("mount-uploader-lifecycle");
    for (path, text) in &files {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    let script = format!("require File.expand_path(\"main\", Dir.pwd)\nMain.configure_default_adapter!\n{LIFECYCLE}{ROLLBACK}");
    let out = std::process::Command::new("ruby")
        .arg("-I").arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime/gems/carrierwave"))
        .args(["-r", "carrierwave", "-e", &script])
        .current_dir(&dir)
        .env("BLOG_DB", ":memory:")
        .env("RAILS_ENV", "test")
        .output()
        .expect("ruby");
    let wanted = format!("{LIFECYCLE_OUTPUT}{ROLLBACK_OUTPUT}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), wanted, "{}", String::from_utf8_lossy(&out.stderr));
}

/// The output both compiled trees are held to, against the gem itself: the same app and script over carrierwave 3.1.4 and
/// ActiveRecord. Skipped where the gems are not installed.
#[test]
fn the_life_of_a_mounted_file_is_the_real_gem_s() {
    let oracle = include_str!("support/mount_uploader_oracle.rb");
    let ruby = |script: &str| {
        let dir = scratch::dir("mount-uploader-oracle");
        std::process::Command::new("ruby").args(["-e", script]).current_dir(&dir).output().expect("ruby")
    };
    if !ruby(oracle).status.success() {
        eprintln!("skipped: carrierwave 3.1.4, rails or sqlite3 is not installed");
        return;
    }
    let source = |name: &str| LIFECYCLE_APP.iter().find(|(path, _)| *path == name).expect("app file").1;
    let (uploader, model) = (source("app/uploaders/image_uploader.rb"), source("app/models/image.rb"));
    let out = ruby(&format!("{oracle}\n{uploader}\n{model}\n{LIFECYCLE}{ROLLBACK}"));
    assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{LIFECYCLE_OUTPUT}{ROLLBACK_OUTPUT}"), "{}", String::from_utf8_lossy(&out.stderr));
}

/// The generated methods on CRuby, over the package the Spinel tree carries: a record takes an upload, the column
/// takes its name on save, the file moves to the store, and a reload reads it back. The tree is the Ruby family's
/// with the Spinel lowering applied to the model; Spinel's own compile is not run here.
#[test]
fn the_lowered_model_stores_an_upload_and_reads_it_back_on_cruby() {
    use std::process::Command;
    let uploader = "class ImageUploader < CarrierWave::Uploader::Base\n  storage :file\n  def store_dir\n    \"uploads/#{model.id}\"\n  end\n  version :thumb do\n    process :resize_to_fit => [10, 10]\n  end\n  def resize_to_fit(width, height)\n    File.write(current_path, \"#{width}x#{height}\")\n  end\nend\n";
    let model = "class Image < ApplicationRecord\n  mount_uploader :image, ImageUploader\nend\n";
    let mut app = {
        let tree: HashMap<PathBuf, Vec<u8>> = [
            ("Gemfile.lock", LOCK),
            ("db/schema.rb", SCHEMA),
            ("app/models/application_record.rb", APPLICATION_RECORD),
            ("app/uploaders/image_uploader.rb", uploader),
            ("app/models/image.rb", model),
        ]
        .iter()
        .map(|(p, t)| (PathBuf::from(p), t.as_bytes().to_vec()))
        .collect();
        ingest_app_from_tree(tree).expect("ingest")
    };
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    roundhouse::lower::mount_uploader::lower(&mut app);
    let files = project::target_files(&app, Path::new("."), BuildTarget::Ruby).expect("emit");

    let dir = std::env::temp_dir().join(format!("rh-mount-uploader-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (path, text) in &files {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime/gems/carrierwave");
    let script = r#"
require "tmpdir"
require File.expand_path("main", Dir.pwd)
Main.configure_default_adapter!
Dir.mktmpdir do |root|
  CarrierWave.configure { |c| c.root = root }
  src = File.join(root, "in.png"); File.write(src, "PNGDATA")
  image = Image.new
  image.image = { tempfile: src, filename: "My Pic.png" }
  puts "staged=#{image.image.present?} column=#{image[:image].inspect}"
  image.save!
  puts "column=#{image[:image].inspect} id=#{image.id}"
  puts "url=#{image.image_url}"
  puts "thumb=#{image.image_url(:thumb)}"
  puts "stored=#{File.exist?(File.join(root, "uploads/#{image.id}/My_Pic.png"))}"
  again = Image.find(image.id)
  puts "reloaded=#{again.image.url} present=#{again.image.present?}"
  image.remove_image!
  puts "removed=#{image.image.present?} column=#{image[:image].inspect}"
end
"#;
    let out = Command::new("ruby")
        .arg("-I").arg(&package).arg("-r").arg("carrierwave")
        .arg("-e").arg(script)
        .current_dir(&dir)
        .env("BLOG_DB", ":memory:")
        .env("RAILS_ENV", "test")
        .output()
        .expect("ruby");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert_eq!(
        stdout,
        "staged=true column=nil\n\
         column=\"My_Pic.png\" id=1\n\
         url=/uploads/1/My_Pic.png\n\
         thumb=/uploads/1/thumb_My_Pic.png\n\
         stored=true\n\
         reloaded=/uploads/1/My_Pic.png present=true\n\
         removed=false column=nil\n",
        "{stderr}"
    );
}
