//! Tests for:
//! 1. Chained `Time - dur1 - dur2` and untyped `time - TYPED_DURATION` lowering
//!    in `src/lower/duration.rs`.
//! 2. `request.format = :html` (parsed as `Send { method: "format=" }`) rewriting
//!    to `self.request_format = :html` in `rewrite_request_format`.
//! 3. `OpenSSL` runtime anchor (`runtime/openssl_spinel`) emitted for OpenSSL users.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::project::BuildTarget;

fn build_spinel_files(files: &[(&str, &str)]) -> HashMap<String, String> {
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let ctrl_lcs: Vec<_> = app
        .controllers
        .iter()
        .map(roundhouse::lower::lower_controller_to_library_class)
        .collect();
    app.library_classes.extend(ctrl_lcs);
    roundhouse::emit::ruby::emit_library(&app)
        .into_iter()
        .map(|f| (f.path.to_string_lossy().into_owned(), f.content))
        .collect()
}

#[test]
fn chained_time_minus_duration_and_untyped_time_minus_typed_duration_lower_cleanly() {
    let emitted = build_spinel_files(&[
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/token_cache.rb",
            r#"
module TokenCache
  FRESH_FOR = 30.minutes
  REFRESH_BEFORE = 10.minutes

  class << self
    GRACE = 5.minutes

    def cutoff
      Time.current - FRESH_FOR - GRACE
    end

    def fresh?(entry, now)
      entry[:expires_at] - REFRESH_BEFORE > now
    end

    def load_key(pem)
      OpenSSL::PKey::RSA.new(pem, "")
    end
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            r#"
class PingsController < ApplicationController
  before_action :force_html

  def show
    _c = TokenCache.cutoff
    _f = TokenCache.fresh?({ expires_at: Time.current }, Time.current)
    _k = TokenCache.load_key("pem")
    render plain: "ok"
  end

  private

  def force_html
    request.format = :html
  end
end
"#,
        ),
    ]);

    let cache_rb = emitted
        .iter()
        .find(|(p, _)| p.ends_with("token_cache.rb"))
        .map(|(_, c)| c.as_str())
        .expect("token_cache.rb emitted");

    assert!(
        cache_rb.contains("ActiveSupport::Duration.time_operand(TokenCache::GRACE)")
            || cache_rb.contains("TokenCache::GRACE.value")
            || cache_rb.contains("ActiveSupport::Duration.sub(Time.now.utc - TokenCache::FRESH_FOR.value, TokenCache::GRACE)"),
        "expected chained `Time.current - FRESH_FOR - GRACE` to unwrap GRACE:\n{cache_rb}"
    );
    assert!(
        cache_rb.contains("TokenCache::REFRESH_BEFORE.value")
            || cache_rb.contains("ActiveSupport::Duration.sub(entry[:expires_at], TokenCache::REFRESH_BEFORE)"),
        "expected `entry[:expires_at] - REFRESH_BEFORE` to handle Time unwrap safely:\n{cache_rb}"
    );
    assert!(
        cache_rb.contains("runtime/openssl_spinel"),
        "expected OpenSSL usage to require runtime/openssl_spinel:\n{cache_rb}"
    );

    let ctrl_rb = emitted
        .iter()
        .find(|(p, _)| p.contains("pings_controller"))
        .map(|(_, c)| c.as_str())
        .expect("pings_controller emitted");
    assert!(
        ctrl_rb.contains("self.request_format = :html"),
        "expected `request.format = :html` to rewrite to `self.request_format = :html`:\n{ctrl_rb}"
    );
}

#[test]
fn untyped_duration_arith_preserves_custom_receivers_and_handles_time_at_runtime() {
    let emitted = build_spinel_files(&[
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/custom_arith.rb",
            r#"
class CustomClock
  def +(other)
    other
  end

  def -(other)
    other
  end
end

module CustomArith
  OFFSET = 5.minutes

  def self.shift_plus(recv)
    recv + OFFSET
  end

  def self.shift_minus(recv)
    recv - OFFSET
  end

  def self.shift_untyped(bag)
    bag[:val] + OFFSET
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _a = CustomArith.shift_plus(Time.current)\n    _b = CustomArith.shift_plus(CustomClock.new)\n    _c = CustomArith.shift_minus(Time.current)\n    _d = CustomArith.shift_minus(CustomClock.new)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ]);

    let custom_rb = emitted
        .iter()
        .find(|(p, _)| p.ends_with("custom_arith.rb"))
        .map(|(_, c)| c.as_str())
        .expect("custom_arith.rb emitted");
    assert!(
        custom_rb.contains("ActiveSupport::Duration.add(recv, CustomArith::OFFSET)")
            && custom_rb.contains("ActiveSupport::Duration.sub(recv, CustomArith::OFFSET)")
            && custom_rb.contains("ActiveSupport::Duration.add(bag[:val], CustomArith::OFFSET)"),
        "expected untyped/mixed receiver +/- typed Duration to dispatch via Duration.add/sub:\n{custom_rb}"
    );

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
require_relative "runtime/spinel/active_support_duration"

class CustomClock
  def +(other)
    other.is_a?(ActiveSupport::Duration) ? [:plus_dur, other.value] : [:plus_num, other]
  end

  def -(other)
    other.is_a?(ActiveSupport::Duration) ? [:minus_dur, other.value] : [:minus_num, other]
  end
end

offset = ActiveSupport::Duration.minutes(5)
t0 = Time.utc(2026, 1, 2, 3, 4, 5)
raise "time add" unless ActiveSupport::Duration.add(t0, offset) == Time.utc(2026, 1, 2, 3, 9, 5)
raise "time sub" unless ActiveSupport::Duration.sub(t0, offset) == Time.utc(2026, 1, 2, 2, 59, 5)

clock = CustomClock.new
raise "custom add" unless ActiveSupport::Duration.add(clock, offset) == [:plus_dur, 300]
raise "custom sub" unless ActiveSupport::Duration.sub(clock, offset) == [:minus_dur, 300]
puts "ALL OK"
"#;
    let out = std::process::Command::new("ruby")
        .arg("-e")
        .arg(script)
        .current_dir(root)
        .output()
        .expect("ruby is on PATH");
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("ALL OK"),
        "Duration.add/sub runtime check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn request_format_setter_synchronizes_controller_and_request_object() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
$LOAD_PATH.unshift(File.expand_path("runtime/ruby", Dir.pwd))
require "action_dispatch/mime_negotiation"
require "action_dispatch/request"
require "action_controller/base"
require "action_controller/current"

ctrl = ActionController::Base.new
req = ActionDispatch::Request.for({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/ping" })
ctrl.request = req
ctrl.request_format = :html
raise "initial req format" unless req.format.to_sym.to_s == "html"
ctrl.request_format = :json
raise "ctrl format" unless ctrl.request_format == :json
raise "req format after set" unless req.format.to_sym.to_s == "json"
raise "retained req format" unless ctrl.request.equal?(req) && req.format.json?

# Mirror the CRuby overlay's `@_request` override of `request` / `request=`.
class OverlayCtrl < ActionController::Base
  def request; @_request; end
  def request=(v); @_request = v; end
end
ctrl2 = OverlayCtrl.new
req2 = ActionDispatch::Request.for({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/ping" })
ctrl2.request = req2
ctrl2.request_format = :json
raise "overlay ctrl2 format" unless ctrl2.request_format == :json
raise "overlay req2 format" unless req2.format.to_sym.to_s == "json"
puts "ALL OK"
"#;
    let out = std::process::Command::new("ruby")
        .arg("-e")
        .arg(script)
        .current_dir(root)
        .output()
        .expect("ruby is on PATH");
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("ALL OK"),
        "request_format= sync check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
