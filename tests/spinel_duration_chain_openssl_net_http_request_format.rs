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
            || cache_rb.contains("TokenCache::GRACE.value"),
        "expected chained `Time.current - FRESH_FOR - GRACE` to unwrap GRACE:\n{cache_rb}"
    );
    assert!(
        cache_rb.contains("TokenCache::REFRESH_BEFORE.value")
            || cache_rb.contains("ActiveSupport::Duration.time_operand(TokenCache::REFRESH_BEFORE)"),
        "expected `entry[:expires_at] - REFRESH_BEFORE` to unwrap REFRESH_BEFORE:\n{cache_rb}"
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
