//! End-to-end tests for ActionController / ActionView / UploadedFile Rails parity:
//! - `stale?(etag: Array, last_modified:, public:)`
//! - `redirect_to(..., allow_other_host: true)`
//! - `render xml: <expr>`
//! - `send_file(path, filename:, type:, disposition:)`
//! - 3-arg `pluralize(count, singular, plural)`
//! - `ActionDispatch::Http::UploadedFile#tempfile` and `#path`
#[path = "support/scratch.rs"]
mod scratch;

use std::path::PathBuf;
use std::process::Command;

struct App(PathBuf);

impl App {
    fn new() -> Self {
        let app = Self(scratch::dir("roundhouse-ctrl-parity"));
        app.write("db/schema.rb", "ActiveRecord::Schema[8.1].define do\nend\n");
        app.write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  get "/meta", to: "demo#meta"
  get "/sso", to: "demo#sso"
  get "/cached", to: "demo#cached"
  get "/dl", to: "demo#dl"
  get "/list", to: "demo#list"
end
"#,
        );
        app.write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        );
        app.write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        );
        app.write(
            "app/controllers/demo_controller.rb",
            r#"class DemoController < ApplicationController
  def meta
    render xml: build_xml
  end

  def build_xml
    "<root><ok/></root>"
  end

  def sso
    redirect_to "https://idp.example.test/sso", allow_other_host: true
  end

  def cached
    if stale?(etag: [123, "v1"], last_modified: Time.utc(2026, 1, 1, 0, 0, 0), public: true)
      render plain: "fresh-body"
    end
  end

  def dl
    send_file "/tmp/rh_demo_send_file.txt", filename: "hello.txt", type: "text/plain", disposition: "attachment"
  end

  def list
    @count = 2
  end
end
"#,
        );
        app.write(
            "app/views/demo/list.html.erb",
            "<p><%= pluralize(@count, \"página\", \"páginas\") %> | <%= pluralize(1, \"página\", \"páginas\") %> | <%= pluralize(nil, \"person\", \"people\") %> | <%= pluralize(false, \"person\", \"people\") %> | <%= pluralize(\"\", \"person\", \"people\") %></p>\n",
        );
        app
    }

    fn write(&self, path: &str, source: &str) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }

    fn emit(&self, target: &str) -> (bool, String, PathBuf) {
        let out = self.0.join("out").join(target);
        let _ = std::fs::remove_dir_all(&out);
        let output = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
            .args(["--target", target])
            .arg(&self.0)
            .arg("-o")
            .arg(&out)
            .output()
            .expect("run roundhouse");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
            out,
        )
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn controller_runtime_rails_parity_emits_and_runs() {
    let app = App::new();
    let (ok, err, out) = app.emit("spinel");
    assert!(ok, "spinel emit failed:\n{err}");

    let ctrl = std::fs::read_to_string(out.join("app/controllers/demo_controller.rb")).unwrap();
    assert!(
        ctrl.contains("content_type: \"application/xml\""),
        "expected render xml: to emit content_type application/xml:\n{ctrl}"
    );
    let view = std::fs::read_to_string(out.join("app/views/demo/list.rb")).unwrap();
    assert!(
        view.contains("Inflector.pluralize_formatted_with"),
        "expected 3-arg pluralize to lower to Inflector.pluralize_formatted_with:\n{view}"
    );

    let probe = r#"
require_relative "runtime/inflector"
require_relative "runtime/multipart"
require_relative "runtime/action_controller_send_data"

raise "p2" unless Inflector.pluralize_formatted_with("2", "página", "páginas") == "2 páginas"
raise "p1" unless Inflector.pluralize_formatted_with("1", "página", "páginas") == "1 página"
raise "p0" unless Inflector.pluralize_formatted_with("0", "página", "páginas") == "0 páginas"
raise "p_nil_irreg" unless Inflector.pluralize_formatted_with("2", "person", nil) == "2 people"
raise "p_false_irreg" unless Inflector.pluralize_formatted_with("2", "person", false) == "2 people"
raise "p_empty_str" unless Inflector.pluralize_formatted_with("2", "item", "") == "2 "

uf = ActionDispatch::Http::UploadedFile.new(+"PK\x03\x04hello", "site.zip", "application/zip")
tf = uf.tempfile
uf.read.clear
raise "upload.read.clear corrupted upload.read" unless uf.read == "PK\x03\x04hello"
raise "upload.read.clear corrupted tempfile.read" unless tf.read == "PK\x03\x04hello"
tf.rewind
raise "missing path" unless File.exist?(tf.path)
raise "bad disk bytes" unless File.binread(tf.path) == "PK\x03\x04hello"
z = tf.read(0)
raise "read(0) must be mutable empty string" unless z == "" && !z.frozen?
z << "ok"
raise "read(0) mutate failed" unless z == "ok"
raise "bad read" unless tf.read(2) == "PK" && tf.read == "\x03\x04hello"
tf.rewind
raise "bad rewind" unless tf.read == "PK\x03\x04hello"
tf.unlink
raise "unlink failed" if File.exist?(tf.path)

long_ext_upload = ActionDispatch::Http::UploadedFile.new("abc", "report." + ("x" * 220), "application/octet-stream")
long_tf = long_ext_upload.tempfile
raise "basename exceeded 255 bytes" unless File.basename(long_tf.path).bytesize <= 255
raise "long ext file missing" unless File.exist?(long_tf.path)
long_tf.unlink

require_relative "runtime/action_view/view_helpers"
module ViewBufferCap
  def self.alloc(_sym); +""; end
  def self.store(_sym, _len); end
end unless defined?(ViewBufferCap)
module ActiveSupport
  module Notifications
    def self.render_start; nil; end
    def self.render_finish(*); end
  end
end unless defined?(ActiveSupport::Notifications)
require_relative "app/views/demo/list"
rendered = Views::Demo.list(2)
raise "expected 0 people for nil/false and empty count preserved: #{rendered.inspect}" unless rendered.include?("2 páginas | 1 página | 0 people | 0 people |  people")

puts "CTRL_PARITY_OK"
"#;
    std::fs::write(out.join("_probe.rb"), probe).unwrap();
    let run = Command::new("ruby")
        .arg(out.join("_probe.rb"))
        .current_dir(&out)
        .output()
        .expect("run ruby probe");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && stdout.contains("CTRL_PARITY_OK"),
        "probe failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn render_xml_refuses_non_string_values() {
    let app = App::new();
    app.write(
        "app/controllers/demo_controller.rb",
        r#"class DemoController < ApplicationController
  def meta
    render xml: { ok: true }
  end

  def list
    @count = 2
  end
end
"#,
    );
    let (ok, err, _out) = app.emit("spinel");
    assert!(!ok, "non-String render xml: must refuse rather than pass object as body");
    assert!(
        err.contains("`render xml:` with a non-String value is not lowered"),
        "expected render xml non-String diagnostic, got:\n{err}"
    );
}

#[test]
fn boolean_pluralize_counts_emit_valid_rust_without_bool_or_int() {
    let app = App::new();
    app.write(
        "app/controllers/demo_controller.rb",
        r#"class DemoController < ApplicationController
  def list
    @flag = false
    @count = 2
  end
end
"#,
    );
    app.write(
        "app/views/demo/list.html.erb",
        "<p><%= pluralize(false, \"person\", \"people\") %> | <%= pluralize(true, \"person\", \"people\") %> | <%= pluralize(@flag, \"person\", \"people\") %> | <%= pluralize(@count, \"person\", \"people\") %></p>\n",
    );
    let (ok, err, out) = app.emit("rust");
    assert!(ok, "rust emit failed:\n{err}");
    let mut rs_sources = Vec::new();
    fn collect_rs(dir: &std::path::Path, out: &mut Vec<(PathBuf, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                collect_rs(&p, out);
            } else if p.extension().is_some_and(|e| e == "rs") {
                out.push((p.clone(), std::fs::read_to_string(&p).unwrap()));
            }
        }
    }
    collect_rs(&out.join("src"), &mut rs_sources);
    let view_rs = rs_sources
        .iter()
        .find(|(p, src)| !p.ends_with("inflector.rs") && src.contains("pluralize_formatted_with"))
        .map(|(_, src)| src.as_str())
        .expect("emitted Rust view calling pluralize_formatted_with");
    assert!(
        !view_rs.contains("|| 0"),
        "Rust view must not emit invalid bool || 0:\n{view_rs}"
    );
    assert!(
        view_rs.contains("Inflector::pluralize_count_label("),
        "Rust view must normalize dynamic count via Inflector::pluralize_count_label:\n{view_rs}"
    );
    let inf_rs = std::fs::read_to_string(out.join("src/inflector.rs"))
        .expect("read emitted src/inflector.rs");
    assert!(
        inf_rs.contains("pub fn pluralize_count_label("),
        "Rust Inflector must define pluralize_count_label:\n{inf_rs}"
    );
}
