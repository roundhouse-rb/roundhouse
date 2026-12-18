//! rails_pulse remote-mode package on the Spinel tree
//! (`runtime/gems/rails_pulse/`, registered by `src/gems/rails_pulse.rs`).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::project::BuildTarget;

const LOCK: &str = "\
GIT
  remote: https://github.com/virtual360-io/rails_pulse.git
  revision: 34355db0101dc1c94c82b09219d376e759dcfeb6
  branch: remote-mode
  specs:
    rails_pulse (0.5.1.pre.3)
      rails (>= 7.2.0, < 9.0.0)

PLATFORMS
  ruby

DEPENDENCIES
  rails_pulse!

BUNDLED WITH
   2.5.0
";

fn app(with_gem: bool) -> emit_and_run::Overlay {
    let overlay = emit_and_run::empty_app()
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n");
    if with_gem { overlay.write("Gemfile.lock", LOCK) } else { overlay }
}

#[test]
fn the_package_ships_when_the_lock_pins_rails_pulse() {
    let (emitted, errors) = app(true).emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let boot = std::fs::read_to_string(emitted.join("boot.rb")).unwrap();
    let hooks = boot.find("require_relative \"runtime/request_hooks\"\n").expect("the hooks load");
    let package = boot
        .find("require_relative \"runtime/gems/rails_pulse/rails_pulse\"\n")
        .expect("the package loads");
    assert!(hooks < package, "{boot}");
    assert!(emitted.join("runtime/gems/rails_pulse/rails_pulse.rb").is_file());
}

#[test]
fn without_rails_pulse_nothing_of_it_ships() {
    let (emitted, _) = app(false).emit(BuildTarget::Spinel);
    let boot = std::fs::read_to_string(emitted.join("boot.rb")).unwrap();
    assert!(!boot.contains("require_relative \"runtime/gems/rails_pulse"), "{boot}");
    assert!(!emitted.join("runtime/gems/rails_pulse").exists());
}

#[test]
fn a_gemfile_require_false_keeps_the_package_out() {
    let (emitted, _) = app(true)
        .write("Gemfile", "gem \"rails_pulse\", require: false\n")
        .emit(BuildTarget::Spinel);
    let boot = std::fs::read_to_string(emitted.join("boot.rb")).unwrap();
    assert!(!boot.contains("require_relative \"runtime/gems/rails_pulse"), "{boot}");
}

#[test]
fn rails_pulse_configure_block_is_carried_into_boot_initializers() {
    let (emitted, errors) = app(true)
        .write(
            "config/initializers/rails_pulse.rb",
            "RailsPulse.configure do |config|\n  config.enabled = false\n  config.ignored_routes = [\"/up\"]\nend\n",
        )
        .emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let initializers = std::fs::read_to_string(emitted.join("config/initializers.rb"))
        .expect("config/initializers.rb should exist");
    assert!(
        initializers.contains("RailsPulse.configure") && initializers.contains("config.enabled = false"),
        "expected RailsPulse.configure block in config/initializers.rb:\n{initializers}"
    );
    assert!(
        initializers.contains("config.ignored_routes"),
        "expected ignored_routes setting in config/initializers.rb:\n{initializers}"
    );
    let boot = std::fs::read_to_string(emitted.join("boot.rb")).unwrap();
    let pkg = boot.find("require_relative \"runtime/gems/rails_pulse/rails_pulse\"").expect("package load");
    let init = boot.find("config/initializers").expect("initializers load");
    assert!(pkg < init, "rails_pulse package must load before config/initializers.rb:\n{boot}");
}

#[test]
fn ruby_target_ships_rails_pulse_package_when_locked_and_skips_it_otherwise() {
    let (with_ref, errors) = app(true)
        .write(
            "config/initializers/rails_pulse.rb",
            "RailsPulse.configure do |config|\n  config.enabled = config.remote.enabled?\n  config.mount_dashboard = false\nend\n",
        )
        .write(
            "app/controllers/health_controller.rb",
            "class HealthController < ApplicationController\n  def show\n    RailsPulse::Remote.track(:deployment, action: \"record\") if RailsPulse::Remote.enabled?\n    render plain: RailsPulse.configuration.enabled.to_s\n  end\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw { get '/health', to: 'health#show' }\n")
        .emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let boot = std::fs::read_to_string(with_ref.join("boot.rb")).unwrap();
    let facades = std::fs::read_to_string(with_ref.join("runtime/gem_facades.rb")).unwrap();
    let gemfile = std::fs::read_to_string(with_ref.join("Gemfile")).unwrap();
    assert!(
        boot.contains("require_relative \"runtime/gems/rails_pulse/rails_pulse\"\n"),
        "expected ruby boot.rb to load the pure-Ruby rails_pulse package:\n{boot}"
    );
    assert!(with_ref.join("runtime/gems/rails_pulse/rails_pulse.rb").is_file());
    assert!(
        !facades.contains("\"rails_pulse\""),
        "expected ruby gem_facades.rb not to require the Rails Engine gem:\n{facades}"
    );
    assert!(
        !gemfile.contains("rails_pulse"),
        "expected ruby Gemfile not to declare the Rails Engine gem:\n{gemfile}"
    );
    // Actually boot the emitted Ruby tree and verify RailsPulse.configure + RailsPulse::Remote run cleanly,
    // and verify Nokogiri::VERSION, Puma.stats_hash, Concurrent::Semaphore, and Concurrent::IVar emit cleanly.
    let (emit_catalog, cat_errors) = app(true)
        .write(
            "app/models/catalog_probe.rb",
            "class CatalogProbe\n  def self.ver = Nokogiri::VERSION\n  def self.puma = Puma.stats_hash\n  def self.sem = Concurrent::Semaphore.new(2)\n  def self.ivar = Concurrent::IVar.new\nend\n",
        )
        .emit(BuildTarget::Ruby);
    assert!(cat_errors.is_empty(), "{}", cat_errors.join("\n"));
    let cat_rb = std::fs::read_to_string(emit_catalog.join("app/models/catalog_probe.rb")).unwrap();
    assert!(!cat_rb.contains("roundhouse:"), "unexpected unsupported stub:\n{cat_rb}");
    assert!(cat_rb.contains("Nokogiri::VERSION"), "{cat_rb}");
    assert!(cat_rb.contains("Puma.stats_hash"), "{cat_rb}");
    assert!(cat_rb.contains("Concurrent::Semaphore.new(2)"), "{cat_rb}");
    assert!(cat_rb.contains("Concurrent::IVar.new"), "{cat_rb}");

    let run = app(true)
        .write(
            "config/initializers/rails_pulse.rb",
            "RailsPulse.configure do |config|\n  config.enabled = config.remote.enabled?\n  config.mount_dashboard = false\nend\n",
        )
        .write(
            "app/models/pulse_probe.rb",
            "class PulseProbe\n  def self.check\n    [RailsPulse.configuration.enabled, RailsPulse::Remote.enabled?, RailsPulse::Remote.track(:deployment, action: \"record\")]\n  end\nend\n",
        )
        .run_ruby(
            "res = PulseProbe.check\nraise \"bad: #{res.inspect}\" unless res == [false, false, nil]\nputs \"ruby_rails_pulse passed\"\n",
        );
    run.assert_passes();
    assert!(run.stdout.contains("ruby_rails_pulse passed"), "{}", run.stdout);

    let (without_ref, errors) = app(false).emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let boot_unused = std::fs::read_to_string(without_ref.join("boot.rb")).unwrap();
    assert!(
        !boot_unused.contains("runtime/gems/rails_pulse"),
        "expected unused app not to require rails_pulse:\n{boot_unused}"
    );
}

#[test]
fn sql_redactor_redacts_double_quoted_values_and_sender_splits_oversized_batches() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
module Rails
  def self.env
    "test"
  end
end
module RequestHooks
  class Hook; end
  def self.register(*); end
end
require_relative "runtime/gems/rails_pulse/rails_pulse"

# 1. ActiveRecord double-quoted identifiers stay preserved; SQLite DQS values are redacted.
cases = [
  [
    'SELECT "users".* FROM "users" WHERE "users"."email" = \'alice@example.com\' LIMIT 1',
    'SELECT "users".* FROM "users" WHERE "users"."email" = ? LIMIT ?',
  ],
  [
    'SELECT * FROM users WHERE email = "secret"',
    'SELECT * FROM users WHERE email = ?',
  ],
  [
    'SELECT * FROM "users" WHERE "users"."email" = "alice@example.com"',
    'SELECT * FROM "users" WHERE "users"."email" = ?',
  ],
  [
    'SELECT * FROM "users" WHERE "email" = "secret" AND "age" > 18',
    'SELECT * FROM "users" WHERE "email" = ? AND "age" > ?',
  ],
  [
    'INSERT INTO "users" ("email", "name") VALUES ("alice", "bob")',
    'INSERT INTO "users" ("email", "name") VALUES (?, ?)',
  ],
  [
    'INSERT INTO "main"."users" ("email") VALUES ("alice")',
    'INSERT INTO "main"."users" ("email") VALUES (?)',
  ],
  [
    'UPDATE "users" SET "email" = "alice@example.com", "name" = "Alice" WHERE "id" = 1',
    'UPDATE "users" SET "email" = ?, "name" = ? WHERE "id" = ?',
  ],
  [
    'SELECT * FROM "users" WHERE "role" IN ("admin", "staff")',
    'SELECT * FROM "users" WHERE "role" IN (?, ?)',
  ],
  [
    'SELECT "secret_val" FROM "users"',
    'SELECT ? FROM "users"',
  ],
  [
    'SELECT * FROM "posts" INNER JOIN "users" ON "users"."id" = "posts"."user_id" ORDER BY "posts"."created_at" DESC',
    'SELECT * FROM "posts" INNER JOIN "users" ON "users"."id" = "posts"."user_id" ORDER BY "posts"."created_at" DESC',
  ],
  [
    'SELECT * FROM "users" WHERE "score" = 12_345 AND "ratio" = 1_2.3_4e+5_6 AND "mask" = 0x1a_2b',
    'SELECT * FROM "users" WHERE "score" = ? AND "ratio" = ? AND "mask" = ?',
  ],
]
cases.each do |input, expected|
  got = RailsPulse::SqlRedactor.redact(input)
  raise "redact mismatch for #{input.inspect}:\n  got:      #{got.inspect}\n  expected: #{expected.inspect}" unless got == expected
end

# 2. Collector body limit constant and Sender batch splitting + single-item oversize isolation.
raise "expected 8 MiB limit" unless RailsPulse::Remote::MAX_INFLATED_BATCH_BYTES == 8 * 1024 * 1024

RailsPulse.configure do |c|
  c.enabled = true
  c.remote.url = "https://pulse.example.com"
  c.remote.token = "tok-test"
end

require "json"
sent_envelopes = []
fake_client = Object.new
fake_client.define_singleton_method(:post) do |gz_body|
  inflated = Zlib.gunzip(gz_body)
  sent_envelopes << inflated
  RailsPulse::Remote::PostResult.new(202, "", 0.0, "")
end

limit = 700
sender = RailsPulse::Remote::Sender.new(limit)
sender.instance_variable_set(:@client, fake_client)

small1 = "{\"type\":\"request\",\"id\":1,\"pad\":\"#{"a" * 180}\"}"
small2 = "{\"type\":\"request\",\"id\":2,\"pad\":\"#{"b" * 180}\"}"
small3 = "{\"type\":\"request\",\"id\":3,\"pad\":\"#{"c" * 180}\"}"
huge   = "{\"type\":\"request\",\"id\":99,\"pad\":\"#{"x" * 700}\"}"

accepted = sender.deliver([small1, huge, small2, small3])
raise "expected 2 split batches accepted, got #{accepted} (#{sent_envelopes.length} sent)" unless accepted == 2 && sent_envelopes.length == 2
sent_envelopes.each_with_index do |raw, idx|
  raise "batch #{idx} exceeded limit: #{raw.bytesize} > #{limit}" if raw.bytesize > limit
end
parsed_ids = sent_envelopes.flat_map { |raw| JSON.parse(raw)["items"].map { |it| it["id"] } }
raise "expected neighboring items [1, 2, 3] delivered intact, got #{parsed_ids.inspect}" unless parsed_ids == [1, 2, 3]
since, total = sender.take_dropped_sample
raise "expected exactly 1 dropped oversized item, got since=#{since} total=#{total}" unless since == 1 && total == 1

# 3. Disabling collection stops delivery while preserving pending items across re-enable.
sent_envelopes.clear
RailsPulse.configuration.enabled = false
raise "expected 0 accepted while disabled" unless sender.deliver([small1]) == 0
raise "expected no HTTP sends while disabled" unless sent_envelopes.empty?
writer = RailsPulse::Remote::Writer.new
writer.instance_variable_set(:@sender, sender)
writer.instance_variable_get(:@queue).push(small2)
raise "expected flush! to return 0 while disabled" unless writer.flush! == 0
raise "expected queue preserved while disabled" unless writer.instance_variable_get(:@queue).length == 1
RailsPulse.configuration.enabled = true
raise "expected flush! to drain and deliver once re-enabled" unless writer.flush! == 1
resumed_ids = sent_envelopes.flat_map { |raw| JSON.parse(raw)["items"].map { |it| it["id"] } }
raise "expected both pending and queued items delivered on re-enable, got #{resumed_ids.inspect}" unless resumed_ids == [1, 2]

# 4. Failed Thread.new clears @running so a later enqueue can start the writer.
writer2 = RailsPulse::Remote::Writer.new
orig_thread_new = Thread.method(:new)
Thread.define_singleton_method(:new) { |*| raise ThreadError, "cannot create thread" }
begin
  enq_res = writer2.enqueue(small1)
  raise "expected enqueue to return false when Thread.new fails" unless enq_res == false
  raise "expected @running reset to false after failed start" if writer2.instance_variable_get(:@running)
ensure
  Thread.define_singleton_method(:new, orig_thread_new)
end

# 5. Subscribers rollback on partial failure and record render_collection.action_view.
require_relative "runtime/ruby/active_support_notifications"
sub_calls = 0
orig_mono = ActiveSupport::Notifications.method(:monotonic_subscribe)
ActiveSupport::Notifications.define_singleton_method(:monotonic_subscribe) do |pattern, &blk|
  sub_calls += 1
  raise "boom" if sub_calls == 3
  orig_mono.call(pattern, &blk)
end
begin
  raised = false
  begin
    RailsPulse::Subscribers.ensure_subscribed!
  rescue RuntimeError
    raised = true
  end
  raise "expected ensure_subscribed! to propagate subscribe failure" unless raised
  raise "expected @subscribed to stay false after failure" if RailsPulse::Subscribers.instance_variable_get(:@subscribed)
  raise "expected partial subscriptions rolled back" unless ActiveSupport::Notifications::SUBSCRIBERS.empty?
ensure
  ActiveSupport::Notifications.define_singleton_method(:monotonic_subscribe, orig_mono)
end

RailsPulse::Subscribers.ensure_subscribed!
raise "expected @subscribed to be true after full registration" unless RailsPulse::Subscribers.instance_variable_get(:@subscribed)
ctx = RailsPulse::RequestContext.new(Process.clock_gettime(Process::CLOCK_MONOTONIC), Time.now.to_f)
Thread.current[:rails_pulse_ctx] = ctx
begin
  ActiveSupport::Notifications.publish("render_collection.action_view", 1.0, 1.05, { identifier: "posts/_post.html.erb", count: 3 })
ensure
  Thread.current[:rails_pulse_ctx] = nil
end
col_op = ctx.operations.find { |op| op.operation_type == "collection" }
raise "expected collection operation to be recorded" if col_op.nil? || col_op.label != "posts/_post.html.erb"

# 6. RequestHook exports ctx.request_uuid rather than duplicating client X-Request-Id.
captured_items = []
orig_enqueue = RailsPulse::Remote.writer.method(:enqueue)
RailsPulse::Remote.writer.define_singleton_method(:enqueue) { |item| captured_items << item; true }
begin
  req = Struct.new(:verb, :path).new("GET", "/items")
  res = Struct.new(:status, :headers, :body, :file_path, :upgrading_ws).new(200, { "X-Request-Id" => "shared-client-id" }, "ok", "", false)
  hook = RailsPulse::RequestHook.new
  hook.request_begin(req, res)
  hook.request_end(req, res)
  hook.request_begin(req, res)
  hook.request_end(req, res)
  uuids = captured_items.map { |it| JSON.parse(it)["request_uuid"] }
  raise "expected unique request_uuids distinct from shared X-Request-Id, got #{uuids.inspect}" unless uuids.length == 2 && uuids[0] != uuids[1] && !uuids.include?("shared-client-id")
ensure
  RailsPulse::Remote.writer.define_singleton_method(:enqueue, orig_enqueue)
end

# 7. Remote::Client#post unbrackets IPv6 collector hosts before calling Net::HTTP.new.
RailsPulse.configuration.remote.url = "http://[::1]:3000"
seen_host = nil
orig_http_new = Net::HTTP.method(:new)
Net::HTTP.define_singleton_method(:new) do |h, p|
  seen_host = [h, p]
  raise "stop-before-connect"
end
begin
  RailsPulse::Remote::Client.new.post("gz")
ensure
  Net::HTTP.define_singleton_method(:new, orig_http_new)
end
raise "expected unbracketed ::1 host for IPv6 collector, got #{seen_host.inspect}" unless seen_host == ["::1", 3000]

puts "ALL OK"
"##;
    let out = std::process::Command::new("ruby")
        .arg("-e")
        .arg(script)
        .current_dir(root)
        .output()
        .expect("ruby is on PATH");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("ALL OK"),
        "rails_pulse redactor/batch test failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
