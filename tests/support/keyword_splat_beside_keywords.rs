//! A call that passes explicit keywords and a `**hash` keeps passing keywords in a body that starts a model query. The shared
//! keyword lowering makes `k: v, **opts` the positional `{ k: v }.merge(opts)` and marks that argument, so the Ruby
//! emitter writes the `**` back for a callee it cannot resolve (here a receiver the app's RBS declares untyped). The
//! Ruby family's scope lowering rewrites every library-class body that starts a model query, and it rebuilt the merge
//! without the mark: `create(id, { command: … }.merge(opts))`, which Ruby rejects with "wrong number of arguments
//! (given 2, expected 1; required keywords: command, cwd)". A model's own `create!(name:, **attributes)` is the
//! same argument and takes its attributes as one Hash, as ActiveRecord's does. The expected lines are CRuby's answers.

pub fn overlay() -> super::emit_and_run::Overlay {
    super::emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/run.rb", r##"class Run < ApplicationRecord
  scope :named, -> { where.not(name: nil) }

  class << self
    def record!(name:, **attributes)
      return nil if where(name: name).exists?

      create!(name:, **attributes)
    end
  end
end
"##)
        .write("app/models/host.rb", r##"module Host
  def self.client
    @client ||= Client.new
  end
end
"##)
        .write("app/models/host/client.rb", r##"module Host
  class Client
    def ptys = @ptys ||= Ptys.new(self)

    class Ptys
      def initialize(client)
        @client = client
      end

      def create(session_id, command:, cwd:, env: {}, rows: 24, launch_key: nil, account_home: nil)
        "#{session_id} #{command} #{cwd} #{env.inspect} #{rows} #{launch_key.inspect} #{account_home.inspect}"
      end
    end
  end
end
"##)
        .write("sig/host.rbs", r##"module Host
  def self.client: () -> ::Host::Client

  class Client
    def ptys: () -> untyped
  end
end
"##)
        .write("app/models/launcher.rb", r##"class Launcher
  class << self
    def spawn(run, home)
      return "gone" unless Run.where(id: run.id).exists?

      account_options = home ? { account_home: home } : {}
      Host.client.ptys.create(run.id, command: "sh", cwd: run.name, launch_key: "k#{run.id}", **account_options)
    end

    def override(run, extra)
      return "gone" unless Run.where(id: run.id).exists?

      Host.client.ptys.create(run.id, command: "sh", cwd: run.name, **extra)
    rescue ArgumentError => e
      e.message
    end
  end
end
"##)
        .write("app/models/keyword_splat_beside_keywords_probe.rb", r##"module KeywordSplatBesideKeywordsProbe
  def self.run
    run = Run.create!(name: "/w")
    puts Launcher.spawn(run, nil)
    puts Launcher.spawn(run, "/home/a")
    puts Launcher.override(run, { command: "zsh", rows: 40 })
    puts Launcher.override(run, { zz: 1 })
    recorded = Run.record!(name: "/r", cwd: "/c")
    puts "#{recorded.name} #{recorded.cwd}"
    puts Run.record!(name: "/r").inspect
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "runs", force: :cascade do |t|
    t.string "name"
    t.string "cwd"
  end
end
"##)
}

pub const SCRIPT: &str = "KeywordSplatBesideKeywordsProbe.run\n";

pub const EXPECTED: &str = r#"1 sh /w {} 24 "k1" nil
1 sh /w {} 24 "k1" "/home/a"
1 zsh /w {} 40 nil nil
unknown keyword: :zz
/r /c
nil
"#;
