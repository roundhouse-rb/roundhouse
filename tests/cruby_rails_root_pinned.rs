//! `Rails.root` and `Rails.public_path` on CRuby must remain pinned to the
//! emitted application root even when code or another thread calls `Dir.chdir`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

const TEST_FILE: &str = r##"
class RailsRootPinnedTest < ActiveSupport::TestCase
  test "Rails.root and Rails.public_path stay pinned across Dir.chdir" do
    boot_root = Rails.root.to_s
    boot_public = Rails.public_path.to_s
    Dir.chdir(Dir.tmpdir) do
      assert_equal boot_root, Rails.root.to_s
      assert_equal boot_public, Rails.public_path.to_s
      assert_equal File.join(boot_root, "app"), Rails.root.join("app").to_s
    end
  end
end
"##;

#[test]
fn cruby_rails_root_and_public_path_stay_pinned_across_chdir() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), b"ActiveRecord::Schema.define do\nend\n".to_vec()),
        (PathBuf::from("config/routes.rb"), b"Rails.application.routes.draw do\nend\n".to_vec()),
        (PathBuf::from("test/test_helper.rb"), b"".to_vec()),
        (PathBuf::from("test/models/rails_root_pinned_test.rb"), TEST_FILE.as_bytes().to_vec()),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(tree).expect("ingest app");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    let files: HashMap<String, String> = target_files(&app, Path::new("."), BuildTarget::Ruby)
        .expect("emit")
        .into_iter()
        .collect();

    let dir = std::env::temp_dir().join(format!("rh-rails-root-pinned-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (rel, content) in &files {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, content).unwrap();
    }

    let test_path = files
        .keys()
        .find(|k| k.ends_with("rails_root_pinned_test.rb"))
        .expect("emitted test file")
        .clone();
    let output = Command::new("ruby")
        .arg("-Ilib:test")
        .arg(&test_path)
        .current_dir(&dir)
        .output()
        .expect("run emitted test");
    let _ = std::fs::remove_dir_all(&dir);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "emitted test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
