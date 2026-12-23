//! A spawned relation shares its parent's lists (wheres, joins, orders,
//! groups, havings, CTEs, includes, references) and copies one only when it
//! writes to it, just before the write: `order` copies the orders, `where`
//! the where clauses, `limit` nothing. Copying all ten lists on a chain's
//! first write made ten Arrays per step, and a page takes many steps:
//! Campfire's sidebar spawns 32 relations a request, 23 of which wrote.
//! Exact only if no relation ever sees another's write, so every relation
//! of a fork (siblings, children written before and after their parent
//! writes in place, a merge, the temporary clauses of `exists?` and
//! `find_by`) must hold the lists a fresh chain of the same calls holds.

use super::emit_and_run;

const SCRIPT: &str = r##"
LISTS = %i[@wheres @where_cols @where_null @joins @orders @groups @havings @ctes @includes @references].freeze
lists = ->(rel) { LISTS.map { |iv| rel.instance_variable_get(iv) } }
COPIERS = %i[copy_string_list copy_cols_list copy_bool_list copy_symbol_list].freeze
copies = lambda do |&blk|
  n = 0
  tp = TracePoint.new(:call) { |t| n += 1 if COPIERS.include?(t.method_id) }
  tp.enable { blk.call }
  n
end
J = "INNER JOIN comments ON comments.article_id = articles.id"

# Each step off a relation whose lists are shared copies what it writes.
base = Article.where(title: "a").order(:id)
{ "order" => [1, -> { base.order(:title) }], "where" => [3, -> { base.where(body: "b") }],
  "limit" => [0, -> { base.limit(2) }], "joins" => [1, -> { base.joins(J) }],
  "includes" => [1, -> { base.includes(:comments) }], "reorder" => [0, -> { base.reorder(:title) }],
  "group" => [1, -> { base.group(:title) }] }.each do |name, (want, step)|
  got = copies.() { step.() }
  raise "FAILED: #{name} on a spawned relation copied #{got} lists, want #{want}" unless got == want
end

# No relation sees another's write.
base = Article.where(title: "a")
x = base.where(body: "b")
y = base.order(:id).limit(2)
z = base.joins(J).where("comments.commenter = ?", "c")
w = x.order(title: :desc)
v = base.includes(:comments).references("comments")
g = base.group(:title).having("COUNT(*) > ?", 1)
s1 = base.order(:id)
s2 = base.order(:title)
m = y.merge(Article.order(:title).where(body: "m"))
base.where!(body: "z")
base.order!(:id)
y.exists?(5)
x.find_by(id: 1)
expected = {
  "base" => [base, -> { Article.where(title: "a").where(body: "z").order(:id) }],
  "x" => [x, -> { Article.where(title: "a").where(body: "b") }],
  "y" => [y, -> { Article.where(title: "a").order(:id).limit(2) }],
  "z" => [z, -> { Article.where(title: "a").joins(J).where("comments.commenter = ?", "c") }],
  "w" => [w, -> { Article.where(title: "a").where(body: "b").order(title: :desc) }],
  "v" => [v, -> { Article.where(title: "a").includes(:comments).references("comments") }],
  "g" => [g, -> { Article.where(title: "a").group(:title).having("COUNT(*) > ?", 1) }],
  "s1" => [s1, -> { Article.where(title: "a").order(:id) }],
  "s2" => [s2, -> { Article.where(title: "a").order(:title) }],
  "m" => [m, -> { Article.where(title: "a").order(:id).limit(2).merge(Article.order(:title).where(body: "m")) }],
}
expected.each do |name, (rel, fresh)|
  want = fresh.()
  raise "FAILED: #{name} holds #{lists.(rel).inspect}, a fresh chain #{lists.(want).inspect}" unless lists.(rel) == lists.(want)
  raise "FAILED: #{name} reads #{rel.to_sql}, a fresh chain #{want.to_sql}" unless rel.to_sql == want.to_sql
end

# The methods that rework several lists at once (or, and, unscope, none) copy every list first (own_lists): the
# relation they forked from keeps its own lists and its SQL.
base = Article.where(title: "a").order(:id).joins(J)
held = Marshal.load(Marshal.dump(lists.(base)))
sql = base.to_sql
{ "or" => -> { base.or(Article.where(title: "o")) }, "and" => -> { base.and(Article.where(body: "n")) },
  "unscope(where:)" => -> { base.unscope(where: :title) }, "none" => -> { base.none } }.each do |name, fork|
  fork.().to_sql
  raise "FAILED: #{name} changed the relation it forked from: #{lists.(base).inspect}" unless lists.(base) == held
  raise "FAILED: #{name} changed the SQL of the relation it forked from: #{base.to_sql}" unless base.to_sql == sql
end

# The owners the chain methods above do not reach, each written through a relation that shares its lists with
# `base`: with_recursive's CTEs, second_to_last's orders (order_sql!), the references a merge or an or adds.
# (A through scope's merged orders: tests/emit_and_run/through_scope_merge.rs, whose app emits that method.)
base = Article.where(title: "a").includes(:comments).references("comments").order(:id)
held = Marshal.load(Marshal.dump(lists.(base)))
sql = base.to_sql
{ "with_recursive" => -> { base.with_recursive(tree: [Article.where(id: 1), Article.where(id: 2)]).to_sql },
  "second_to_last" => -> { base.second_to_last },
  "order_sql" => -> { base.order_sql("articles.body DESC").to_sql },
  "merge references" => -> { base.merge(Article.references("authors")).to_sql },
  "or references" => -> { base.or(Article.where(title: "o").references("authors")).to_sql } }.each do |name, fork|
  fork.()
  raise "FAILED: #{name} changed the relation it forked from: #{lists.(base).inspect}" unless lists.(base) == held
  raise "FAILED: #{name} changed the SQL of the relation it forked from: #{base.to_sql}" unless base.to_sql == sql
end
puts "relation lists ok"
"##;

#[test]
fn a_spawned_relation_copies_only_the_lists_it_writes() {
    // An `order(Arel.sql(...))` in the app keeps `order_sql` in the emitted runtime for the script to call.
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def self.body_first = order(Arel.sql(\"articles.body DESC\"))\n",
        )
        .run_ruby(SCRIPT)
        .assert_passes();
}

const NEW: &str = r##"
LISTS = %i[@wheres @where_cols @where_null @joins @orders @groups @havings @ctes @includes @references @annotations @hash_columns].freeze
lists = ->(rel) { LISTS.map { |iv| rel.instance_variable_get(iv) } }
fresh = -> { ActiveRecord::Relation.new(Article) }
arrays = lambda do |&blk|
  blk.call
  GC.start
  GC.disable
  before = ObjectSpace.count_objects[:T_ARRAY]
  100.times { blk.call }
  (ObjectSpace.count_objects[:T_ARRAY] - before) / 100.0
ensure
  GC.enable
end
# The one left is the model's answer to its STI names.
made = arrays.() { fresh.() } - arrays.() { Article._sti_type_names }
raise "FAILED: a new relation makes #{made} Arrays, want 0" unless made == 0
made = arrays.() { fresh.().order!(:id) }
ordered = arrays.() { fresh.().tap(&:own_orders).order!(:id) }
raise "FAILED: a new relation's order makes #{made} Arrays, #{ordered} when its list was its own" unless made == ordered

# The first write to each list of a new relation: what it holds is what it holds when every list was its own.
writes = {
  "where!" => ->(r) { r.where!(title: "a") }, "where! SQL" => ->(r) { r.where!("title = ?", "a") }, "order!" => ->(r) { r.order!(:id) },
  "where" => ->(r) { r.where(title: "a") }, "where.not" => ->(r) { r.where.not(title: "a") }, "order" => ->(r) { r.order(title: :desc) },
  "joins" => ->(r) { r.joins(:comments) }, "group" => ->(r) { r.group(:title) }, "having" => ->(r) { r.group(:title).having("COUNT(*) > ?", 1) },
  "includes" => ->(r) { r.includes(:comments) }, "references" => ->(r) { r.references("comments") }, "annotate" => ->(r) { r.annotate("why") },
  "with_recursive" => ->(r) { r.with_recursive(tree: [Article.where(id: 1), Article.where(id: 2)]) },
  "merge" => ->(r) { r.merge(Article.where(body: "m").order(:title).references("comments")) },
  "or" => ->(r) { r.or(Article.where(title: "o")) }, "and" => ->(r) { r.and(Article.where(body: "n")) }, "none" => ->(r) { r.none },
  "unscope" => ->(r) { r.unscope(where: :title) }, "reorder" => ->(r) { r.reorder(:title) }, "limit" => ->(r) { r.limit(2) },
}
writes.each do |name, write|
  got, want = write.(fresh.()), write.(fresh.().tap(&:own_lists))
  raise "FAILED: #{name} on a new relation holds #{lists.(got).inspect}, want #{lists.(want).inspect}" unless lists.(got) == lists.(want)
  raise "FAILED: #{name} on a new relation reads #{got.to_sql}, want #{want.to_sql}" unless got.to_sql == want.to_sql
  raise "FAILED: #{name} wrote in the next relation's lists: #{lists.(fresh.()).inspect}" unless lists.(fresh.()).all?(&:empty?)
end
raise "FAILED: a list every new relation shares can be written" unless lists.(fresh.()).all?(&:frozen?)
found = [fresh.().exists?(5), fresh.().find_by(id: 1), fresh.().second_to_last, fresh.().to_a]
raise "FAILED: the finders on a new relation: #{found.inspect}" unless found == [false, nil, nil, []]
puts "new relation ok"
"##;

/// A page builds about ten relations, each with twelve lists it mostly never writes.
#[test]
fn a_new_relation_makes_no_list_before_it_writes_one() {
    emit_and_run::real_blog().run_ruby(NEW).assert_passes();
}
