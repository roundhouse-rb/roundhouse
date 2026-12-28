//! A class method called through a relation or an association runs against it, whichever query its body opens with. The
//! answers are Rails 8.1.4's.

use super::emit_and_run;

const METHODS: &str = "
  def self.r_take = take
  def self.r_take_b = take!
  def self.r_first_b = first!
  def self.r_last_b = last!
  def self.r_second = second
  def self.r_second_b = second!
  def self.r_sole = sole
  def self.r_pick = pick(:body)
  def self.r_many = many?
  def self.r_one = one?
  def self.r_locked = lock
  def self.r_annotated = annotate(\"x\")
  def self.r_self_take = self.take
  def self.r_locked_first = lock.order(:id).first
";

/// Not on Comment itself: solid_queue's `non_blocking_lock` is its abstract Record's, and each table's model inherits it.
const INHERITED: &str = "
  def self.locked_rows
    if name.nil?
      lock(\"x\")
    else
      lock
    end
  end

  def self.noted = annotate(\"x\")
";

const PROBE: &str = "class Probe
  def self.of(id)
    [Article.find(id).comments.r_take.body, Article.find(id).comments.r_take_b.body, Article.find(id).comments.r_first_b.body, Article.find(id).comments.r_last_b.body, Article.find(id).comments.r_second&.body, Article.find(id).comments.r_sole.body, Article.find(id).comments.r_pick, Article.find(id).comments.r_many, Article.find(id).comments.r_one, Article.find(id).comments.r_self_take.body, Article.find(id).comments.r_locked_first.body]
  end

  def self.where_body(text)
    [Comment.where(body: text).r_take.body, Comment.where(body: text).r_take_b.body, Comment.where(body: text).r_first_b.body, Comment.where(body: text).r_last_b.body, Comment.where(body: text).r_second&.body, Comment.where(body: text).r_sole.body, Comment.where(body: text).r_pick, Comment.where(body: text).r_many, Comment.where(body: text).r_one, Comment.where(body: text).r_self_take.body, Comment.where(body: text).r_locked_first.body]
  end

  def self.relations(text)
    [Comment.where(body: text).r_locked, Comment.where(body: text).r_annotated, Comment.where(body: text).order(:id).limit(1).locked_rows, Comment.where(body: text).noted, Comment.order(:id).limit(2).locked_rows, Comment.none.locked_rows].map { |r| r.map(&:body) }
  end

  def self.second_of(id)
    Article.find(id).comments.r_second_b.body
  rescue ActiveRecord::RecordNotFound
    \"not found\"
  end

  def self.whole
    [Comment.r_take.body, Comment.r_many, Comment.r_locked.map(&:body), Comment.locked_rows.size]
  end
end
";

const SCRIPT: &str = r##"
a = Article.create!(title: "first one", body: "long enough body")
b = Article.create!(title: "second one", body: "long enough body")
["a one", "a two"].each { |x| Comment.create!(article_id: a.id, commenter: "c", body: x) }
Comment.create!(article_id: b.id, commenter: "c", body: "b one")
want = ["b one", "b one", "b one", "b one", nil, "b one", "b one", false, true, "b one", "b one"]
got = Probe.of(b.id)
raise "association: #{got.inspect}" unless got == want
got = Probe.where_body("b one")
raise "where: #{got.inspect}" unless got == want
got = Probe.relations("b one")
raise "relations: #{got.inspect}" unless got == [["b one"], ["b one"], ["b one"], ["b one"], ["a one", "a two"], []]
got = [Probe.second_of(b.id), Probe.second_of(a.id)]
raise "second: #{got.inspect}" unless got == ["not found", "a two"]
got = Probe.whole
raise "class: #{got.inspect}" unless got == ["a one", true, ["a one", "a two", "b one"], 3]
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("app/models/comment.rb", "belongs_to :article\n", &format!("belongs_to :article\n{METHODS}"))
        .edit("app/models/application_record.rb", "primary_abstract_class\n", &format!("primary_abstract_class\n{INHERITED}"))
        .write("app/models/probe.rb", PROBE)
}

/// The app's own `pick`, and a block another object answers, are not the relation's.
#[test]
fn a_name_the_app_defines_or_another_object_answers_is_left_to_it() {
    emit_and_run::real_blog()
        .edit(
            "app/models/comment.rb",
            "belongs_to :article\n",
            "belongs_to :article\n\n  def self.pick(column) = \"custom #{column}\"\n  def self.label = pick(:body)\n  def self.own_label = self.pick(:id)\n  def self.sample = [1, 2].instance_exec { take(1) }\n",
        )
        .write("app/models/probe.rb", "class Probe\n  def self.all_of = [Comment.where(body: \"x\").label, Comment.where(body: \"x\").own_label, Comment.where(body: \"x\").sample, Comment.label]\nend\n")
        .run_ruby("got = Probe.all_of\nraise got.inspect unless got == [\"custom body\", \"custom id\", [1], \"custom body\"]\n")
        .assert_passes();
}

#[test]
fn a_class_method_runs_against_its_relation_whatever_it_opens_with() {
    app().run_ruby(SCRIPT).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_class_method_runs_against_its_relation_whatever_it_opens_with_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
