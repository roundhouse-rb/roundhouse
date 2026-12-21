//! A record a rolled-back transaction held runs its `after_rollback` once, before its state is put back, as
//! ActiveRecord 8.1.4.1's `rolledback!` does; a non-joinable transaction commits its own writes at once, and one nested
//! in a joinable parent waits for that parent. Shared by `emit_and_run::after_rollback` (ruby) and the Spinel lane.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n  after_commit :log_commit\n  after_rollback :log_rollback\n\n  def log_commit\n    TransactionLog.entries << \"commit #{title}\"\n  end\n\n  def log_rollback\n    TransactionLog.entries << \"rollback #{title} #{persisted?}\"\n    raise \"boom\" if title == \"e\"\n    TransactionLog.entries << \"in database #{attribute_in_database(:title)}\" if title == \"y2\"\n    if title == \"z\" && TransactionLog.entries.count(\"rollback z true\") == 1\n      Article.transaction do\n        update!(body: \"a nested body\")\n        raise ActiveRecord::Rollback\n      end\n    end\n  end\n",
        )
        .write(
            "app/models/transaction_log.rb",
            "class TransactionLog\n  def self.entries\n    @entries ||= []\n  end\n\n  def self.run\n    Article.transaction(joinable: false) do\n      Article.create!(title: \"a\", body: \"long enough body\")\n      entries << \"inside\"\n    end\n    Article.transaction do\n      Article.transaction(joinable: false) do\n        Article.create!(title: \"b\", body: \"long enough body\")\n      end\n      entries << \"after inner\"\n      raise ActiveRecord::Rollback\n    end\n    Article.transaction do\n      d = Article.create!(title: \"d\", body: \"long enough body\")\n      d.update!(body: \"a longer body still\")\n      raise ActiveRecord::Rollback\n    end\n    entries << Article.where(title: [\"b\", \"d\"]).count.to_s\n    x = Article.create!(title: \"x\", body: \"long enough body\")\n    Article.transaction do\n      x.update_column(:body, \"a column write\")\n      raise ActiveRecord::Rollback\n    end\n    f = Article.new(title: \"f\", body: \"long enough body\")\n    Article.transaction do\n      f.save!\n      Article.transaction(requires_new: true) do\n        f.update!(body: \"a longer body here\")\n        raise ActiveRecord::Rollback\n      end\n      raise ActiveRecord::Rollback\n    end\n    e = Article.new(title: \"e\", body: \"long enough body\")\n    begin\n      Article.transaction do\n        Article.create!(title: \"g\", body: \"long enough body\")\n        e.save!\n        raise ActiveRecord::Rollback\n      end\n    rescue RuntimeError => error\n      entries << \"raised #{error.message}\"\n    end\n    Article.transaction do\n      Article.create!(title: \"h\", body: \"long enough body\")\n    end\n    entries << e.persisted?.to_s\n    entries << e.id.inspect\n    y = Article.create!(title: \"y\", body: \"long enough body\")\n    Article.transaction do\n      y.update_column(:body, \"a column write\")\n      y.update!(title: \"y2\")\n      raise ActiveRecord::Rollback\n    end\n    z = Article.create!(title: \"z\", body: \"long enough body\")\n    Article.transaction do\n      z.update!(body: \"a first body\")\n      z.update!(body: \"a second body\")\n      raise ActiveRecord::Rollback\n    end\n    p1 = Article.create!(title: \"p\", body: \"long enough body\")\n    q = Article.create!(title: \"q\", body: \"long enough body\")\n    Article.transaction do\n      p1.update_column(:body, \"a column write\")\n      q.update!(body: \"a q body here\")\n      p1.update!(body: \"a p body here\")\n      raise ActiveRecord::Rollback\n    end\n    entries\n  end\nend\n",
        )
}

/// What ActiveRecord 8.1.4.1 logs for the same models.
pub const SCRIPT: &str = r#"got = TransactionLog.run
want = ["commit a", "inside", "after inner", "rollback b true", "rollback d true", "0", "commit x", "rollback f true", "rollback f true", "rollback g true", "rollback e true", "raised boom", "commit h", "false", "nil", "commit y", "rollback y2 true", "in database y2", "commit z", "rollback z true", "rollback z true", "commit p", "commit q", "rollback q true", "rollback p true"]
raise "got #{got.inspect}" unless got == want
puts "after_rollback passed"
"#;
