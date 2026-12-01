//! activerecord-typedstore 1.6's `typed_store :col do |s| … end`, read and written as the gem does: a created record
//! stores every declared default but a nil one, a write casts through the declared type and stores the YAML the gem
//! dumps, and a NULL column reads the defaults and saves them. The expected values are the gem's, from Rails 8.1.4.
//!
//! Shared by `emit_and_run` (ruby) and `typed_store_rails_spinel` (the Spinel lane).

use super::emit_and_run;

pub const SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "users", force: :cascade do |t|
    t.text "settings"
    t.string "name"
  end
end
"#;

pub const APPLICATION_RECORD: &str = "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

pub const USER: &str = r#"class User < ApplicationRecord
  typed_store :settings do |s|
    s.string :prefers_color_scheme, default: "system"
    s.boolean :email_notifications, default: false
    s.boolean :inbox_mentions, default: true
    s.string :totp_secret
    s.integer :avatar_source
  end
end
"#;

pub const QUOTA: &str = r#"class Quota < ApplicationRecord
  self.table_name = "users"
  typed_store :settings do |s|
    s.integer :quota, default: "3"
    s.integer :level
  end
end
"#;

pub const EMPTY: &str = r#"class Empty < ApplicationRecord
  self.table_name = "users"
  typed_store :settings do |s|
    s.string :x
  end
end
"#;

pub const SCRIPT: &str = r#"def raw(id)
  ActiveRecord::Base.connection.select_value("select settings from users where id = #{id}")
end
got = []
u = User.create!(name: "a")
got << raw(u.id)
got << [u.prefers_color_scheme, u.email_notifications, u.inbox_mentions, u.totp_secret, u.avatar_source]
u.update!(totp_secret: "x", avatar_source: "3", email_notifications: "1")
got << raw(u.id)
v = User.find(u.id)
got << [v.totp_secret, v.avatar_source, v.email_notifications]
ActiveRecord::Base.connection.execute("insert into users (name, settings) values ('old', NULL)")
o = User.find_by(name: "old")
got << [o.prefers_color_scheme, o.inbox_mentions]
o.save!
got << raw(o.id)
u.update!(totp_secret: nil)
got << raw(u.id)
ActiveRecord::Base.connection.execute("insert into users (name, settings) values ('mixed', '---\nextra: 1\navatar_source: 5\nprefers_color_scheme: dark\n')")
m = User.find_by(name: "mixed")
got << [m.avatar_source, m.prefers_color_scheme]
m.update!(email_notifications: true)
got << raw(m.id)
q = Quota.create!(name: "q")
got << [raw(q.id), q.quota]
q.update!(level: [])
got << [q.level, raw(q.id)]
ActiveRecord::Base.connection.execute("insert into users (name, settings) values ('e', '--- {}\n')")
e = Empty.find_by(name: "e")
e.update!(name: "e2")
got << raw(e.id)
n = Empty.create!(name: "n")
got << raw(n.id)
ActiveRecord::Base.connection.execute("insert into users (name, settings) values ('s', '---\navatar_source: \"5\"\n')")
s5 = User.find_by(name: "s")
got << s5.avatar_source
s5.update!(name: "s2")
got << raw(s5.id)
"#;

pub const WANT: &str = r#"["---\nprefers_color_scheme: system\nemail_notifications: false\ninbox_mentions: true\n", ["system", false, true, nil, nil], "---\nprefers_color_scheme: system\nemail_notifications: true\ninbox_mentions: true\ntotp_secret: x\navatar_source: 3\n", ["x", 3, true], ["system", true], "---\nprefers_color_scheme: system\nemail_notifications: false\ninbox_mentions: true\n", "---\nprefers_color_scheme: system\nemail_notifications: true\ninbox_mentions: true\ntotp_secret:\navatar_source: 3\n", [5, "dark"], "---\nprefers_color_scheme: dark\nemail_notifications: true\ninbox_mentions: true\nextra: 1\navatar_source: 5\n", ["---\nquota: 3\n", 3], [nil, "---\nquota: 3\nlevel:\n"], "--- {}\n", nil, 5, "---\nprefers_color_scheme: system\nemail_notifications: false\ninbox_mentions: true\navatar_source: 5\n"]"#;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("db/schema.rb", SCHEMA)
        .write("app/models/user.rb", USER)
        .write("app/models/quota.rb", QUOTA)
        .write("app/models/empty.rb", EMPTY)
}
