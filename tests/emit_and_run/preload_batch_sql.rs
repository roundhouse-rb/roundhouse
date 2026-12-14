//! A has_many, a has_one and a `has_rich_text` preload batch answers the
//! rows `Relation.new(<target>).where(...)` answers, which it replaces with
//! its own SELECT when that Relation would add no condition: so where the
//! Relation adds one (a `scoping` of the target, a default scope,
//! `unscoped { }`) and where it adds none (an STI base whose rows include
//! a subclass's, a target whose table is an SQL keyword, `values`, quoted
//! as the Relation quotes it), the batch and the Relation agree; so too for
//! a target whose foreign key goes through a `serialize … coder:`, which the
//! Relation dumps each id through as Rails does. Two owner
//! classes share ids and one owner has two rich-text names; a preloaded
//! owner reads what its lazy reader reads. A belongs_to batch and a
//! through batch write each table as the Relation does too: the model's
//! own table, quoted when it is a keyword (`values`, and a join model whose
//! table is `references`), and a target whose `table_name`, `lexicon`, is
//! not its class's conventional table.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##,
        )
        .write(
            "app/models/post.rb",
            r##"class Post < ApplicationRecord
  has_many :remarks
  has_one :note
  has_many :hiddens
  has_many :flags
  has_many :values
  has_many :tags
  has_one :pin
  has_many :references
  has_many :words, -> { order("text") }, through: :references
  has_rich_text :body
  has_rich_text :summary

  def self.with_everything
    order(:id).preload(:remarks, :note, :hiddens, :flags, :rich_text_body, :rich_text_summary)
  end
end
"##,
        )
        .write(
            "app/models/album.rb",
            r##"class Album < ApplicationRecord
  has_rich_text :body
end
"##,
        )
        .write(
            "app/models/remark.rb",
            "class Remark < ApplicationRecord\nend\n",
        )
        .write(
            "app/models/note.rb",
            "class Note < ApplicationRecord\nend\n",
        )
        .write(
            "app/models/hidden.rb",
            "class Hidden < ApplicationRecord\n  default_scope { where(visible: true) }\nend\n",
        )
        .write(
            "app/models/flag.rb",
            "class Flag < ApplicationRecord\nend\n",
        )
        .write("app/models/red_flag.rb", "class RedFlag < Flag\nend\n")
        .write(
            "app/models/value.rb",
            "class Value < ApplicationRecord\nend\n",
        )
        .write(
            "app/models/post_key.rb",
            "class PostKey\n  def self.load(data)\n    data.nil? ? nil : data.delete_prefix(\"post-\").to_i\n  end\n\n  def self.dump(value)\n    value.nil? ? nil : \"post-#{value}\"\n  end\nend\n",
        )
        .write(
            "app/models/tag.rb",
            "class Tag < ApplicationRecord\n  serialize :post_id, coder: PostKey\nend\n",
        )
        .write(
            "app/models/reference.rb",
            "class Reference < ApplicationRecord\n  belongs_to :post\n  belongs_to :word\nend\n",
        )
        .write(
            "app/models/word.rb",
            "class Word < ApplicationRecord\n  self.table_name = \"lexicon\"\nend\n",
        )
        .write(
            "app/models/spot.rb",
            "class Spot < ApplicationRecord\n  belongs_to :value\nend\n",
        )
        .write(
            "app/models/pin.rb",
            "class Pin < ApplicationRecord\n  serialize :post_id, coder: PostKey\nend\n",
        )
        .write(
            "db/schema.rb",
            r##"ActiveRecord::Schema.define do
  create_table "posts", force: :cascade do |t|
    t.string "title"
  end
  create_table "albums", force: :cascade do |t|
    t.string "title"
  end
  create_table "remarks", force: :cascade do |t|
    t.integer "post_id"
    t.string "text"
  end
  create_table "notes", force: :cascade do |t|
    t.integer "post_id"
    t.string "text"
  end
  create_table "hiddens", force: :cascade do |t|
    t.integer "post_id"
    t.boolean "visible", default: true
  end
  create_table "flags", force: :cascade do |t|
    t.string "type"
    t.integer "post_id"
  end
  create_table "values", force: :cascade do |t|
    t.integer "post_id"
    t.string "text"
  end
  create_table "tags", force: :cascade do |t|
    t.string "post_id"
    t.string "text"
  end
  create_table "references", force: :cascade do |t|
    t.integer "post_id"
    t.integer "word_id"
  end
  create_table "lexicon", force: :cascade do |t|
    t.string "text"
  end
  create_table "spots", force: :cascade do |t|
    t.integer "value_id"
  end
  create_table "pins", force: :cascade do |t|
    t.string "post_id"
    t.string "text"
  end
  create_table "action_text_rich_texts", force: :cascade do |t|
    t.string "name", null: false
    t.text "body"
    t.string "record_type", null: false
    t.bigint "record_id", null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end
end
"##,
        )
}

const SEED: &str = r##"
def check(label, ok)
  raise "#{label}: the batch differs from the Relation it stands for" unless ok
end
p1 = Post.create!(title: "one")
p2 = Post.create!(title: "two")
a1 = Album.create!(title: "same id as one")
raise "ids differ" unless a1.id == p1.id
Remark.create!(post_id: p1.id, text: "a")
Remark.create!(post_id: p2.id, text: "b")
Remark.create!(post_id: p1.id, text: "c")
Note.create!(post_id: p2.id, text: "n")
Hidden.create!(post_id: p1.id, visible: true)
Hidden.create!(post_id: p1.id, visible: false)
RedFlag.create!(post_id: p1.id)
Flag.create!(post_id: p1.id)
Value.create!(post_id: p2.id, text: "v")
Tag.create!(post_id: p1.id, text: "t")
Pin.create!(post_id: p2.id, text: "p")
w1 = Word.create!(text: "w1")
w2 = Word.create!(text: "w2")
Reference.create!(post_id: p1.id, word_id: w1.id)
Reference.create!(post_id: p1.id, word_id: w2.id)
Reference.create!(post_id: p2.id, word_id: w2.id)
Spot.create!(value_id: Value.first.id)
p1.update!(body: "post body", summary: "post summary")
a1.update!(body: "album body")
p2.update!(summary: "second summary")
POSTS = Post.order(:id).to_a
IDS = POSTS.map(&:id)
def ids_of(records) = records.map(&:id).sort
# Owners that hold no association yet: a batch over owners that already hold it leaves them as they are.
def fresh_posts = Post.order(:id).to_a
"##;

const SCRIPT: &str = r##"
oracle = ->(klass, **cond) { ids_of(ActiveRecord::Relation.new(klass).where(post_id: IDS, **cond).to_a) }
check("has_many", ids_of(Post._preload_batch_remarks(fresh_posts)) == oracle.(Remark))
check("has_one", ids_of(Post._preload_batch_note(fresh_posts)) == oracle.(Note))
Remark.where(text: "a").scoping do
  check("has_many inside a scoping of the target", ids_of(Post._preload_batch_remarks(fresh_posts)) == oracle.(Remark))
end
Note.where(text: "none").scoping do
  check("has_one inside a scoping of the target", ids_of(Post._preload_batch_note(fresh_posts)) == oracle.(Note))
end
check("a target whose table is an SQL keyword", ids_of(Post._preload_batch_values(fresh_posts)) == oracle.(Value))
check("has_many whose foreign key has a coder", oracle.(Tag).size == 1 && ids_of(Post._preload_batch_tags(fresh_posts)) == oracle.(Tag))
check("has_one whose foreign key has a coder", oracle.(Pin).size == 1 && ids_of(Post._preload_batch_pin(fresh_posts)) == oracle.(Pin))
# The rows are named here, not read from the lazy reader: its JOIN names
# the join model's table bare, as on main, and does not read a keyword one.
batched = Post.order(:id).to_a
Post._preload_batch_words(batched)
check("through, a keyword join table and a target table named apart", batched.map { |post| ids_of(post.words.to_a) } == [[w1.id, w2.id], [w2.id]])
spots = Spot.all.to_a
Spot._preload_batch_value(spots)
check("belongs_to whose target table is an SQL keyword", spots.map { |spot| spot.value&.id } == [Value.first.id])
check("default-scoped target", ids_of(Post._preload_batch_hiddens(fresh_posts)) == oracle.(Hidden))
Hidden.unscoped do
  check("default-scoped target inside unscoped", ids_of(Post._preload_batch_hiddens(fresh_posts)) == oracle.(Hidden))
end
check("has_many of an STI base", ids_of(Post._preload_batch_flags(fresh_posts)) == oracle.(Flag))
text = ->(owner, name) do
  ids_of(ActiveRecord::Relation.new(ActionText::RichText).where(record_type: owner, name: name, record_id: IDS).to_a)
end
check("rich text body", ids_of(Post._preload_batch_rich_text_body(fresh_posts)) == text.("Post", "body"))
check("rich text summary", ids_of(Post._preload_batch_rich_text_summary(fresh_posts)) == text.("Post", "summary"))
check("the album's body is apart", text.("Post", "body") != text.("Album", "body") && text.("Post", "body").size == 1)
# An owner without its id is asked for nothing: the SELECT lists no key
# for it, so a row whose key is 0 is not read for it either.
Db.exec("INSERT INTO remarks (post_id, text) VALUES (0, 'key 0')")
Db.exec("INSERT INTO notes (post_id, text) VALUES (0, 'key 0')")
Db.exec("INSERT INTO action_text_rich_texts (name, body, record_type, record_id, created_at, updated_at) VALUES ('body', 'key 0', 'Post', 0, '2026-01-01 00:00:00', '2026-01-01 00:00:00')")
with_keyless = -> { [Post.new, Post.order(:id).to_a.first] }
of_first = ->(klass) { ids_of(ActiveRecord::Relation.new(klass).where(post_id: IDS.first).to_a) }
check("has_many, one owner without its id", ids_of(Post._preload_batch_remarks(with_keyless.())) == of_first.(Remark))
check("has_one, one owner without its id", ids_of(Post._preload_batch_note(with_keyless.())) == of_first.(Note))
first_body = ids_of(ActiveRecord::Relation.new(ActionText::RichText).where(record_type: "Post", name: "body", record_id: IDS.first).to_a)
check("rich text, one owner without its id", ids_of(Post._preload_batch_rich_text_body(with_keyless.())) == first_body)
sent = 0
count_sent = ->(event) { sent += 1 unless event.payload[:name] == "SCHEMA" }
only_keyless = nil
ActiveSupport::Notifications.subscribed(count_sent, "sql.active_record") do
  only_keyless = Post._preload_batch_remarks([Post.new])
end
check("has_many, only an owner without its id", only_keyless.empty?)
raise "a batch with no key left sent #{sent} queries, want 0" unless sent == 0

lazy = Post.order(:id).to_a.map do |post|
  [post.remarks.map(&:text), post.note && post.note.text, ids_of(post.hiddens), post.body && post.body.id, post.summary && post.summary.id]
end
queries = 0
counter = ->(event) { queries += 1 unless event.payload[:name] == "SCHEMA" }
preloaded = nil
ActiveSupport::Notifications.subscribed(counter, "sql.active_record") do
  preloaded = Post.with_everything.to_a.map do |post|
    [post.remarks.map(&:text), post.note && post.note.text, ids_of(post.hiddens), post.body && post.body.id, post.summary && post.summary.id]
  end
end
puts "PROBE lazy=#{lazy.inspect} preloaded=#{preloaded.inspect} queries=#{queries}"
raise "preloaded #{preloaded.inspect} differs from lazy #{lazy.inspect}" unless preloaded == lazy
raise "#{queries} queries, want one per association and one for the posts" unless queries == 7
puts "probe passed"
"##;

// Counts the Relations the batches of plain targets build: none, as the
// belongs_to batch builds none.
const COUNT: &str = r##"
built = 0
ActiveRecord::Relation.prepend(Module.new do
  define_method(:initialize) do |*args, **kw, &blk|
    built += 1
    super(*args, **kw, &blk)
  end
end)
before = built
Post._preload_batch_remarks(POSTS)
Post._preload_batch_note(POSTS)
Post._preload_batch_rich_text_body(POSTS)
puts "PROBE relations=#{built - before}"
raise "three batches of plain targets built #{built - before} relations, want 0" unless built - before == 0
puts "probe passed"
"##;

// A has_many, has_one, rich-text or joined-through batch over owners that
// already hold the association: as Rails' preloader, no query, each owner
// keeps the very records it held, and the batch still answers them for the
// next level; an owner that does not hold it, beside one that does, gets
// its own rows.
const KEEP: &str = r##"
snapshot = ->(list) { list.map { |p| [p.remarks_target.map(&:object_id), p.note&.object_id, p.words_target.map(&:object_id), p.rich_text_body&.object_id] } }
owners = Post.order(:id).preload(:remarks, :note, :words, :rich_text_body).to_a
held = snapshot.(owners)
queries = 0
counter = ->(event) { queries += 1 unless event.payload[:name] == "SCHEMA" }
answered = nil
ActiveSupport::Notifications.subscribed(counter, "sql.active_record") do
  answered = [Post._preload_batch_remarks(owners), Post._preload_batch_note(owners), Post._preload_batch_words(owners), Post._preload_batch_rich_text_body(owners)]
end
puts "PROBE queries=#{queries}"
check("owners that hold the association are not asked for", queries == 0)
check("each owner keeps the records it held", snapshot.(owners) == held)
check("the batch answers the held records", answered[0].map(&:object_id).sort == held.flat_map { |h| h[0] }.sort &&
  answered[1].map(&:object_id).sort == held.map { |h| h[1] }.compact.sort &&
  answered[2].map(&:object_id).sort == held.flat_map { |h| h[2] }.sort &&
  answered[3].map(&:object_id).sort == held.map { |h| h[3] }.compact.sort)
fresh = Post.order(:id).to_a.last
mixed = Post._preload_batch_remarks([owners.first, fresh])
check("an owner beside one that holds the association gets its own rows",
  ids_of(fresh.remarks_target) == ids_of(Remark.where(post_id: fresh.id).to_a) &&
  owners.first.remarks_target.map(&:object_id) == held[0][0] &&
  ids_of(mixed) == ids_of(owners.first.remarks_target + fresh.remarks_target))
# The same for the other three kinds, each with the owner that has rows of
# that kind as the one that does not hold them yet: the batch loads it with
# one query, it reads the association afterwards with none, and the owner
# beside it keeps what it held.
# The owners that hold the association get rows of that kind now, after
# they were loaded: a batch that asked for them too would answer those rows
# or put them over what the owner holds.
Note.create!(post_id: p1.id, text: "late")
p2.update!(body: "late body")
one, two = Post.order(:id).to_a
batch_queries = 0
batch_counter = ->(event) { batch_queries += 1 unless event.payload[:name] == "SCHEMA" }
mixed_answers = nil
ActiveSupport::Notifications.subscribed(batch_counter, "sql.active_record") do
  mixed_answers = [Post._preload_batch_note([owners.first, two]), Post._preload_batch_words([owners.first, two]),
                   Post._preload_batch_rich_text_body([owners.last, one])]
end
reads = 0
read_counter = ->(event) { reads += 1 unless event.payload[:name] == "SCHEMA" }
got = nil
ActiveSupport::Notifications.subscribed(read_counter, "sql.active_record") do
  got = [two.note&.text, ids_of(two.words.to_a), one.rich_text_body&.id]
end
body_id = ActiveRecord::Relation.new(ActionText::RichText).where(record_type: "Post", name: "body", record_id: one.id).to_a.first&.id
puts "PROBE mixed batch_queries=#{batch_queries} reads=#{reads} got=#{got.inspect} body_id=#{body_id.inspect}"
check("has_one, through, rich text: an owner beside one that holds the association is loaded by one query each",
  batch_queries == 3 && reads == 0 && !body_id.nil? && got == ["n", [w2.id], body_id])
check("has_one, through, rich text: the owner that holds the association keeps its records", snapshot.(owners) == held)
check("has_one, through, rich text: the batch answers the held records and the rows of the owner it asked for, no other",
  ids_of(mixed_answers[0]) == ids_of(Note.where(post_id: two.id).to_a) &&
  ids_of(mixed_answers[1]) == ids_of(owners.first.words_target + two.words_target) &&
  ids_of(mixed_answers[2]) == [body_id])
puts "probe passed"
"##;

#[test]
fn a_preload_batch_leaves_a_loaded_association_as_it_is_on_ruby() {
    let run = app().run_ruby(&format!("{SEED}{KEEP}"));
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

#[test]
fn a_preload_batch_answers_the_rows_of_the_relation_it_stands_for() {
    let run = app().run_ruby(&format!("{SEED}{SCRIPT}"));
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

#[test]
fn a_preload_batch_of_a_plain_target_builds_no_relation_on_ruby() {
    let run = app().run_ruby(&format!("{SEED}{COUNT}"));
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
