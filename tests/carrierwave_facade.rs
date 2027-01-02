//! The CarrierWave package the Spinel tree carries (`runtime/gems/carrierwave`): an uploader caches, stores and
//! retrieves a file, a version is its prefixed copy, and a mounted column keeps the stored name. Run on CRuby
//! here; the Spinel tree compiles the same Ruby.
use std::path::Path;
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{self, BuildTarget};

#[path = "support/scratch.rs"]
mod scratch;

const SCRIPT: &str = r##"
require "tmpdir"
require "carrierwave"
class Rec
  def initialize; @a = {}; end
  def id; 7; end
  def read_attribute(k); @a[k]; end
  def write_attribute(k, v); @a[k] = v; end
end
class ImageUploader < CarrierWave::Uploader::Base
  storage :file
  def store_dir; "uploads/#{model.id}"; end
  def extension_allowlist; %w(jpg png); end
  version :thumb do
    process :resize_to_fit => [250, 250]
  end
  process :store_dimensions
  def store_dimensions; model.write_attribute(:bytes, file.size); end
  def resize_to_fit(width, height); model.write_attribute(:thumb, "#{width}x#{height}"); end
end
Dir.mktmpdir do |d|
  CarrierWave.configure { |c| c.root = d }
  src = File.join(d, "in.png"); File.write(src, "PNGDATA")
  rec = Rec.new
  m = CarrierWave::Mounter.new(rec, :image, ImageUploader)
  m.cache({ tempfile: src, filename: "My Pic.png" })
  m.write_identifier
  puts "column=#{rec.read_attribute(:image)}"
  m.store!
  u = m.uploader
  puts "url=#{u.url}"
  puts "versions=#{u.versions.keys.inspect} thumb=#{u.versions[:thumb].url}"
  puts "stored=#{File.exist?(File.join(d, 'uploads/7/My_Pic.png'))} thumb_stored=#{File.exist?(File.join(d, 'uploads/7/thumb_My_Pic.png'))}"
  puts "processed=bytes #{rec.read_attribute(:bytes)} thumb #{rec.read_attribute(:thumb)}"
  again = CarrierWave::Mounter.new(rec, :image, ImageUploader)
  puts "reloaded=#{again.uploader.url} size=#{again.uploader.size}"
  bad = CarrierWave::Mounter.new(Rec.new, :image, ImageUploader)
  bad.cache({ tempfile: src, filename: "x.exe" })
  puts "integrity=#{bad.integrity_error.class}"
  m.remove!
  puts "removed=#{rec.read_attribute(:image).inspect}"
end
"##;

#[test]
fn an_uploader_caches_stores_and_retrieves_and_a_mount_keeps_the_name() {
    let dir = std::env::temp_dir().join(format!("rh-carrierwave-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let lib = Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime/gems/carrierwave");
    let out = Command::new("ruby").arg("-I").arg(&lib).arg("-e").arg(SCRIPT).output().expect("ruby");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "column=My_Pic.png\n\
         url=/uploads/7/My_Pic.png\n\
         versions=[:thumb] thumb=/uploads/7/thumb_My_Pic.png\n\
         stored=true thumb_stored=true\n\
         processed=bytes 7 thumb 250x250\n\
         reloaded=/uploads/7/My_Pic.png size=7\n\
         integrity=CarrierWave::IntegrityError\n\
         removed=nil\n"
    );
}

/// An uploader's own API, and what carrierwave 3.1.4 prints for it.
const UPLOADER: &str = include_str!("support/carrierwave_uploader.rb");
const UPLOADER_OUTPUT: &str = include_str!("support/carrierwave_uploader.txt");

fn run_uploader(setup: &[&str]) -> String {
    let dir = scratch::dir("carrierwave-uploader");
    let out = Command::new("ruby").args(setup).args(["-e", UPLOADER]).current_dir(&dir).output().expect("ruby");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn the_package_s_uploader_does_what_the_gem_s_does() {
    let lib = Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime/gems/carrierwave");
    assert_eq!(run_uploader(&["-I", lib.to_str().unwrap(), "-r", "carrierwave"]), UPLOADER_OUTPUT);
}

/// The record the package is held to, against the gem itself: a change to the script is recorded from here. Skipped
/// where the gem is not installed.
#[test]
fn the_recorded_uploader_output_is_the_gem_s() {
    // The locale is what the gem's Railtie loads in an app.
    let gem = r#"gem "carrierwave", "3.1.4"
require "active_support/all"
require "carrierwave"
I18n.load_path += Dir[File.join(Gem.loaded_specs["carrierwave"].full_gem_path, "lib/carrierwave/locale/*.yml")]
"#;
    if !Command::new("ruby").args(["-e", gem]).output().is_ok_and(|out| out.status.success()) {
        eprintln!("skipped: carrierwave 3.1.4 is not installed");
        return;
    }
    assert_eq!(run_uploader(&["-e", gem]), UPLOADER_OUTPUT);
}

#[test]
fn the_spinel_tree_ships_and_loads_the_package_when_the_lockfile_has_the_gem() {
    let lock = "GEM\n  remote: https://rubygems.org/\n  specs:\n    carrierwave (3.1.4)\n    rails (8.0.0)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  carrierwave\n  rails (~> 8.0)\n\nBUNDLED WITH\n   2.5.0\n";
    let files: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = [
        ("Gemfile.lock", lock),
        ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
    ]
    .iter()
    .map(|(p, t)| (std::path::PathBuf::from(p), t.as_bytes().to_vec()))
    .collect();
    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::analyze::Analyzer::new(&app).analyze(&mut app);
    let tree = project::target_files(&app, Path::new("."), BuildTarget::Spinel).expect("emit");
    assert!(tree.iter().any(|(p, _)| p == "runtime/gems/carrierwave/carrierwave.rb"));
    let boot = &tree.iter().find(|(p, _)| p == "boot.rb").expect("boot.rb").1;
    assert!(boot.contains("require_relative \"runtime/gems/carrierwave/carrierwave\""), "{boot}");
}

/// `include CarrierWave::Vips` over the ruby-vips gem, whose `Vips::Image` subset the Spinel tree's spinel-ruby-vips
/// package shares: two processors in a row on one file (the second must see the first's output), per version.
/// Skipped where the gem or libvips is not installed.
#[test]
fn the_vips_processors_run_in_order_on_the_cached_file() {
    let have_vips = Command::new("ruby").args(["-e", "require 'vips'"]).output().map(|o| o.status.success()).unwrap_or(false);
    if !have_vips {
        eprintln!("skipped: ruby-vips is not installed");
        return;
    }
    let script = r##"
require "tmpdir"
require "vips"
require "carrierwave"
require "carrierwave_vips"
class Rec
  def id; 1; end
  def read_attribute(k); nil; end
  def write_attribute(k, v); end
end
class ImageUploader < CarrierWave::Uploader::Base
  include CarrierWave::Vips
  def store_dir; "uploads/1"; end
  version :thumb do
    process :resize_to_fit => [40, 40]
    process :darken
  end
  def darken
    vips! { |builder| builder.custom { |image| image.invert } }
  end
end
Dir.mktmpdir do |d|
  CarrierWave.configure { |c| c.root = d }
  src = File.join(d, "in.png")
  Vips::Image.black(200, 100).add(10).cast("uchar").write_to_file(src)
  ImageUploader.new(Rec.new, :image).store!({ tempfile: src, filename: "a.png" })
  big = Vips::Image.new_from_file(File.join(d, "uploads/1/a.png"))
  thumb = Vips::Image.new_from_file(File.join(d, "uploads/1/thumb_a.png"))
  puts "original=#{big.width}x#{big.height} avg=#{big.avg.round}"
  puts "thumb=#{thumb.width}x#{thumb.height} avg=#{thumb.avg.round}"
  File.write(src, "not an image")
  m = CarrierWave::Mounter.new(Rec.new, :image, ImageUploader)
  m.cache({ tempfile: src, filename: "b.png" })
  puts "broken=#{m.processing_message} held=#{m.uploader.present?}"
end
"##;
    let lib = Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime/gems/carrierwave");
    let out = Command::new("ruby").arg("-I").arg(&lib).arg("-e").arg(script).output().expect("ruby");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "original=200x100 avg=10\nthumb=40x20 avg=245\nbroken=Failed to manipulate, maybe it is not an image? held=false\n");
}

/// An app never writes `require "vips"`: Bundler loads ruby-vips for it, and the Spinel tree has no Bundler. The
/// facade has to load it itself, or `Vips::Image` is undefined where its builder reads a file.
#[test]
fn the_vips_facade_loads_vips_itself() {
    let have_vips = Command::new("ruby").args(["-e", "require 'vips'"]).output().map(|o| o.status.success()).unwrap_or(false);
    if !have_vips {
        eprintln!("skipped: ruby-vips is not installed");
        return;
    }
    let lib = Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime/gems/carrierwave");
    let out = Command::new("ruby")
        .arg("-I")
        .arg(&lib)
        .arg("-e")
        .arg("require 'carrierwave'; require 'carrierwave_vips'; puts defined?(Vips::Image).inspect")
        .output()
        .expect("ruby");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "\"constant\"");
}
