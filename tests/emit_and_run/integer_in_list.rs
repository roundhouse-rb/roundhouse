//! `where(col: ids)` and every preload write an IN list through
//! `integer_list_predicate`, Rails' HomogeneousIn: each value cast and
//! range-checked against the column's limit (an IntegerKeyCast per value),
//! dropped when it cannot bind. On CRuby a list of plain Integers inside
//! the limit is written as given, and anything else takes the shared walk.
//! The SQL is the shared walk's for every list, at limits 4 and 8, with nil,
//! Ranges, Strings, Floats, booleans and the values on each side of both
//! limits; a list of 40 plain ids casts none of them.

use super::emit_and_run;

#[test]
fn a_list_of_plain_integers_is_written_without_casting_each_one() {
    emit_and_run::real_blog()
        .run_ruby(
            r##"
rel = Article.all
# The shared walk, kept under another name where the CRuby list replaces it.
shared = rel.respond_to?(:rh_shared_integer_list_predicate) ? :rh_shared_integer_list_predicate : :integer_list_predicate
edges = [0, 1, -1, 2**31 - 1, 2**31, -2**31, -2**31 - 1, 2**63 - 1, 2**63, -2**63, -2**63 - 1, 2**70]
others = [nil, 1..3, "4", "x", 2.5, true, false]
rng = Random.new(5)
lists = edges.map { |e| [e] } + [edges, [5, 2**31], [2**31, 2**31 + 1], [], [nil], [1, nil], [1, 1, 2]]
2000.times do
  pool = rng.rand(3).zero? ? edges + others : edges
  lists << Array.new(rng.rand(0..6)) { pool[rng.rand(pool.length)] }
end
checked = 0
lists.each do |vals|
  [4, 8].each do |limit|
    want = rel.public_send(shared, "\"articles\".\"id\"", vals, limit)
    got = rel.integer_list_predicate("\"articles\".\"id\"", vals, limit)
    raise "#{vals.inspect} at limit #{limit}: #{got.inspect}, shared #{want.inspect}" unless got == want
    checked += 1
  end
end

casts = 0
tp = TracePoint.new(:call) { |t| casts += 1 if t.method_id == :parse && t.defined_class == ActiveRecord::IntegerKeyCast.singleton_class }
ids = (1..40).to_a
tp.enable { rel.integer_list_predicate("\"articles\".\"id\"", ids, 8) }
raise "a list of 40 plain ids cast #{casts} of them, want 0" unless casts.zero?
# Both ends of each limit are plain values too.
tp.enable do
  rel.integer_list_predicate("\"articles\".\"id\"", [-2**31, 2**31 - 1], 4)
  rel.integer_list_predicate("\"articles\".\"id\"", [-2**63, 2**63 - 1], 8)
end
raise "the values at the ends of the limits were cast #{casts} times, want 0" unless casts.zero?
puts "ok #{checked}"
"##,
        )
        .assert_passes();
}
