//! A test helper with keyword parameters called via positional splat
//! (`list_page(*pair, columns: false)`) cannot flatten its keyword parameters
//! into positional slots without colliding with optional positional parameters
//! filled at runtime by the splat.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

const TEST_FILE: &str = r##"
class SplatKwargsHelperTest < ActiveSupport::TestCase
  test "positional splat with keyword arguments preserves optional positional defaults" do
    pages = {
      nil => [ %w[a b], "cursor-2" ],
      "cursor-2" => [ %w[c] ]
    }

    first = list_page(*pages[nil], columns: true)
    assert_equal({ items: %w[a b], next_cursor: "cursor-2", columns: true }, first)

    second = list_page(*pages["cursor-2"], columns: false)
    assert_equal({ items: %w[c], next_cursor: "", columns: false }, second)

    direct = list_page(%w[d])
    assert_equal({ items: %w[d], next_cursor: "", columns: true }, direct)
  end

  private

  def list_page(items, next_cursor = "", columns: true)
    { items: items, next_cursor: next_cursor, columns: columns }
  end
end
"##;

#[test]
fn test_helper_called_with_positional_splat_keeps_keyword_params() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), b"ActiveRecord::Schema.define do\nend\n".to_vec()),
        (PathBuf::from("config/routes.rb"), b"Rails.application.routes.draw do\nend\n".to_vec()),
        (PathBuf::from("test/test_helper.rb"), b"".to_vec()),
        (PathBuf::from("test/models/splat_kwargs_helper_test.rb"), TEST_FILE.as_bytes().to_vec()),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(tree).expect("ingest app");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    let files: HashMap<String, String> = target_files(&app, Path::new("."), BuildTarget::Ruby)
        .expect("emit")
        .into_iter()
        .collect();

    let test_path = files
        .keys()
        .find(|k| k.ends_with("splat_kwargs_helper_test.rb"))
        .expect("emitted test file")
        .clone();
    let emitted = &files[&test_path];
    assert!(
        emitted.contains("def list_page(items, next_cursor = \"\", columns: true)"),
        "expected keyword parameter signature to be preserved:\n{emitted}"
    );

    let dir = std::env::temp_dir().join(format!("rh-splat-kwargs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (rel, content) in &files {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, content).unwrap();
    }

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
