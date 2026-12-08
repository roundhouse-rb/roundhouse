//! Tests lowering `@socket.extend(Mod)` inside a `Net::HTTP` subclass on Spinel
//! when `Mod` defines a single `rbuf_fill` hook (CRuby `Net::BufferedIO`
//! first-byte timing idiom) to a `wire_receive(n)` override + active flag.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::project::BuildTarget;

#[test]
fn net_http_subclass_socket_extend_rbuf_fill_lowers_to_wire_receive_on_spinel() {
    let files: Vec<(&str, &str)> = vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/call_log.rb",
            r#"
require "net/http"

module CallLog
  class Connection < Net::HTTP
    private

    def connect
      super
      @socket.extend(FirstByte) if CallLog.active? && @socket
    end
  end

  module FirstByte
    private

    def rbuf_fill(...)
      result = super
      CallLog.mark_first_byte
      result
    end
  end

  def self.active?
    true
  end

  def self.mark_first_byte
    nil
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _c = CallLog::Connection.new(\"example.com\", 80)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ];

    let tree: HashMap<PathBuf, Vec<u8>> = files
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    let diags = roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let extend_diags: Vec<_> = diags
        .iter()
        .filter(|d| d.message.contains("Object#extend"))
        .collect();
    assert!(
        extend_diags.is_empty(),
        "expected no Object#extend diagnostic for Net::HTTP @socket rbuf_fill hook: {extend_diags:?}"
    );

    let emitted = roundhouse::emit::ruby::emit_library(&app);
    let conn = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().contains("connection.rb"))
        .expect("connection.rb");
    assert!(
        !conn.content.contains("Object#extend not supported"),
        "expected Connection not to carry an Object#extend raise stub:\n{}",
        conn.content
    );
    assert!(
        conn.content.contains("@_rh_rbuf_fill_active = false")
            && conn.content.contains("@_rh_rbuf_fill_active = true")
            && conn.content.contains("def wire_receive(n)")
            && conn.content.contains("super(n)")
            && conn.content.contains("CallLog.mark_first_byte"),
        "expected Connection to define wire_receive(n) gated by @_rh_rbuf_fill_active:\n{}",
        conn.content
    );

    let first_byte = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().contains("first_byte.rb"))
        .expect("first_byte.rb");
    assert!(
        !first_byte.content.contains("def rbuf_fill(...)"),
        "expected FirstByte#rbuf_fill(...) to be restated to 0-arg def rbuf_fill:\n{}",
        first_byte.content
    );
}

#[test]
fn net_http_subclass_socket_extend_rbuf_fill_with_attr_accessor_const_dispatch() {
    let files: Vec<(&str, &str)> = vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/log_line.rb",
            r#"
require "net/http"

module LogLine
  class Connection < Net::HTTP
    private

    def connect
      super
      if @use_ssl
        @socket.extend(FirstByte).call_log = AlphaLog if @socket
      else
        @socket.extend(FirstByte).call_log = BetaLog if @socket
      end
    end
  end

  module FirstByte
    attr_accessor :call_log

    private

    def rbuf_fill(...)
      result = super
      call_log.mark
      result
    end
  end
end

module AlphaLog
  def self.mark; nil; end
end

module BetaLog
  def self.mark; nil; end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _c = LogLine::Connection.new(\"example.com\", 80)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ];

    let tree: HashMap<PathBuf, Vec<u8>> = files
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    let diags = roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let extend_diags: Vec<_> = diags
        .iter()
        .filter(|d| d.message.contains("Object#extend"))
        .collect();
    assert!(
        extend_diags.is_empty(),
        "expected no Object#extend diagnostic: {extend_diags:?}"
    );

    let emitted = roundhouse::emit::ruby::emit_library(&app);
    let conn = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("log_line/connection.rb"))
        .expect("log_line/connection.rb");
    assert!(
        !conn.content.contains("Object#extend not supported"),
        "expected no Object#extend stub:\n{}",
        conn.content
    );
    assert!(
        conn.content.contains("@_rh_rbuf_fill_call_log_tag = 0")
            && conn.content.contains("@_rh_rbuf_fill_call_log_tag = 1")
            && conn.content.contains("@_rh_rbuf_fill_call_log_tag = 2")
            && conn.content.contains("AlphaLog.mark")
            && conn.content.contains("BetaLog.mark"),
        "expected static tag dispatch in wire_receive(n):\n{}",
        conn.content
    );
}
