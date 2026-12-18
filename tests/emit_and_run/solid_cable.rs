//! config/cable.yml's `adapter: solid_cable` on the Ruby target, for an
//! app whose production config/database.yml has several SQLite databases
//! (Rails 8's default: `primary`, `cache`, `queue` and `cable`, as the
//! real-blog fixture and the aboard have them). The tree serves from the
//! primary and sends every broadcast through the cable database, as
//! solid_cable does, so a broadcast made in one Puma worker reaches the
//! sockets of another (`runtime/solid_cable.rb`).

use roundhouse::build_target::BuildTarget;

use super::emit_and_run;

/// One process subscribes, as a serving worker does when its first socket
/// connects; another (the script) broadcasts. The subscriber must be
/// handed both messages, from the cable file, and the primary must not
/// have the cable's table.
const CROSS_PROCESS: &str = r##"
require "sqlite3"
require "digest"
raise "primary: #{Main.default_db_path}" unless Main.default_db_path == "storage/production.sqlite3"
raise "solid_cable is not configured" unless CableSolid.enabled?
raise "cable file: #{CableSolid.database_file}" unless CableSolid.database_file == "storage/production_cable.sqlite3"
raise "polling_interval: #{CableSolid.polling_interval}" unless CableSolid.polling_interval == 0.1
raise "message_retention: #{CableSolid.message_retention}" unless CableSolid.message_retention == 86400.0
# config/cable.yml's other environments keep Rails' adapters: off production, broadcasts stay in the process.
ENV["RAILS_ENV"] = "development"
raise "solid_cable outside production" if CableSolid.enabled?
ENV["RAILS_ENV"] = "production"

module Cable; end unless defined?(Cable)
ready_r, ready_w = IO.pipe
got_r, got_w = IO.pipe
child = fork do
  ready_r.close
  got_r.close
  Cable.define_singleton_method(:deliver_json) { |stream, json| got_w.puts("#{stream} #{json}"); got_w.flush }
  CableSolid.ensure_subscriber
  ready_w.puts "ready"
  ready_w.flush
  sleep 30
end
ready_w.close
got_w.close
raise "the subscriber did not start" unless ready_r.gets == "ready\n"

Broadcasts.set_transport(CableSolid::Transport.new)
ActionCable.server.broadcast(:room_1, { "body" => "<b>hi</b>" })
Broadcasts::TRANSPORTS[0].broadcast("articles", "<turbo-stream action=\"append\"></turbo-stream>")

lines = []
deadline = Time.now + 10
while lines.length < 2 && Time.now < deadline
  ready = IO.select([got_r], nil, nil, 0.5)
  lines << got_r.gets.chomp if ready
end
Process.kill("KILL", child)
Process.wait(child)
# The payload as Action Cable encodes it: ActiveSupport::JSON escapes `<` and `>`.
want = [
  'room_1 {"body":"\u003cb\u003ehi\u003c/b\u003e"}',
  'articles "\u003cturbo-stream action=\"append\"\u003e\u003c/turbo-stream\u003e"',
]
raise "the other process got #{lines.inspect}, not #{want.inspect}" unless lines == want

cable = SQLite3::Database.new("storage/production_cable.sqlite3")
rows = cable.execute("SELECT channel, channel_hash FROM solid_cable_messages ORDER BY id")
# SolidCable::Message.channel_hash_for("room_1"): Digest::SHA256.digest(channel).unpack1("q>").
raise "rows: #{rows.inspect}" unless rows.map { |c, h| [c.to_s, h] } == [["room_1", 2954631055270604662], ["articles", Digest::SHA256.digest("articles").unpack1("q>")]]
primary = SQLite3::Database.new("storage/production.sqlite3")
tables = primary.execute("SELECT name FROM sqlite_master WHERE name = 'solid_cable_messages'")
raise "the primary has solid_cable's table" unless tables.empty?
puts "solid_cable crossed processes"
"##;

#[test]
fn solid_cable_carries_broadcasts_between_processes_through_the_cable_database() {
    let run = emit_and_run::real_blog().run_ruby_env(CROSS_PROCESS, &[("RAILS_ENV", "production"), ("BLOG_DB", "")]);
    run.assert_passes();
    assert!(run.stdout.contains("solid_cable crossed processes"), "{}", run.stdout);
}

/// The tree writes the cable database's file, which config/database.yml
/// names for production under the configuration `connects_to` writes to.
#[test]
fn the_ruby_tree_names_the_cable_database() {
    let (tree, errors) = emit_and_run::real_blog().emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let solid = std::fs::read_to_string(tree.join("runtime/solid_cable.rb")).unwrap();
    assert!(solid.contains("  def self.configured?\n    true\n  end\n"), "{solid}");
    assert!(solid.contains("  def self.database_file\n    \"storage/production_cable.sqlite3\"\n  end\n"), "{solid}");
    let config_ru = std::fs::read_to_string(tree.join("config.ru")).unwrap();
    assert!(config_ru.contains("CableSolid::Transport.new"), "{config_ru}");
}

/// A cable.yml whose solid_cable writes to a configuration database.yml
/// does not name keeps the façade: broadcasts stay in the process.
#[test]
fn an_unnamed_cable_database_keeps_broadcasts_in_process() {
    let (tree, _errors) = emit_and_run::real_blog()
        .edit("config/cable.yml", "      writing: cable\n", "      writing: elsewhere\n")
        .emit(BuildTarget::Ruby);
    let solid = std::fs::read_to_string(tree.join("runtime/solid_cable.rb")).unwrap();
    assert!(solid.contains("  def self.configured?\n    false\n  end\n"), "{solid}");
}

#[test]
fn solid_cable_closes_db_on_setup_error_and_ignores_post_commit_trim_error() {
    let script = r##"
require "sqlite3"
raise "solid_cable is not configured" unless CableSolid.enabled?

# #1: If setup fails inside CableSolid.open, the opened connection is closed before re-raising.
opened_db = nil
orig_new = SQLite3::Database.method(:new)
SQLite3::Database.define_singleton_method(:new) do |*args, **kwargs|
  db = orig_new.call(*args, **kwargs)
  opened_db = db
  db.define_singleton_method(:execute) { |*_a| raise SQLite3::BusyException, "simulated setup failure" }
  db
end
raised = nil
begin
  CableSolid.open
rescue SQLite3::BusyException => e
  raised = e
ensure
  SQLite3::Database.define_singleton_method(:new, orig_new)
end
raise "expected original setup error" unless raised && raised.message == "simulated setup failure"
raise "opened connection leaked after setup error" unless opened_db && opened_db.closed?

# #2: If trim raises after INSERT commits, publish succeeds without raising and preserves the row.
orig_trim = CableSolid.method(:trim)
CableSolid.define_singleton_method(:trim) { |*_a| raise SQLite3::BusyException, "simulated trim failure" }
begin
  CableSolid.publish("articles", '{"ok":true}')
ensure
  CableSolid.define_singleton_method(:trim, orig_trim)
end
cable = SQLite3::Database.new(CableSolid.database_file)
rows = cable.execute("SELECT channel, payload FROM solid_cable_messages")
raise "committed row missing after trim failure: #{rows.inspect}" unless rows.length == 1 && rows[0][0].to_s == "articles"
cable.close

puts "CLEANUP_OK"
"##;
    let run = emit_and_run::real_blog().run_ruby_env(script, &[("RAILS_ENV", "production"), ("BLOG_DB", "")]);
    run.assert_passes();
    assert!(run.stdout.contains("CLEANUP_OK"), "{}", run.stdout);
}
