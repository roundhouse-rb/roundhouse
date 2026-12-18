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
    let (connect_src, wire_receive_src) = conn
        .content
        .split_once("def wire_receive(n)")
        .unwrap_or_else(|| panic!("expected wire_receive(n) in connection.rb:\n{}", conn.content));
    assert!(
        connect_src.contains("@_rh_rbuf_fill_call_log_tag = 0"),
        "expected connect to reset call_log tag to 0:\n{connect_src}"
    );
    let (ssl_branch, plain_branch) = connect_src
        .split_once("if @use_ssl")
        .and_then(|(_, rest)| rest.split_once("else"))
        .unwrap_or_else(|| panic!("expected if @use_ssl / else branches in connect:\n{connect_src}"));
    assert!(
        ssl_branch.contains("@_rh_rbuf_fill_call_log_tag = 1")
            && !ssl_branch.contains("@_rh_rbuf_fill_call_log_tag = 2"),
        "expected @use_ssl branch to store tag 1 for AlphaLog:\n{connect_src}"
    );
    assert!(
        plain_branch.contains("@_rh_rbuf_fill_call_log_tag = 2")
            && !plain_branch.contains("@_rh_rbuf_fill_call_log_tag = 1"),
        "expected else branch to store tag 2 for BetaLog:\n{connect_src}"
    );

    let (_, after_tag1) = wire_receive_src
        .split_once("@_rh_rbuf_fill_call_log_tag == 1")
        .unwrap_or_else(|| panic!("expected tag 1 branch in wire_receive:\n{wire_receive_src}"));
    let (tag1_branch, after_tag2) = after_tag1
        .split_once("@_rh_rbuf_fill_call_log_tag == 2")
        .unwrap_or_else(|| panic!("expected tag 2 branch after tag 1 in wire_receive:\n{wire_receive_src}"));
    let (tag2_branch, _) = after_tag2
        .split_once("else")
        .unwrap_or_else(|| panic!("expected unset tag else branch after tag 2 in wire_receive:\n{wire_receive_src}"));
    assert!(
        tag1_branch.contains("AlphaLog.mark") && !tag1_branch.contains("BetaLog.mark"),
        "expected tag 1 branch in wire_receive to call AlphaLog.mark:\n{wire_receive_src}"
    );
    assert!(
        tag2_branch.contains("BetaLog.mark") && !tag2_branch.contains("AlphaLog.mark"),
        "expected tag 2 branch in wire_receive to call BetaLog.mark:\n{wire_receive_src}"
    );
}

fn lower_and_emit_spinel(
    files: Vec<(&str, &str)>,
) -> (Vec<roundhouse::diagnostic::Diagnostic>, Vec<roundhouse::emit::EmittedFile>) {
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    let diags = roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let emitted = roundhouse::emit::ruby::emit_library(&app);
    (diags, emitted)
}

#[test]
fn rooted_module_ref_resolves_to_root_not_nested_candidate() {
    let (diags, emitted) = lower_and_emit_spinel(vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/rooted_log.rb",
            r#"
require "net/http"

module RootedHook
  private
  def rbuf_fill(...)
    result = super
    RootMark.hit
    result
  end
end

module RootMark
  def self.hit; nil; end
end

module NestedMark
  def self.hit; nil; end
end

module CallLog
  module RootedHook
    private
    def rbuf_fill(...)
      result = super
      NestedMark.hit
      result
    end
  end

  class Connection < Net::HTTP
    private
    def connect
      super
      @socket.extend(::RootedHook) if @socket
    end
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _c = CallLog::Connection.new(\"example.com\", 80)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ]);
    assert!(diags.iter().all(|d| !d.message.contains("Object#extend")), "{diags:?}");
    let conn = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("call_log/connection.rb"))
        .expect("connection.rb");
    assert!(
        conn.content.contains("RootMark.hit") && !conn.content.contains("NestedMark.hit"),
        "expected ::RootedHook to select root hook:\n{}",
        conn.content
    );
}

#[test]
fn reopened_module_with_extended_hook_is_rejected() {
    let (diags, emitted) = lower_and_emit_spinel(vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/reopened_hook.rb",
            r#"
require "net/http"

module ReopenedHook
  private
  def rbuf_fill(...)
    result = super
    ReopenedMark.hit
    result
  end
end

module ReopenedHook
  def self.extended(_base)
    ReopenedMark.hit
  end
end

module ReopenedMark
  def self.hit; nil; end
end

class ReopenedConn < Net::HTTP
  private
  def connect
    super
    @socket.extend(ReopenedHook) if @socket
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _c = ReopenedConn.new(\"example.com\", 80)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ]);
    assert!(
        diags.iter().any(|d| d.message.contains("Object#extend")),
        "expected reopened module with self.extended to be rejected: {diags:?}"
    );
    let conn = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("reopened_conn.rb"))
        .expect("reopened_conn.rb");
    assert!(
        !conn.content.contains("def wire_receive"),
        "expected no wire_receive when module defines self.extended in another opening:\n{}",
        conn.content
    );
}

#[test]
fn delegated_connect_still_resets_activation_flag() {
    let (diags, emitted) = lower_and_emit_spinel(vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/delegated_conn.rb",
            r#"
require "net/http"

module DelegatedMark
  def self.hit; nil; end
end

module DelegatedHook
  private
  def rbuf_fill(...)
    result = super
    DelegatedMark.hit
    result
  end
end

class DelegatedConn < Net::HTTP
  private
  def connect
    super
    enable_hook if @use_ssl
  end

  def enable_hook
    @socket.extend(DelegatedHook) if @socket
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _c = DelegatedConn.new(\"example.com\", 80)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ]);
    assert!(diags.iter().all(|d| !d.message.contains("Object#extend")), "{diags:?}");
    let conn = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("delegated_conn.rb"))
        .expect("delegated_conn.rb");
    assert!(
        conn.content.contains("@_rh_rbuf_fill_active = false")
            && conn.content.contains("@_rh_rbuf_fill_active = true")
            && conn.content.contains("def wire_receive(n)"),
        "expected connect to reset @_rh_rbuf_fill_active even when delegating extend:\n{}",
        conn.content
    );
}

#[test]
fn socket_receiver_dependent_hook_is_rejected() {
    let (diags, emitted) = lower_and_emit_spinel(vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/self_hook.rb",
            r#"
require "net/http"

module SelfRecorder
  def self.record(_obj); nil; end
end

module SelfHook
  private
  def rbuf_fill(...)
    result = super
    SelfRecorder.record(self)
    result
  end
end

class SelfConn < Net::HTTP
  private
  def connect
    super
    @socket.extend(SelfHook) if @socket
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _c = SelfConn.new(\"example.com\", 80)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ]);
    assert!(
        diags.iter().any(|d| d.message.contains("Object#extend")),
        "expected self-dependent hook body to be rejected: {diags:?}"
    );
    let conn = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("self_conn.rb"))
        .expect("self_conn.rb");
    assert!(
        !conn.content.contains("def wire_receive"),
        "expected no wire_receive for self-dependent hook:\n{}",
        conn.content
    );
}

#[test]
fn fresh_receive_param_avoids_colliding_with_hook_local_n() {
    let (diags, emitted) = lower_and_emit_spinel(vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/collision_conn.rb",
            r#"
require "net/http"

module CollisionMark
  def self.record(_x); nil; end
end

module CollisionHook
  private
  def rbuf_fill(...)
    n = 0
    result = super
    CollisionMark.record(n)
    result
  end
end

class CollisionConn < Net::HTTP
  private
  def connect
    super
    @socket.extend(CollisionHook) if @socket
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _c = CollisionConn.new(\"example.com\", 80)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ]);
    assert!(diags.iter().all(|d| !d.message.contains("Object#extend")), "{diags:?}");
    let conn = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("collision_conn.rb"))
        .expect("collision_conn.rb");
    assert!(
        conn.content.contains("def wire_receive(_rh_wire_n)")
            && conn.content.contains("super(_rh_wire_n)")
            && !conn.content.contains("super(n)"),
        "expected fresh wire_receive param when hook binds local `n`:\n{}",
        conn.content
    );
}

#[test]
fn chained_setter_value_reader_only_slot_collision_unset_tag_and_dispatch_budget() {
    // 1. Value-used chained setter preserves RHS value + unset tag runs hook with nil
    //    + disjoint slots for `:log` (ConstTags) and `:log_tag` (Runtime).
    let (diags, emitted) = lower_and_emit_spinel(vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/rich_conn.rb",
            r#"
require "net/http"

module AlphaLog
  def self.mark(_tag); nil; end
end

module RichHook
  attr_accessor :log, :log_tag

  private
  def rbuf_fill(...)
    result = super
    log&.mark(log_tag)
    result
  end
end

class RichConn < Net::HTTP
  private
  def connect
    super
    if @use_ssl
      selected = (@socket.extend(RichHook).log = AlphaLog)
      @socket.extend(RichHook).log_tag = (@port || 0)
      selected
    else
      @socket.extend(RichHook) if @socket
    end
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _c = RichConn.new(\"example.com\", 80)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ]);
    assert!(diags.iter().all(|d| !d.message.contains("Object#extend")), "{diags:?}");
    let conn = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("rich_conn.rb"))
        .expect("rich_conn.rb");
    assert!(
        conn.content.contains("@_rh_rbuf_fill_log_tag = 0")
            && conn.content.contains("@_rh_rbuf_fill_log_tag_val = nil"),
        "expected distinct ivars for ConstTags :log and Runtime :log_tag:\n{}",
        conn.content
    );
    // Value-used chained setter returns AlphaLog, not 1.
    assert!(
        conn.content.contains("selected = (@_rh_rbuf_fill_active = true")
            && conn.content.contains("AlphaLog)"),
        "expected value-used chained setter to produce AlphaLog:\n{}",
        conn.content
    );
    // Tag 0 branch runs hook with nil instead of falling back to super(n).
    assert!(
        conn.content.contains("= nil) &&") && conn.content.contains(".mark(@_rh_rbuf_fill_log_tag_val)"),
        "expected tag-0 else branch to run hook with nil accessor:\n{}",
        conn.content
    );

    // 2. Reader-only attribute rejects chained setter.
    let (ro_diags, ro_emitted) = lower_and_emit_spinel(vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/ro_conn.rb",
            r#"
require "net/http"

module RoLog
  def self.mark; nil; end
end

module RoHook
  attr_reader :call_log

  private
  def rbuf_fill(...)
    result = super
    call_log&.mark
    result
  end
end

class RoConn < Net::HTTP
  private
  def connect
    super
    @socket.extend(RoHook).call_log = RoLog if @socket
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _c = RoConn.new(\"example.com\", 80)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ]);
    assert!(
        ro_diags.iter().any(|d| d.message.contains("Object#extend")),
        "expected reader-only module to reject chained setter: {ro_diags:?}"
    );
    let ro_conn = ro_emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("ro_conn.rb"))
        .expect("ro_conn.rb");
    assert!(!ro_conn.content.contains("def wire_receive"));

    // 3. Dispatch budget: many read ConstTags accessors exceed budget and decline cleanly.
    let (budget_diags, budget_emitted) = lower_and_emit_spinel(vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/budget_conn.rb",
            r#"
require "net/http"

module L1; def self.m; nil; end; end
module L2; def self.m; nil; end; end

module BudgetHook
  attr_accessor :a, :b, :c, :d

  private
  def rbuf_fill(...)
    result = super
    a&.m
    b&.m
    c&.m
    d&.m
    result
  end
end

class BudgetConn < Net::HTTP
  private
  def connect
    super
    if @use_ssl
      @socket.extend(BudgetHook).a = L1
      @socket.extend(BudgetHook).b = L1
      @socket.extend(BudgetHook).c = L1
      @socket.extend(BudgetHook).d = L1
    else
      @socket.extend(BudgetHook).a = L2
      @socket.extend(BudgetHook).b = L2
      @socket.extend(BudgetHook).c = L2
      @socket.extend(BudgetHook).d = L2
    end
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _c = BudgetConn.new(\"example.com\", 80)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ]);
    assert!(
        budget_diags.iter().any(|d| d.message.contains("Object#extend")),
        "expected dispatch over budget (3^4 = 81 > 16) to decline cleanly: {budget_diags:?}"
    );
    let budget_conn = budget_emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("budget_conn.rb"))
        .expect("budget_conn.rb");
    assert!(!budget_conn.content.contains("def wire_receive"));
}

#[test]
fn hook_not_returning_the_transport_read_is_rejected() {
    assert_hook_rejected("super\n    NilMark.mark\n    nil");
    assert_hook_rejected("got = super\n    got &&= NilMark.mark\n    got");
}

fn assert_hook_rejected(hook: &str) {
    let (diags, emitted) = lower_and_emit_spinel(vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/nil_hook.rb",
            &format!(
                r#"
require "net/http"

module NilMark
  def self.mark; nil; end
end

module NilHook
  private
  def rbuf_fill(...)
    {hook}
  end
end

class NilConn < Net::HTTP
  private
  def connect
    super
    @socket.extend(NilHook) if @socket
  end
end
"#
            ),
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    _c = NilConn.new(\"example.com\", 80)\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ]);
    assert!(
        diags.iter().any(|d| d.message.contains("Object#extend")),
        "expected a hook answering nil to stay unsupported: {diags:?}"
    );
    let conn = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("nil_conn.rb"))
        .expect("nil_conn.rb");
    assert!(!conn.content.contains("def wire_receive"), "{}", conn.content);
}
