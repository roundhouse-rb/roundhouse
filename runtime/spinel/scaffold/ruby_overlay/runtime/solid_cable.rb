# frozen_string_literal: true
# Broadcasts between processes through SQLite, as solid_cable sends them,
# for an app whose config/cable.yml names `adapter: solid_cable` for
# production (`ingest::cable_yml::parse_solid`). Without it, a broadcast
# made in one Puma worker reaches only the sockets of that worker: Cable's
# Registry (cable.rb) knows no other.
#
# The database is the one solid_cable writes: config/cable.yml's
# `connects_to: { database: { writing: <name> } }` names a configuration of
# config/database.yml's production section (the primary without it), and
# the file that configuration names is written into `database_file` below
# when the tree is emitted (`project::apply_solid_cable`). The table is
# solid_cable's own `solid_cable_messages`, created as db/cable_schema.rb
# creates it, so a Rails process and this one can share the file.
#
# Publish: one INSERT per broadcast, with the columns solid_cable 4.1's
# `SolidCable::Message.broadcast` writes: the channel (Action Cable's
# prefix in front when cable.yml gives one), the payload as Action Cable
# encodes it, `created_at` in UTC and `channel_hash` as
# `SolidCable::Message.channel_hash_for` computes it. Each write trims old
# messages with solid_cable's odds (`SolidCable::Trimming`): rows older
# than `message_retention`, `trim_batch_size` at a time.
#
# Subscribe: each serving process starts one poller when its first socket
# connects (`ensure_subscriber`, from `Cable.upgrade`; per pid, so a forked
# worker starts its own). It reads the last id before returning, as
# solid_cable's Listener reads `maximum(:id)` when a channel is added, so
# nothing published after a confirmed subscribe is missed; then every
# `polling_interval` it hands the newer rows to this process's sockets
# (`Cable.deliver_json`). The process that published a message gets it
# back that way too, as with solid_cable.
#
# Off production, and on a tree whose cable.yml names another adapter,
# `enabled?` is false and broadcasts stay in the process that made them,
# as Rails' `async` adapter keeps them.
require "digest"
require "fileutils"

module CableSolid
  # >>> generated: solid-cable
  def self.configured?
    false
  end

  def self.database_file
    ""
  end

  def self.polling_interval
    0.1
  end

  def self.message_retention
    86400.0
  end

  def self.trim_batch_size
    100
  end

  def self.autotrim?
    true
  end

  def self.channel_prefix
    ""
  end
  # <<< generated: solid-cable

  # solid_cable's `TRIM_MULTIPLIER`: each write deletes twice as many rows
  # as it adds, while there are old rows to delete.
  TRIM_MULTIPLIER = 2
  BUSY_TIMEOUT_MS = 5000
  WRITER = []
  WRITER_PID = [0]
  LOCK = Mutex.new
  SUB_LOCK = Mutex.new
  SUBSCRIBER_PID = [0]

  # The table and indexes db/cable_schema.rb creates on SQLite.
  SCHEMA = [
    "CREATE TABLE IF NOT EXISTS \"solid_cable_messages\" (\"id\" integer PRIMARY KEY AUTOINCREMENT NOT NULL, " \
      "\"channel\" blob(1024) NOT NULL, \"payload\" blob(536870912) NOT NULL, \"created_at\" datetime(6) NOT NULL, " \
      "\"channel_hash\" integer(8) NOT NULL)",
    "CREATE INDEX IF NOT EXISTS \"index_solid_cable_messages_on_channel\" ON \"solid_cable_messages\" (\"channel\")",
    "CREATE INDEX IF NOT EXISTS \"index_solid_cable_messages_on_channel_hash\" ON \"solid_cable_messages\" (\"channel_hash\")",
    "CREATE INDEX IF NOT EXISTS \"index_solid_cable_messages_on_created_at\" ON \"solid_cable_messages\" (\"created_at\")",
  ].freeze

  def self.environment
    env = ENV["RAILS_ENV"].to_s
    env.empty? ? "development" : env
  end

  # config/cable.yml's production section is the one read: the other
  # environments keep Rails' `async` and `test` adapters.
  def self.enabled?
    configured? && environment == "production"
  end

  # Action Cable's `channel_with_prefix`.
  def self.channel(stream)
    prefix = channel_prefix
    name = stream.to_s
    prefix.empty? ? name : prefix + ":" + name
  end

  # The stream a stored channel names, past the prefix; nil for another
  # app's channel in a shared file.
  def self.stream_of(channel)
    prefix = channel_prefix
    return channel if prefix.empty?
    channel.start_with?(prefix + ":") ? channel[(prefix.length + 1)..] : nil
  end

  # `SolidCable::Message.channel_hash_for`: signed, since SQLite has no
  # unsigned integer.
  def self.channel_hash(channel)
    Digest::SHA256.digest(channel).unpack1("q>")
  end

  def self.timestamp(time)
    time.utc.strftime("%Y-%m-%d %H:%M:%S.%6N")
  end

  # A connection to the cable database, with solid_cable's table. Loaded
  # here, not at require: the tree's Db shim loads the same gem.
  def self.open
    require "sqlite3"
    path = database_file
    dir = File.dirname(path)
    FileUtils.mkdir_p(dir) unless dir.empty? || File.directory?(dir)
    db = SQLite3::Database.new(path)
    begin
      db.busy_timeout = BUSY_TIMEOUT_MS
      db.execute("PRAGMA journal_mode = WAL")
      SCHEMA.each { |statement| db.execute(statement) }
      db
    rescue StandardError
      begin
        db.close unless db.closed?
      rescue StandardError
        nil
      end
      raise
    end
  end

  # This process's writer, opened at its first publish (per pid: a forked
  # worker opens its own). Under LOCK.
  def self.writer
    pid = Process.pid
    if WRITER_PID[0] != pid
      WRITER.clear
      WRITER_PID[0] = pid
    end
    WRITER.push(open) if WRITER.empty?
    WRITER[0]
  end

  def self.publish(stream, message_json)
    name = channel(stream)
    LOCK.synchronize do
      db = writer
      db.execute(
        "INSERT INTO \"solid_cable_messages\" (\"created_at\", \"channel\", \"payload\", \"channel_hash\") VALUES (?, ?, ?, ?)",
        [timestamp(Time.now), SQLite3::Blob.new(name), SQLite3::Blob.new(message_json), channel_hash(name)]
      )
      inserted_id = db.last_insert_row_id
      if autotrim?
        begin
          trim(db, 1, inserted_id)
        rescue StandardError => e
          $stderr.puts("solid_cable trim failed: #{e.class}: #{e.message}")
        end
      end
    end
    nil
  end

  # `SolidCable::Trimming#trim_batches` and `TrimJob#perform`, inline.
  def self.trim(db, count, exclude_from_id = nil)
    return nil unless message_retention > 0
    per_write = (1 / trim_batch_size.to_f) * TRIM_MULTIPLIER
    batches = (count * per_write).floor
    batches += 1 if rand < count * per_write - batches
    return nil if batches == 0
    cutoff = timestamp(Time.now - message_retention)
    batches.times do
      if exclude_from_id
        db.execute(
          "DELETE FROM \"solid_cable_messages\" WHERE \"id\" IN (SELECT \"id\" FROM \"solid_cable_messages\" " \
            "WHERE \"created_at\" < ? AND \"id\" < ? ORDER BY \"id\" LIMIT ?)",
          [cutoff, exclude_from_id, trim_batch_size]
        )
      else
        db.execute(
          "DELETE FROM \"solid_cable_messages\" WHERE \"id\" IN (SELECT \"id\" FROM \"solid_cable_messages\" " \
            "WHERE \"created_at\" < ? ORDER BY \"id\" LIMIT ?)",
          [cutoff, trim_batch_size]
        )
      end
    end
    nil
  end

  # This process's poller, started once per pid. Opening the cable DB and
  # reading the initial `MAX(id)` happen inside `SUB_LOCK` so concurrent
  # upgrades wait until the cursor is established and never miss a broadcast,
  # and `SUBSCRIBER_PID` is recorded only after startup succeeds so a transient
  # failure remains retryable.
  def self.ensure_subscriber
    return nil unless enabled?
    pid = Process.pid
    SUB_LOCK.synchronize do
      return nil if SUBSCRIBER_PID[0] == pid
      db = nil
      begin
        db = open
        last_id = db.get_first_value("SELECT MAX(\"id\") FROM \"solid_cable_messages\"").to_i
        Thread.new { CableSolid.poll_loop(db, last_id) }
        SUBSCRIBER_PID[0] = pid
      rescue StandardError
        db.close if db && !db.closed? rescue nil
        raise
      end
    end
    nil
  end

  def self.poll_loop(db, last_id)
    while true
      begin
        last_id = poll(db, last_id)
      rescue StandardError => e
        $stderr.print "[cable solid_cable] polling failed: " + e.message + "\n"
      end
      sleep polling_interval
    end
  end

  # The rows after `last_id`, in order, each to this process's sockets.
  # Answers the last id read. A delivery that raises loses that message
  # only.
  def self.poll(db, last_id)
    db.execute(
      "SELECT \"id\", \"channel\", \"payload\" FROM \"solid_cable_messages\" WHERE \"id\" > ? ORDER BY \"id\"",
      [last_id]
    ).each do |id, channel, payload|
      last_id = id
      begin
        raw_channel = channel.to_s.dup
        raw_channel.force_encoding(Encoding::UTF_8)
        next unless raw_channel.valid_encoding?
        stream = stream_of(raw_channel)
        next if stream.nil?
        raw_payload = payload.to_s.dup
        raw_payload.force_encoding(Encoding::UTF_8)
        Cable.deliver_json(stream, raw_payload)
      rescue StandardError => e
        $stderr.print "[cable solid_cable] delivery failed: " + e.message + "\n"
      end
    end
    last_id
  end

  # `Broadcasts.set_transport`'s side: the String or Hash Cable::Registry
  # would take, encoded as Action Cable encodes it.
  class Transport
    def broadcast(stream, message)
      CableSolid.publish(stream, JsonBuilder.escape_html_entities(JSON.generate(message)))
    end
  end
end
