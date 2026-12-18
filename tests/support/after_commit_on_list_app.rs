//! `after_commit … on: [:create, :update]` fires on each lifecycle it lists, and a model's commit callbacks, of any
//! spelling (`on:`, the per-lifecycle sugar, `after_save_commit`, a bare `after_commit` or its block), run in their
//! declared order after the parent's, as ActiveRecord 8.1.4.1 does under `load_defaults` 8.1, and in reverse when the app
//! sets `run_after_transaction_callbacks_in_order_defined = false`; a create the transaction then updated commits as its
//! create. Shared by `emit_and_run::after_commit_on_list` (ruby) and the Spinel lane.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n  attr_accessor :flag\n  after_commit :log_p\n  after_commit :log_a, on: %i[create update]\n  after_update_commit :log_u\n  after_commit :log_d, on: [:destroy]\n  after_commit :log_cd, on: %i[create destroy], if: :flag?\n  after_commit :log_c1, on: %i[create]\n  after_save_commit :log_s\n  after_commit { tag = \"blk\"; CommitLog.entries << tag }\n  after_create_commit { tag = \"cb\"; CommitLog.entries << tag }\n  after_create_commit { next if flag?; CommitLog.entries << \"nx\" }\n  after_commit :log_m1, :log_m2, on: :update\n\n  def flag?\n    flag == true\n  end\n\n  def log_a = CommitLog.entries << \"a\"\n  def log_p = CommitLog.entries << \"p\"\n  def log_s = CommitLog.entries << \"s\"\n  def log_u = CommitLog.entries << \"u\"\n  def log_d = CommitLog.entries << \"d\"\n  def log_cd = CommitLog.entries << \"cd\"\n  def log_c1 = CommitLog.entries << \"c1\"\n  def log_m1 = CommitLog.entries << \"m1\"\n  def log_m2 = CommitLog.entries << \"m2\"\n",
        )
        .edit(
            "app/models/application_record.rb",
            "  primary_abstract_class\n",
            "  primary_abstract_class\n  before_save { CommitLog.entries << \"pb\" }\n  after_commit { CommitLog.entries << \"pp\" }\n",
        )
        .write(
            "app/models/commit_log.rb",
            "class CommitLog\n  def self.entries\n    @entries ||= []\n  end\n\n  def self.run\n    out = []\n    x = Article.create!(title: \"t\", body: \"long enough body\")\n    out << entries.join(\",\")\n    entries.clear\n    x.update!(title: \"t2\")\n    out << entries.join(\",\")\n    entries.clear\n    x.flag = true\n    Article.transaction do\n      y = Article.create!(title: \"n\", body: \"long enough body\")\n      y.flag = true\n      y.update!(title: \"n2\")\n    end\n    out << entries.join(\",\")\n    entries.clear\n    x.destroy!\n    out << entries.join(\",\")\n    out\n  end\nend\n",
        )
}

/// What ActiveRecord 8.1.4.1 logs for the same models.
pub const SCRIPT: &str = r#"got = CommitLog.run
want = ["pb,pp,p,a,c1,s,blk,cb,nx", "pb,pp,p,a,u,s,blk,m1,m2", "pb,pb,pp,p,a,cd,c1,s,blk,cb", "pp,p,d,cd,blk"]
raise "got #{got.inspect}" unless got == want
puts "after_commit on list passed"
"#;

/// The same models in an app that runs transaction callbacks in reverse declared order.
pub fn app_reversed() -> emit_and_run::Overlay {
    app().edit(
        "config/application.rb",
        "    config.load_defaults 8.1\n",
        "    config.load_defaults 8.1\n    config.active_record.run_after_transaction_callbacks_in_order_defined = false\n",
    )
}

/// What ActiveRecord 8.1.4.1 logs for `app_reversed`.
pub const SCRIPT_REVERSED: &str = r#"got = CommitLog.run
want = ["pb,nx,cb,blk,s,c1,a,p,pp", "pb,m2,m1,blk,s,u,a,p,pp", "pb,pb,cb,blk,s,c1,cd,a,p,pp", "blk,cd,d,p,pp"]
raise "got #{got.inspect}" unless got == want
puts "after_commit on list passed"
"#;
