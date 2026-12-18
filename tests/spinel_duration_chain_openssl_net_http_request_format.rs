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
        .find(|(p, _)| p.ends_with("pings_controller.rb"))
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
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_support_duration"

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
raise "int sub" unless ActiveSupport::Duration.sub(1000, offset) == 700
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

# Endpoint setup (`assign_request_format`) seeds controller format without
# clobbering a retained request's incoming non-JSON format such as `:xml`.
ctrl3 = ActionController::Base.new
req3 = ActionDispatch::Request.for({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/feed.xml" })
req3.format = "xml"
ctrl3.request = req3
ctrl3.assign_request_format(:html)
raise "endpoint ctrl3 format" unless ctrl3.request_format == :html
raise "endpoint req3 format clobbered: #{req3.format.to_sym}" unless req3.format.to_sym == :xml
ctrl3.request_format = :json
raise "explicit set after endpoint seed" unless ctrl3.request_format == :json && req3.format.to_sym == :json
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

#[test]
fn mixed_receiver_untyped_operand_and_float_union_and_spinel_duration_sub_precision() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/mixed_duration.rb",
            r#"
class CustomClock
  def +(other)
    other
  end

  def -(other)
    other
  end
end

module MixedDuration
  OFFSET = 5.minutes

  def self.shift_mixed_untyped(flag, bag)
    recv = flag ? Time.current : CustomClock.new
    recv - bag[:offset]
  end

  def self.shift_time_or_float(flag)
    (flag ? Time.current : 1000.0) - OFFSET
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _a = MixedDuration.shift_mixed_untyped(true, { offset: 5.minutes })\n    _b = MixedDuration.shift_time_or_float(false)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ]
    .into_iter()
    .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
    .collect();

    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);

    // `shift_time_or_float` must NOT force the `(Time | Float) - OFFSET` result type to `Ty::Time`.
    let mixed_cls = app
        .library_classes
        .iter()
        .find(|c| c.name.0.as_str() == "MixedDuration")
        .expect("MixedDuration class");
    let tof = mixed_cls
        .methods
        .iter()
        .find(|m| m.name.as_str() == "shift_time_or_float")
        .expect("shift_time_or_float method");
    assert_ne!(
        tof.body.ty,
        Some(roundhouse::ty::Ty::Time),
        "Time | Float receiver must not be forced to Ty::Time: {:?}",
        tof.body.ty
    );

    let ctrl_lcs: Vec<_> = app
        .controllers
        .iter()
        .map(roundhouse::lower::lower_controller_to_library_class)
        .collect();
    app.library_classes.extend(ctrl_lcs);
    let emitted: HashMap<String, String> = roundhouse::emit::ruby::emit_library(&app)
        .into_iter()
        .map(|f| (f.path.to_string_lossy().into_owned(), f.content))
        .collect();
    let mixed_rb = emitted
        .iter()
        .find(|(p, _)| p.ends_with("mixed_duration.rb"))
        .map(|(_, c)| c.as_str())
        .expect("mixed_duration.rb emitted");
    assert!(
        mixed_rb.contains("recv.is_a?(Time)")
            && mixed_rb.contains("ActiveSupport::Duration.time_operand(bag[:offset])")
            && !mixed_rb.contains("ActiveSupport::Duration.sub(recv"),
        "expected runtime Time guard for mixed receiver with untyped operand:\n{mixed_rb}"
    );

    // Verify Spinel runtime `ActiveSupport::Duration.sub` keeps exact precision > 2**53.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
require_relative "runtime/spinel/active_support_duration"

big = ActiveSupport::Duration.seconds(9007199254740993)
one = ActiveSupport::Duration.seconds(1)
diff = ActiveSupport::Duration.sub(big, one)
raise "expected exact Integer 9007199254740992, got #{diff.seconds.inspect} (#{diff.seconds.class})" unless diff.seconds == 9007199254740992 && diff.seconds.is_a?(Integer)

frac = ActiveSupport::Duration.sub(ActiveSupport::Duration.seconds(5.5), one)
raise "expected Float 4.5, got #{frac.seconds.inspect}" unless frac.seconds == 4.5 && frac.seconds.is_a?(Float)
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
        "Spinel Duration.sub precision check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
