//! `SQLite3::Database#execute_batch`, `#transaction` and Float binds,
//! as a schema-owning app (a search index kept in SQLite) calls them.
//! Shared by the interpreted lane (CRuby overlay, the sqlite3 gem
//! itself: `tests/emit_and_run/sqlite3_batch_transaction.rs`) and the
//! native one (spinel, `runtime/spinel/sqlite3_database.rb`:
//! `tests/spinel_toolchain/sqlite3_batch_transaction.rs`); both run the
//! same source and print the gem's lines.

use super::emit_and_run::{real_blog, Overlay};

pub const PATH: &str = "app/models/sqlite_batch_probe.rb";

pub const SOURCE: &str = r##"require "fileutils"

class SqliteBatchProbe
  DIR = "tmp/sqlite_batch_probe"

  def self.path
    FileUtils.rm_rf(DIR)
    FileUtils.mkdir_p(DIR)
    File.join(DIR, "batch.sqlite3")
  end

  # `execute_batch`: every statement runs (a `;` inside a string or a
  # trigger body does not end one, a trailing comment is no statement);
  # bind_vars bind to the statement with as many `?`s; the answer is
  # the last statement's first row.
  def self.batch(db)
    schema = db.execute_batch(<<~SQL)
      CREATE TABLE notes (body TEXT, n INTEGER, score REAL);
      CREATE TRIGGER notes_n AFTER INSERT ON notes WHEN NEW.n IS NULL BEGIN
        UPDATE notes SET n = 0 WHERE rowid = NEW.rowid;
      END;
      -- a trailing comment
    SQL
    last = db.execute_batch("INSERT INTO notes VALUES ('a;b', 1, 0.5); SELECT body, n FROM notes;")
    bound = db.execute_batch("INSERT INTO notes VALUES (?, ?, ?); SELECT count(*) FROM notes", [ "c", nil, 2.25 ])
    none = db.execute_batch("UPDATE notes SET n = n")
    [ schema, last, bound, none, db.execute("SELECT body, n FROM notes ORDER BY rowid") ]
  end

  # A Float binds as a REAL.
  def self.floats(db)
    [ db.execute("SELECT body, typeof(score) FROM notes WHERE score = ?", [ 2.25 ]), db.get_first_value("SELECT ? * 2", 1.25) ]
  end

  # `transaction`: the block's value after a commit; a raise rolls back
  # and propagates; without a block the transaction stays open.
  def self.transactions(db)
    committed = db.transaction { |t| t.execute("INSERT INTO notes VALUES (?, ?, ?)", [ "d", 4, 1.0 ]); "committed" }
    raised = begin
      db.transaction do
        db.execute("INSERT INTO notes VALUES ('e', 5, 1.0)")
        raise ArgumentError, "boom"
      end
    rescue ArgumentError => e
      e.message
    end
    after_raise = db.transaction_active?
    opened = db.transaction(:immediate)
    inside = db.transaction_active?
    db.execute("INSERT INTO notes VALUES ('f', 6, 1.0)")
    rolled = db.rollback
    bodies = db.execute("SELECT body FROM notes ORDER BY rowid").map { |row| row[0] }
    [ committed, raised, after_raise, opened, inside, rolled, db.transaction_active?, bodies ]
  end

  # The gem's bind forms (`Statement#bind_params`): one value or an
  # Array, flattened, also through get_first_row/get_first_value; a Hash
  # binds by name, its key a Symbol or a String with or without the
  # colon, or an Integer position; an unknown name raises.
  def self.binds(db)
    by_name = db.execute("SELECT n FROM notes WHERE body = :body AND score = :score", { body: "d", score: 1.0 })
    named = db.get_first_value("SELECT :a || :b || :a", { "a" => "x", ":b" => "y" })
    batch = db.execute_batch("INSERT INTO notes VALUES (:body, :n, 0.0); SELECT count(*) FROM notes", { body: "g", n: 7 })
    missing = begin
      db.execute("SELECT :a", { z: 1 })
    rescue SQLite3::Exception => e
      e.message
    end
    [ db.execute("SELECT ?", "one"),
      db.get_first_row("SELECT body, n FROM notes WHERE body = ? AND n = ?", [ "d", 4 ]),
      db.get_first_value("SELECT n FROM notes WHERE body = ?", [ "d" ]),
      db.execute("SELECT ?, ?, ?", [ [ 1, 2 ], [ 3 ] ]),
      by_name, named,
      db.execute("SELECT ?, ?", { 2 => "two", 1 => "one" }),
      db.execute("SELECT ?, :b", [ 1, { b: 2 } ]),
      batch, missing ]
  end

  # Prepared statements: a BLOB keeps its bytes past a NUL, an authorizer set after the prepare runs (and raises)
  # when the statement steps, and `close` with a statement still open closes rather than raising.
  def self.statements(db)
    st = db.prepare("SELECT x'610062'")
    blob = st.step[0].bytes
    st.close
    st = db.prepare("SELECT 2")
    db.authorizer = proc { |*args| raise ArgumentError, "denied" }
    denied = begin
      st.step.inspect
    rescue ArgumentError => e
      e.message
    end
    st.close
    db.authorizer = nil
    open_st = db.prepare("SELECT 1")
    db.close
    [ blob, denied, db.closed?, open_st.step ]
  end

  # After `close` the gem raises before asking SQLite (REQUIRE_OPEN_DB).
  # Naming `SQLite3` here also makes the model require the shim.
  def self.after_close(db)
    db.transaction_active?.to_s
  rescue SQLite3::Exception => e
    e.message
  end
end
"##;

pub const SCRIPT: &str = r#"db = SQLite3::Database.new(SqliteBatchProbe.path)
puts SqliteBatchProbe.batch(db).inspect
puts SqliteBatchProbe.floats(db).inspect
puts SqliteBatchProbe.transactions(db).inspect
puts SqliteBatchProbe.binds(db).inspect
db.close
puts db.closed?
puts SqliteBatchProbe.after_close(db)
puts SqliteBatchProbe.statements(SQLite3::Database.new(SqliteBatchProbe.path)).inspect
"#;

/// The sqlite3 gem's answers (2.10.1 and 2.10.2 on CRuby 4.0) for `SCRIPT`.
pub const EXPECTED: &str = concat!(
    "[nil, [\"a;b\", 1], [2], nil, [[\"a;b\", 1], [\"c\", 0]]]\n",
    "[[[\"c\", \"real\"]], 2.5]\n",
    "[\"committed\", \"boom\", false, true, true, true, false, [\"a;b\", \"c\", \"d\"]]\n",
    "[[[\"one\"]], [\"d\", 4], 4, [[1, 2, 3]], [[4]], \"xyx\", [[\"one\", \"two\"]], [[1, 2]], [4], \"no such bind parameter\"]\n",
    "true\n",
    "cannot use a closed database\n",
    "[[97, 0, 98], \"denied\", true, [1]]\n",
);

pub fn overlay() -> Overlay {
    real_blog().write(PATH, SOURCE)
}
