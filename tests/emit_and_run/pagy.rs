//! The pagy gem (43.6.2) on real-blog: `@pagy, @articles = pagy(scope,
//! limit: 2)` over a seeded table, the nav and info markup in the view,
//! and the app's 404-past-the-end concern, run through the dispatcher.
//!
//! Every expected string is what the REAL gem produced for the same call:
//! `tests/pagy_oracle/oracle.rb` drives pagy 43.6.2 on ActiveRecord +
//! sqlite and Rack 3.2.7 (the versions EngineeredAt's Gemfile.lock pins)
//! and prints `tests/pagy_oracle/cases.jsonl`, one object per call: the
//! count, request path and query, `limit:`, and what came back (the
//! readers, `series_nav`, `info_tag`, the records' ids).

use super::emit_and_run;
use super::pagy_multi_model_app;

const CASES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/pagy_oracle/cases.jsonl");
const CASES_43_6_2_EXTRA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/pagy_oracle/cases_43_6_2_extra.jsonl");
const CASES_43_7_1: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/pagy_oracle/cases_43_7_1.jsonl");
const CASES_43_8_8: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/pagy_oracle/cases_43_8_8.jsonl");

/// EngineeredAt's `Pagination` concern, as written.
const PAGINATION: &str = "module Pagination
  extend ActiveSupport::Concern

  module BoundsCheck
    def pagy(collection, **vars)
      pagy, records = super
      raise ActiveRecord::RecordNotFound if pagy.page > pagy.last

      [pagy, records]
    end
  end

  included do
    include Pagy::Method
    prepend BoundsCheck

    rescue_from Pagy::OptionError do
      raise ActiveRecord::RecordNotFound
    end
  end
end
";

/// real-blog with pagy locked, `ArticlesController#index` paginating
/// `Article.order(:id)` (`pagy_call` is the call, e.g. `pagy(scope,
/// limit: 2)`), the nav and info in the index view, and optionally the
/// app's `Pagination` concern.
fn app(pagy_call: &str, with_concern: bool) -> emit_and_run::Overlay {
    let overlay = emit_and_run::real_blog()
        .edit(
            "Gemfile.lock",
            "    debug (1.11.1)\n",
            "    pagy (43.6.2)\n      json\n      yaml\n    debug (1.11.1)\n",
        )
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  pagy (~> 43.0)\n")
        .edit(
            "app/controllers/articles_controller.rb",
            "@articles = Article.includes(:comments).order(created_at: :desc)",
            &format!("scope = Article.order(:id)\n    @pagy, @articles = {pagy_call}"),
        )
        .edit(
            "app/views/articles/index.html.erb",
            "    <% end %>\n  </div>\n</div>",
            "    <% end %>\n  </div>\n  <% if @pagy.last > 1 %>\n    <div id=\"nav\"><%== @pagy.series_nav %></div>\n  <% end %>\n  <div id=\"info\"><%== @pagy.info_tag %></div>\n</div>",
        );
    if with_concern {
        overlay
            .write("app/controllers/concerns/pagination.rb", PAGINATION)
            .edit(
                "app/controllers/application_controller.rb",
                "class ApplicationController < ActionController::Base\n",
                "class ApplicationController < ActionController::Base\n  include Pagination\n",
            )
    } else {
        overlay
    }
}

/// Ruby helpers shared by the scripts: the oracle's cases, a GET through
/// the dispatcher, and the part of the body between a div's tags.
const HELPERS: &str = r##"
require "json"
CASES = File.readlines("__CASES__").map { |l| JSON.parse(l) }
def get(path, query)
  status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => query, "rack.input" => StringIO.new(""))
  [status, body.join]
end
def div(body, id)
  m = body.match(%r{<div id="#{id}">(.*?)</div>}m)
  m && m[1]
end
def titles(body)
  body.scan(/>(Post \d+)</).flatten
end
def seed(n)
  Article.delete_all
  n.times { |i| Article.create!(title: "Post #{i + 1}", body: "body number #{i + 1} is long enough") }
end
def case_for(count, query, limit)
  CASES.find { |c| c["count"] == count && c["path"] == "/articles" && c["query"] == query && c["opts"] == (limit ? { "limit" => limit } : {}) } or raise "no oracle case for #{count} #{query.inspect} #{limit.inspect}"
end
"##;

fn script(body: &str) -> String {
    format!("{}\n{}", HELPERS.replace("__CASES__", CASES), body)
}

/// 7 rows, `limit: 2`: pages 1 to 4 are the gem's markup byte for byte and
/// hold the right rows; a page past the end is a 404 (the app's
/// `BoundsCheck`, prepended on the gem's `pagy` through `super`); a
/// `page` that is not a positive integer reads as 1, as the gem reads it.
#[test]
fn pages_nav_and_the_404_past_the_end() {
    app("pagy(scope, limit: 2)", true)
        .run_ruby(&script(
            r##"
seed(7)
rows = {
  nil => ["Post 1", "Post 2"], "1" => ["Post 1", "Post 2"], "2" => ["Post 3", "Post 4"],
  "3" => ["Post 5", "Post 6"], "4" => ["Post 7"],
}
rows.each do |page, want|
  query = page ? "page=#{page}" : ""
  status, body = get("/articles", query)
  raise "GET /articles?#{query} answered #{status}" unless status == 200
  raise "page #{page.inspect}: rows #{titles(body).inspect}, want #{want.inspect}" unless titles(body) == want
  oracle = case_for(7, query, 2)
  raise "page #{page.inspect}: nav\n#{div(body, "nav")}\nwant\n#{oracle["series_nav"]}" unless div(body, "nav") == oracle["series_nav"]
  raise "page #{page.inspect}: info\n#{div(body, "info")}\nwant\n#{oracle["info_tag"]}" unless div(body, "info") == oracle["info_tag"]
end

# other query pairs ride along, in order, with `page` replaced in place
status, body = get("/articles", "sort=top&page=2")
oracle = case_for(7, "sort=top&page=2", 2)
raise "sort=top: #{div(body, "nav")}" unless status == 200 && div(body, "nav") == oracle["series_nav"]
status, body = get("/articles", "page=3&sort=top")
oracle = case_for(7, "page=3&sort=top", 2)
raise "page=3&sort=top: #{div(body, "nav")}" unless status == 200 && div(body, "nav") == oracle["series_nav"]

# past the end: the gem alone answers an empty page (see the next test);
# the app's concern turns it into RecordNotFound, a 404
%w[page=5 page=9999].each do |query|
  status, = get("/articles", query)
  raise "GET /articles?#{query} answered #{status}, want 404" unless status == 404
end

# not a positive integer: page 1, as `String#to_i` and the floor read it
["page=0", "page=-3", "page=abc", "page="].each do |query|
  status, body = get("/articles", query)
  raise "GET /articles?#{query} answered #{status}" unless status == 200 && titles(body) == ["Post 1", "Post 2"]
end
status, body = get("/articles", "page=3abc")
raise "page=3abc answered #{status}" unless status == 200 && titles(body) == ["Post 5", "Post 6"]
puts "PASS"
"##,
        ))
        .assert_passes();
}

/// Without the app's concern, a page past the end is what the gem
/// answers: an EMPTY page with `previous` pointing at the last page, and
/// the nav and info the gem renders for it.
#[test]
fn the_gem_alone_serves_an_empty_page_past_the_end() {
    app("pagy(scope, limit: 2)", false)
        .run_ruby(&script(
            r##"
seed(7)
status, body = get("/articles", "page=5")
raise "answered #{status}" unless status == 200
raise "rows #{titles(body).inspect}" unless titles(body) == []
oracle = case_for(7, "page=5", 2)
raise "nav\n#{div(body, "nav")}\nwant\n#{oracle["series_nav"]}" unless div(body, "nav") == oracle["series_nav"]
raise "info #{div(body, "info")}" unless div(body, "info") == oracle["info_tag"]
puts "PASS"
"##,
        ))
        .assert_passes();
}

/// No `limit:` is the gem's default of 20: 45 rows are three pages, the
/// last holding 5.
#[test]
fn the_default_limit_is_twenty() {
    app("pagy(scope)", true)
        .run_ruby(&script(
            r##"
seed(45)
{ "" => 20, "page=2" => 20, "page=3" => 5 }.each do |query, n|
  status, body = get("/articles", query)
  raise "GET /articles?#{query} answered #{status}" unless status == 200
  raise "#{query}: #{titles(body).length} rows, want #{n}" unless titles(body).length == n
  oracle = case_for(45, query, nil)
  raise "#{query}: nav #{div(body, "nav")}" unless div(body, "nav") == oracle["series_nav"]
  raise "#{query}: info #{div(body, "info")}" unless div(body, "info") == oracle["info_tag"]
end
status, = get("/articles", "page=4")
raise "page=4 answered #{status}, want 404" unless status == 404
puts "PASS"
"##,
        ))
        .assert_passes();
}

/// Every call the oracle recorded, against `Pagy` directly: the paginator
/// state, `series_nav` and `info_tag` equal the gem's, including the
/// deep pages with gaps, a page past the end, and the query strings the
/// links have to carry (repeated keys, `+`, escapes, non-ASCII). A key
/// with `[`/`]` (a nested parameter) is refused by name, and a malformed
/// `%` escape raises where Rack answers 400.
#[test]
fn the_oracle_matrix() {
    app("pagy(scope, limit: 2)", true)
        .run_ruby(&script(
            r##"
checked = 0
CASES.each do |c|
  opts = c["opts"]
  next unless opts.keys - ["limit"] == []   # `page:` etc. are refused at analysis
  limit = opts["limit"] || 20
  query = c["query"]
  if c["error"]
    begin
      Pagy.new(c["count"], Pagy.page_param(query), limit, c["path"], query)
      raise "#{query.inspect}: the gem raised #{c["error"]}, this did not"
    rescue ArgumentError
    end
    next
  end
  if query =~ /[\[\]]|%5[bBdD]/
    begin
      Pagy.new(c["count"], Pagy.page_param(query), limit, c["path"], query)
      raise "#{query.inspect}: a nested parameter was linked"
    rescue NotImplementedError
    end
    next
  end
  pagy = Pagy.new(c["count"], Pagy.page_param(query), limit, c["path"], query)
  got = { "page" => pagy.page, "limit" => pagy.limit, "last" => pagy.last, "total" => pagy.count,
          "offset" => pagy.offset, "from" => pagy.from, "to" => pagy.to,
          "previous" => pagy.previous, "next" => pagy.next,
          "series_nav" => pagy.series_nav, "info_tag" => pagy.info_tag }
  got.each do |key, value|
    raise "#{c["count"]} #{c["path"]}?#{query} limit #{limit}: #{key}\n got #{value.inspect}\nwant #{c[key].inspect}" unless value == c[key]
  end
  checked += 1
end
raise "only #{checked} cases checked" unless checked > 60
puts "PASS #{checked}"
"##,
        ))
        .assert_passes();
}

/// `items: 5` is not an option pagy 43 reads: the page size is the
/// default 20, whatever the number (checked against the gem, which
/// answers `limit` 20 and 20 rows for `items: 50`).
#[test]
fn items_is_ignored_as_the_gem_ignores_it() {
    app("pagy(scope, items: 5)", false)
        .run_ruby(&script(
            r##"
seed(25)
status, body = get("/articles", "")
raise "answered #{status}" unless status == 200
raise "#{titles(body).length} rows, want 20" unless titles(body).length == 20
status, body = get("/articles", "page=2")
raise "page 2 has #{titles(body).length} rows, want 5" unless titles(body).length == 5
puts "PASS"
"##,
        ))
        .assert_passes();
}

/// Real-blog with a configurable locked Pagy 43 version, controller body,
/// optional initializer, and optional Pagination concern header.
fn app_v43(
    version: &str,
    pagy_call: &str,
    initializer: Option<&str>,
    wrapper_header: Option<&str>,
) -> emit_and_run::Overlay {
    let mut overlay = emit_and_run::real_blog()
        .edit(
            "Gemfile.lock",
            "    debug (1.11.1)\n",
            &format!("    pagy ({version})\n      json\n      yaml\n    debug (1.11.1)\n"),
        )
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  pagy (~> 43.0)\n")
        .edit(
            "app/controllers/articles_controller.rb",
            "@articles = Article.includes(:comments).order(created_at: :desc)",
            &format!("scope = Article.order(:id)\n    @pagy, @articles = {pagy_call}"),
        )
        .edit(
            "app/views/articles/index.html.erb",
            "    <% end %>\n  </div>\n</div>",
            "    <% end %>\n  </div>\n  <% if @pagy.last > 1 %>\n    <div id=\"nav\"><%== @pagy.series_nav %></div>\n  <% end %>\n  <div id=\"info\"><%== @pagy.info_tag %></div>\n</div>",
        );
    if let Some(init) = initializer {
        overlay = overlay.write("config/initializers/pagy.rb", init);
    }
    if let Some(header) = wrapper_header {
        let concern = format!(
            "module Pagination\n  extend ActiveSupport::Concern\n\n  module BoundsCheck\n    def pagy({header})\n      pagy, records = super\n      raise ActiveRecord::RecordNotFound if pagy.page > pagy.last\n\n      [pagy, records]\n    end\n  end\n\n  included do\n    include Pagy::Method\n    prepend BoundsCheck\n\n    rescue_from Pagy::OptionError do\n      raise ActiveRecord::RecordNotFound\n    end\n  end\nend\n"
        );
        overlay = overlay
            .write("app/controllers/concerns/pagination.rb", &concern)
            .edit(
                "app/controllers/application_controller.rb",
                "class ApplicationController < ActionController::Base\n",
                "class ApplicationController < ActionController::Base\n  include Pagination\n",
            );
    }
    overlay
}

fn extended_oracle_script(cases_path: &str, expect_clamp: bool, expect_floor: bool) -> String {
    format!(
        r##"
require "json"
raise "clamp_offset mismatch: got #{{Pagy.clamp_offset.inspect}}" unless Pagy.clamp_offset == {expect_clamp}
raise "floor_countless_page mismatch: got #{{Pagy.floor_countless_page.inspect}}" unless Pagy.floor_countless_page == {expect_floor}

def decode_opt(v)
  if v.is_a?(Hash) && v.key?("__special__")
    case v["__special__"]
    when "NaN" then Float::NAN
    when "Infinity" then Float::INFINITY
    when "-Infinity" then -Float::INFINITY
    else raise "unknown special: #{{v.inspect}}"
    end
  else
    v
  end
end

def seed_articles(n)
  Article.delete_all
  n.times do |i|
    Article.create!(title: "Post #{{i + 1}}", body: "body number #{{i + 1}} is long enough")
  end
end

def seed_grouped
  Article.delete_all
  # 5 categories matching oracle_extended.rb: c0 (3), c1 (2), c2 (1 - filtered out), c3 (4), c4 (2)
  cats = %w[c0 c1 c2 c3 c4 c0 c3 c1 c3 c0 c4 c3]
  cats.each_with_index do |cat, idx|
    Article.create!(title: cat, body: "body number #{{idx + 1}} is long enough")
  end
end

CASES = File.readlines({cases_path:?}).map {{ |l| JSON.parse(l) }}
checked = 0
CASES.each_with_index do |c, idx|
  Pagy.default_limit = c["options_limit"].nil? ? 20 : c["options_limit"]
  ctrl = ActionController::Base.new
  ctrl.request_path = c["path"]
  ctrl.query_string = c["query"]
  opts = {{}}
  c["opts"].each {{ |k, v| opts[k.to_sym] = decode_opt(v) }}

  collection = case c["collection"]
  when "array"
    (1..c["count"]).to_a
  when "relation"
    seed_articles(c["count"])
    Article.order(:id)
  when "grouped"
    seed_grouped
    Article.select("title, MAX(id) AS latest_id").group(:title).having("COUNT(*) >= 2").order("latest_id DESC")
  else
    raise "unknown collection #{{c["collection"]}}"
  end

  begin
    pagy, records = case c["kind"]
    when "implicit"
      opts.empty? ? ctrl.pagy(collection) : ctrl.pagy(collection, opts)
    when "offset"
      opts.empty? ? ctrl.pagy(:offset, collection) : ctrl.pagy(:offset, collection, opts)
    when "countless"
      opts.empty? ? ctrl.pagy(:countless, collection) : ctrl.pagy(:countless, collection, opts)
    else
      raise "unknown kind #{{c["kind"]}}"
    end
    # Force SQL execution for lazy relations (e.g. MAX_OFFSET checks).
    ids = case c["collection"]
    when "array"
      records
    when "grouped"
      records.to_a.map(&:title)
    else
      # Articles start at auto-increment id; normalize to 1..count indices matching oracle ids.
      first_id = Article.order(:id).first&.id
      records.to_a.map {{ |r| r.id - first_id + 1 }}
    end
  rescue StandardError => e
    if c["error"]
      raise "case ##{{idx}} (#{{c["kind"]}} #{{c["collection"]}} q=#{{c["query"].inspect}} opts=#{{c["opts"].inspect}}): raised #{{e.class.name}} (#{{e.message}}), want #{{c["error"]}}" unless e.class.name == c["error"]
      checked += 1
      next
    end
    raise "case ##{{idx}} (#{{c["kind"]}} #{{c["collection"]}} q=#{{c["query"].inspect}} opts=#{{c["opts"].inspect}}): unexpected #{{e.class.name}}: #{{e.message}}"
  end

  raise "case ##{{idx}}: expected error #{{c["error"]}}, but succeeded" if c["error"]

  got = {{
    "page" => pagy.page,
    "limit" => pagy.limit,
    "last" => pagy.last,
    "total" => pagy.count,
    "offset" => pagy.offset,
    "from" => pagy.from,
    "to" => pagy.to,
    "previous" => pagy.previous,
    "next" => pagy.next,
    "ids" => ids,
    "series_nav" => pagy.series_nav,
    "info_tag" => pagy.info_tag,
  }}
  got.each do |key, value|
    unless value == c[key]
      raise "case ##{{idx}} (v#{{c["pagy_version"]}} #{{c["kind"]}} #{{c["collection"]}} count=#{{c["count"]}} q=#{{c["query"].inspect}} opt_lim=#{{c["options_limit"].inspect}} opts=#{{c["opts"].inspect}}): #{{key}}\n got #{{value.inspect}}\nwant #{{c[key].inspect}}"
    end
  end
  checked += 1
end
raise "only #{{checked}} cases checked" unless checked == CASES.length && checked >= 140
puts "PASS #{{checked}}"
"##
    )
}

/// Every case recorded directly from real pagy 43.6.2 (`clamp=false, floor=false`),
/// 43.7.1 (`clamp=true, floor=false`), and 43.8.8 (`clamp=true, floor=true`):
/// `:countless`, `:offset` on Array/Relation/grouped `count_over: true`,
/// `Pagy::OPTIONS[:limit]`, Bignum/Float overflow, and exact error classes.
#[test]
fn extended_oracle_matrix_across_all_three_version_boundaries() {
    for (version, cases_path, clamp, floor) in [
        ("43.6.2", CASES_43_6_2_EXTRA, false, false),
        ("43.7.1", CASES_43_7_1, true, false),
        ("43.8.8", CASES_43_8_8, true, true),
    ] {
        app_v43(version, "pagy(scope, limit: 2)", None, None)
            .run_ruby(&extended_oracle_script(cases_path, clamp, floor))
            .assert_passes();
    }
}

/// `Pagy::OPTIONS[:limit] = 10` + `Pagy::OPTIONS.freeze`: omitted `limit:`
/// returns 10 rows per page; explicit `limit: nil` resets to the gem's
/// `DEFAULT_LIMIT` (20), NOT 10.
#[test]
fn options_limit_applies_to_omitted_limit_while_explicit_limit_nil_uses_twenty() {
    app_v43(
        "43.8.8",
        "pagy(scope)",
        Some("Pagy::OPTIONS[:limit] = 10\nPagy::OPTIONS.freeze\n"),
        Some("*args, **vars"),
    )
    .run_ruby(&script(
        r##"
seed(25)
{ "" => 10, "page=2" => 10, "page=3" => 5 }.each do |q, want|
  status, body = get("/articles", q)
  raise "omitted limit #{q.inspect}: status #{status}, rows #{titles(body).length}" unless status == 200 && titles(body).length == want
end
status, = get("/articles", "page=4")
raise "page=4 answered #{status}, want 404" unless status == 404

# Explicit `limit: nil`, `limit: false`, `limit: ""` reset to 20 (DEFAULT_LIMIT).
ctrl = ActionController::Base.new
ctrl.request_path = "/articles"
ctrl.query_string = ""
[nil, false, ""].each do |lim|
  p, recs = ctrl.pagy(Article.order(:id), { limit: lim })
  raise "limit: #{lim.inspect}: got limit #{p.limit}, rows #{recs.to_a.length}" unless p.limit == 20 && recs.to_a.length == 20
end
puts "PASS"
"##,
    ))
    .assert_passes();
}

/// `pagy(:countless, scope)` runs zero `COUNT(*)` SQL queries, renders
/// `page=N+LAST` links and `"Page X of Y"` / `"No items found"`, and works
/// cleanly with forwarding `BoundsCheck` wrappers (`*args, **vars`, `*, **`,
/// and `...`).
#[test]
fn countless_skips_count_query_and_works_with_forwarding_wrappers() {
    for header in ["*args, **vars", "*, **", "..."] {
        app_v43("43.8.8", "pagy(:countless, scope, limit: 2)", None, Some(header))
            .run_ruby(&script(
                r##"
seed(7)
queries = []
adapter = ActiveRecord.adapter
orig = adapter.method(:select_rows)
adapter.define_singleton_method(:select_rows) do |sql, *a, **kw|
  queries << sql
  orig.call(sql, *a, **kw)
end

begin
  status, body = get("/articles", "")
  raise "page 1 status #{status}" unless status == 200
  raise "page 1 rows #{titles(body).inspect}" unless titles(body) == ["Post 1", "Post 2"]
  raise "expected no COUNT query, saw: #{queries.inspect}" if queries.any? { |q| q.match?(/COUNT\s*\(/i) }
  raise "page 1 nav #{div(body, "nav").inspect}" unless div(body, "nav").include?("page=2+2")
  raise "page 1 info #{div(body, "info").inspect}" unless div(body, "info") == %(<span class="pagy info">Page 1 of 2</span>)

  status, body = get("/articles", "page=4+4")
  raise "page 4 status #{status}" unless status == 200
  raise "page 4 rows #{titles(body).inspect}" unless titles(body) == ["Post 7"]

  status, = get("/articles", "page=5")
  raise "page 5 status #{status}, want 404" unless status == 404

  Article.delete_all
  status, body = get("/articles", "")
  raise "empty status #{status}" unless status == 200
  raise "empty info #{div(body, "info").inspect}" unless div(body, "info") == %(<span class="pagy info">No items found</span>)
ensure
  adapter.define_singleton_method(:select_rows) { |*a, **kw| orig.call(*a, **kw) }
end
puts "PASS"
"##,
            ))
            .assert_passes();
    }
}

/// `pagy(:offset, grouped, limit: 2, count_over: true)` with `HAVING` and
/// aliased `ORDER BY` counts groups accurately; grouped relations combined
/// with `.limit`, `.offset`, or `.distinct` honestly raise
/// `NotImplementedError`.
#[test]
fn count_over_grouped_relation_and_refusal_guard() {
    app_v43(
        "43.8.8",
        "pagy(:offset, scope, limit: 2, count_over: true)",
        None,
        None,
    )
    .run_ruby(
        r##"
Article.delete_all
%w[c0 c1 c2 c3 c4 c0 c3 c1 c3 c0 c4 c3].each_with_index do |cat, idx|
  Article.create!(title: cat, body: "body number #{idx + 1} is long enough")
end

ctrl = ActionController::Base.new
ctrl.request_path = "/articles"
ctrl.query_string = "page=1"
grouped = Article.select("title, MAX(id) AS latest_id").group(:title).having("COUNT(*) >= 2").order("latest_id DESC")
p1, r1 = ctrl.pagy(:offset, grouped, { limit: 2, count_over: true })
raise "p1 count=#{p1.count} last=#{p1.last} titles=#{r1.to_a.map(&:title).inspect}" unless p1.count == 4 && p1.last == 2 && r1.to_a.map(&:title) == %w[c3 c4]

ctrl.query_string = "page=2"
p2, r2 = ctrl.pagy(:offset, grouped, { limit: 2, count_over: true })
raise "p2 titles=#{r2.to_a.map(&:title).inspect}" unless p2.count == 4 && r2.to_a.map(&:title) == %w[c0 c1]

# Grouped + limit / offset / distinct must raise NotImplementedError under count_over: true.
[
  ["limit", grouped.limit(3)],
  ["offset", grouped.offset(1)],
  ["distinct", Article.group(:title).distinct],
].each do |label, bad_scope|
  raised = false
  begin
    ctrl.pagy(:offset, bad_scope, { limit: 2, count_over: true })
  rescue NotImplementedError
    raised = true
  end
  raise "count_over on grouped+#{label} did not raise NotImplementedError" unless raised
end
puts "PASS"
"##,
    )
    .assert_passes();
}

/// Array pagination with an expression `limit:` constant (`OPTIONS_PAGE_SIZE`),
/// dynamic `page:` option, CRuby overlay parity (`1e20`, `FloatDomainError`,
/// `MAX_OFFSET` on `:offset` vs `:countless`), and `Pagy::OptionError`
/// rescued as 404. Also checks `pagy_cruby.rb` leaves non-pagy and pagy 9 apps
/// untouched.
#[test]
fn array_pagination_expression_limit_option_error_and_overlay_guards() {
    let overlay = emit_and_run::real_blog()
        .edit(
            "Gemfile.lock",
            "    debug (1.11.1)\n",
            "    pagy (43.8.8)\n      json\n      yaml\n    debug (1.11.1)\n",
        )
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  pagy (~> 43.0)\n")
        .write(
            "app/controllers/concerns/pagination.rb",
            "module Pagination\n  extend ActiveSupport::Concern\n\n  included do\n    include Pagy::Method\n    rescue_from Pagy::OptionError do\n      head :not_found\n    end\n  end\nend\n",
        )
        .edit(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\n",
            "class ApplicationController < ActionController::Base\n  include Pagination\n",
        )
        .edit(
            "app/controllers/articles_controller.rb",
            "class ArticlesController < ApplicationController\n",
            "class ArticlesController < ApplicationController\n  OPTIONS_PAGE_SIZE = 3\n",
        )
        .edit(
            "app/controllers/articles_controller.rb",
            "@articles = Article.includes(:comments).order(created_at: :desc)",
            "list = Article.order(:id).to_a\n    lim = params[:lim].present? ? params[:lim].to_i : OPTIONS_PAGE_SIZE\n    @pagy, @articles = pagy(:offset, list, limit: lim, page: params[:pg])",
        )
        .edit(
            "app/views/articles/index.html.erb",
            "    <% end %>\n  </div>\n</div>",
            "    <% end %>\n  </div>\n  <div id=\"info\"><%== @pagy.info_tag %></div>\n</div>",
        );

    overlay
        .run_ruby(&script(
            r##"
seed(7)
status, body = get("/articles", "pg=2")
raise "array page 2: #{status} #{titles(body).inspect}" unless status == 200 && titles(body) == ["Post 4", "Post 5", "Post 6"]

status, body = get("/articles", "pg=9")
raise "array out-of-range: #{status} #{titles(body).inspect}" unless status == 200 && titles(body) == []

# Dynamic limit: 0 and page: "abc" raise Pagy::OptionError -> rescued as 404.
%w[lim=0 pg=abc].each do |q|
  status, = get("/articles", q)
  raise "#{q}: status #{status}, want 404" unless status == 404
end

# CRuby overlay checks: 1e20, FloatDomainError, MAX_OFFSET :offset vs :countless.
ctrl = ActionController::Base.new
ctrl.request_path = "/items"
ctrl.query_string = ""
p_big, r_big = ctrl.pagy(:offset, (1..7).to_a, { limit: 2, page: 1e20 })
raise "1e20 mismatch: page=#{p_big.page} offset=#{p_big.offset} r=#{r_big.inspect}" unless p_big.page == 100000000000000000000 && p_big.offset == 7 && r_big == []

[Float::NAN, Float::INFINITY, -Float::INFINITY].each do |bad|
  raised = false
  begin
    ctrl.pagy(:offset, (1..7).to_a, { limit: 2, page: bad })
  rescue FloatDomainError
    raised = true
  end
  raise "#{bad} did not raise FloatDomainError" unless raised
end

p_max, r_max = ctrl.pagy(:offset, Article.order(:id), { limit: 9223372036854775807 })
raise "MAX_OFFSET :offset failed: #{p_max.limit} #{r_max.to_a.length}" unless p_max.limit == 9223372036854775807 && r_max.to_a.length == 7

raised_si = false
begin
  ctrl.pagy(:countless, Article.order(:id), { limit: 9223372036854775807 })
rescue ActiveRecord::StatementInvalid
  raised_si = true
end
raise "MAX_OFFSET :countless did not raise ActiveRecord::StatementInvalid" unless raised_si
puts "PASS"
"##,
        ))
        .assert_passes();

    // Non-pagy app: pagy_cruby.rb guard leaves `Pagy` completely undefined.
    emit_and_run::real_blog()
        .run_ruby(r#"raise "Pagy leaked into non-pagy app" if defined?(Pagy); puts "PASS""#)
        .assert_passes();

    // Pagy 9 app: pagy_cruby.rb guard leaves pagy 9 untouched (no `parse_overflow_int`).
    emit_and_run::real_blog()
        .edit("Gemfile.lock", "    debug (1.11.1)\n", "    pagy (9.3.5)\n    debug (1.11.1)\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  pagy\n")
        .run_ruby(
            r#"raise "pagy 9 missing Pagy" unless defined?(Pagy); raise "pagy_cruby leaked into pagy 9" if Pagy.respond_to?(:parse_overflow_int); puts "PASS""#,
        )
        .assert_passes();
}

/// `has_many` association readers return `UnloadedCollectionProxy` (when unloaded)
/// or `CollectionProxy < Array` (when loaded/preloaded) on CRuby. `Pagy.coerce_collection`
/// unwraps both via `#_relation` so both implicit `pagy(article.comments, ...)` and
/// explicit `pagy(:offset, article.comments, ...)` paginate via SQL cleanly.
#[test]
fn has_many_unloaded_and_loaded_proxies_paginate_via_sql() {
    for (label, controller_setup) in [
        (
            "unloaded_implicit",
            "@pagy, @page_comments = pagy(@article.comments, limit: 2)",
        ),
        (
            "unloaded_explicit",
            "@pagy, @page_comments = pagy(:offset, @article.comments, limit: 2)",
        ),
        (
            "loaded_implicit",
            "@article.comments.to_a\n    @pagy, @page_comments = pagy(@article.comments, limit: 2)",
        ),
        (
            "preloaded_explicit",
            "preloaded = Article.includes(:comments).find(@article.id)\n    @pagy, @page_comments = pagy(:offset, preloaded.comments, limit: 2)",
        ),
    ] {
        let run = emit_and_run::real_blog()
            .edit(
                "Gemfile.lock",
                "    debug (1.11.1)\n",
                "    pagy (43.8.8)\n      json\n      yaml\n    debug (1.11.1)\n",
            )
            .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  pagy (~> 43.0)\n")
            .edit(
                "app/controllers/articles_controller.rb",
                "  def show\n  end\n",
                &format!("  def show\n    {controller_setup}\n  end\n"),
            )
            .edit(
                "app/views/articles/show.html.erb",
                "<hr class=\"my-8\">\n",
                "<hr class=\"my-8\">\n<div id=\"page\"><%= @page_comments.map(&:commenter).join(\",\") %>|<%= @pagy.count %>|<%= @pagy.pages %>|<%= @pagy.page %></div>\n",
            )
            .run_ruby(&format!(
                r##"
Comment.delete_all
Article.delete_all
a = Article.create!(title: "One", body: "body number one is long enough")
b = Article.create!(title: "Two", body: "body number two is long enough")
5.times {{ |i| Comment.create!(article_id: a.id, commenter: "c#{{i + 1}}", body: "x") }}
2.times {{ |i| Comment.create!(article_id: b.id, commenter: "other#{{i + 1}}", body: "x") }}
fetch_page = ->(q) do
  status, _h, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/articles/#{{a.id}}", "QUERY_STRING" => q, "rack.input" => StringIO.new(""))
  raise "{label} q=#{{q.inspect}}: status #{{status}}" unless status == 200
  body.join[%r{{<div id="page">(.*?)</div>}}m, 1]
end
raise "{label} p1: #{{fetch_page.("").inspect}}" unless fetch_page.("") == "c1,c2|5|3|1"
raise "{label} p2: #{{fetch_page.("page=2").inspect}}" unless fetch_page.("page=2") == "c3,c4|5|3|2"
raise "{label} p3: #{{fetch_page.("page=3").inspect}}" unless fetch_page.("page=3") == "c5|5|3|3"
raise "{label} p4: #{{fetch_page.("page=4").inspect}}" unless fetch_page.("page=4") == "|5|3|4"
puts "PASS {label}"
"##
            ));
        run.assert_passes();
    }
}

/// Widened Pagy 43 app shared by `the_paginator_on_native_ruby` and
/// `the_paginator_on_spinel`:
/// - `Pagy::OPTIONS[:limit] = 10` + `.freeze`
/// - `Pagination::BoundsCheck` forwarding wrapper (`*args, **vars` + `zsuper`)
/// - `ArticlesController#index` calling `pagy(:countless, scope, limit: 2)`
/// - `ArticlesController#show` calling implicit `pagy(@article.comments, limit: 2)`
///   (exercises `Base#pagy`'s non-Symbol `else` branch and the `Array` path that
///   Spinel's `has_many` readers take)
fn spinel_pagy43_app() -> emit_and_run::Overlay {
    app_v43(
        "43.8.8",
        "pagy(:countless, scope, limit: 2)",
        Some("Pagy::OPTIONS[:limit] = 10\nPagy::OPTIONS.freeze\n"),
        Some("*args, **vars"),
    )
    .edit(
        "app/controllers/articles_controller.rb",
        "  def show\n  end\n",
        "  def show\n    @pagy, @page_comments = pagy(@article.comments, limit: 2)\n  end\n",
    )
    .edit(
        "app/views/articles/show.html.erb",
        "<hr class=\"my-8\">\n",
        "<hr class=\"my-8\">\n<div id=\"comments-page\"><%= @page_comments.map(&:commenter).join(\",\") %>|<%= @pagy.count %>|<%= @pagy.pages %>|<%= @pagy.page %></div>\n",
    )
}

/// Spinel-compatible paginator assertions (matching `pagy9::the_paginator_on_spinel`
/// and `yield_partial_render.rs`'s direct `process_action` dispatch):
/// exercises `Pagy`, standalone `Pagy::Countless` (including lexical `OptionError`
/// lookup), `Pagy.default_limit`/`clamp_offset`/`floor_countless_page`, both
/// `Base#pagy` branches (explicit `:countless` on a relation and implicit `:offset`
/// on `@article.comments`), and the `(*args, **vars)` `BoundsCheck` forwarding
/// wrapper + out-of-range `ActiveRecord::RecordNotFound`.
const SPINEL_ASSERTIONS: &str = r##"
def expect(label, got, want)
  raise "#{label}: got #{got.inspect}, want #{want.inspect}" unless got == want
end

expect("clamp_offset", Pagy.clamp_offset, true)
expect("floor_countless_page", Pagy.floor_countless_page, true)
expect("default_limit", Pagy.default_limit, 10)

p = Pagy.new(7, 2, 2, "/articles", "sort=top&page=2")
expect("offset state", [p.page, p.limit, p.count, p.last, p.offset, p.from, p.to, p.previous, p.next], [2, 2, 7, 4, 2, 3, 4, 1, 3])
expect("offset info", p.info_tag, %(<span class="pagy info">Displaying items 3-4 of 7 in total</span>))
expect("offset nav", p.series_nav.include?("sort=top&amp;page=3"), true)

p_oor = Pagy.new(7, 5, 2, "/articles", "page=5")
expect("offset oor clamped", [p_oor.offset, p_oor.from, p_oor.to, p_oor.previous, p_oor.next], [7, 0, 0, 4, nil])

c = Pagy.build_countless({ limit: 2 }, "/articles", "page=2+5")
c.finalize(3)
expect("countless state", [c.page, c.limit, c.count, c.last, c.offset, c.from, c.to, c.previous, c.next], [2, 2, nil, 5, 2, 3, 4, 1, 3])
expect("countless info", c.info_tag, %(<span class="pagy info">Page 2 of 5</span>))
expect("countless nav", c.series_nav.include?("page=3+5"), true)

c_empty = Pagy.build_countless({ limit: 2 }, "/articles", "")
c_empty.finalize(0)
expect("countless empty count", c_empty.count, 0)
expect("countless empty info", c_empty.info_tag, %(<span class="pagy info">No items found</span>))

c_floor = Pagy.build_countless({ limit: 2 }, "/articles", "page=abc")
expect("countless floored page", c_floor.page, 1)

expect("resolve omitted limit", Pagy.resolve_limit(nil), 10)
expect("resolve explicit nil limit", Pagy.resolve_limit({ limit: nil }), 20)

raised_limit = false
begin
  Pagy.resolve_limit({ limit: 0 })
rescue Pagy::OptionError
  raised_limit = true
end
expect("option error on limit 0", raised_limit, true)

# Lexical OptionError lookup inside standalone Pagy::Countless#initialize.
raised_countless_page = false
begin
  Pagy::Countless.new(0, 2, nil, "/articles", "")
rescue Pagy::OptionError
  raised_countless_page = true
end
expect("countless option error on page 0", raised_countless_page, true)

raised_countless_limit = false
begin
  Pagy::Countless.new(1, 0, nil, "/articles", "")
rescue Pagy::OptionError
  raised_countless_limit = true
end
expect("countless option error on limit 0", raised_countless_limit, true)

# Controller dispatch via process_action (no Rack dispatcher on Spinel):
# seeds SQLite and exercises both `:countless` (`index`) and implicit `:offset`
# on `has_many` (`show`), each passing through `BoundsCheck#pagy(*args, **vars)`.
Comment.delete_all
Article.delete_all
a1 = Article.create!(title: "Post 1", body: "body number 1 is long enough")
Article.create!(title: "Post 2", body: "body number 2 is long enough")
Article.create!(title: "Post 3", body: "body number 3 is long enough")
Article.create!(title: "Post 4", body: "body number 4 is long enough")
Article.create!(title: "Post 5", body: "body number 5 is long enough")
5.times { |i| Comment.create!(article_id: a1.id, commenter: "c#{i + 1}", body: "x") }

def run_index(query)
  controller = ArticlesController.new
  controller.request_method = "GET"
  controller.request_path = "/articles"
  controller.query_string = query
  controller.process_action(:index)
  controller.body
end

def run_show(article_id, query)
  controller = ArticlesController.new
  controller.request_method = "GET"
  controller.request_path = "/articles/#{article_id}"
  controller.query_string = query
  controller.params = { "id" => article_id.to_s }
  controller.process_action(:show)
  controller.body
end

idx1 = run_index("")
raise "index p1 missing Post 1/2: #{idx1}" unless idx1.include?(">Post 1<") && idx1.include?(">Post 2<") && !idx1.include?(">Post 3<")
raise "index p1 missing countless nav: #{idx1}" unless idx1.include?("page=2+2")
raise "index p1 missing countless info: #{idx1}" unless idx1.include?("Page 1 of 2")

idx2 = run_index("page=2+2")
raise "index p2 missing Post 3/4: #{idx2}" unless idx2.include?(">Post 3<") && idx2.include?(">Post 4<") && !idx2.include?(">Post 5<")

not_found_index = false
begin
  run_index("page=99")
rescue ActiveRecord::RecordNotFound
  not_found_index = true
end
expect("bounds check 404 on countless page=99", not_found_index, true)

show1 = run_show(a1.id, "")
raise "show p1 comments mismatch: #{show1}" unless show1.include?(%(<div id="comments-page">c1,c2|5|3|1</div>))

show2 = run_show(a1.id, "page=2")
raise "show p2 comments mismatch: #{show2}" unless show2.include?(%(<div id="comments-page">c3,c4|5|3|2</div>))

show3 = run_show(a1.id, "page=3")
raise "show p3 comments mismatch: #{show3}" unless show3.include?(%(<div id="comments-page">c5|5|3|3</div>))

not_found_show = false
begin
  run_show(a1.id, "page=99")
rescue ActiveRecord::RecordNotFound
  not_found_show = true
end
expect("bounds check 404 on show comments page=99", not_found_show, true)

puts "pagy43 spinel passed"
"##;

#[test]
fn the_paginator_on_native_ruby() {
    let run = spinel_pagy43_app().run_ruby(SPINEL_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("pagy43 spinel passed"), "{}", run.stdout);

    // Also verify Spinel emit succeeds cleanly with valid Ruby syntax across
    // the widened app (including the forwarding wrapper and both actions).
    let (emitted, errors) = spinel_pagy43_app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "Spinel emit reported errors: {errors:#?}");
    for rel in [
        "runtime/action_controller/pagy.rb",
        "app/controllers/application_controller.rb",
        "app/controllers/articles_controller.rb",
    ] {
        let path = emitted.join(rel);
        let check = std::process::Command::new("ruby")
            .args(["-c"])
            .arg(&path)
            .output()
            .expect("ruby -c");
        assert!(
            check.status.success(),
            "Spinel emitted {rel} failed `ruby -c`:\n{}",
            String::from_utf8_lossy(&check.stderr)
        );
    }
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn the_paginator_on_spinel() {
    let run = spinel_pagy43_app().run_spinel_with_db(SPINEL_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("pagy43 spinel passed"), "{}", run.stdout);
}

/// End-to-end CRuby tests for multi-model `ActiveRecord::Relation` unions on
/// Pagy 43: implicit `:offset`, `:offset` with `count_over: true` on grouped
/// relations, `:offset` with a multi-relation + `Array` union, and `:countless`.
#[test]
fn multi_model_relation_unions_offset_count_over_array_and_countless() {
    // 1. Implicit `:offset` over Relation(Article) | Relation(Comment).
    pagy_multi_model_app::app_with_index(
        "scope = params[:kind] == \"comments\" ? Comment.order(:id) : Article.order(:id)\n    @pagy, @records = pagy(scope, limit: 2)",
    )
    .run_ruby(
        r##"
def get(query)
  status, _h, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/articles", "QUERY_STRING" => query, "rack.input" => StringIO.new(""))
  raise "GET /articles?#{query} answered #{status}" unless status == 200
  body.join
end
def div(html, id)
  m = html.match(%r{<div id="#{id}">(.*?)</div>}m)
  m && m[1]
end

Comment.delete_all
Article.delete_all
a1 = Article.create!(title: "A1", body: "article body one")
Article.create!(title: "A2", body: "article body two")
Article.create!(title: "A3", body: "article body three")
Article.create!(title: "A4", body: "article body four")
Article.create!(title: "A5", body: "article body five")
3.times { |i| Comment.create!(article_id: a1.id, commenter: "c#{i + 1}", body: "comment body #{i + 1}") }

h1 = get("kind=articles")
raise "articles p1 records: #{div(h1, "records").inspect}" unless div(h1, "records") == "article body one|article body two"
raise "articles p1 meta: #{div(h1, "meta").inspect}" unless div(h1, "meta") == "5|1|3|3"
raise "articles p1 info: #{div(h1, "info").inspect}" unless div(h1, "info") == %(<span class="pagy info">Displaying items 1-2 of 5 in total</span>)
raise "articles p1 nav: #{div(h1, "nav").inspect}" unless div(h1, "nav").include?("kind=articles&amp;page=2")

h3 = get("kind=articles&page=3")
raise "articles p3 records: #{div(h3, "records").inspect}" unless div(h3, "records") == "article body five"
raise "articles p3 meta: #{div(h3, "meta").inspect}" unless div(h3, "meta") == "5|3|3|3"

c1 = get("kind=comments")
raise "comments p1 records: #{div(c1, "records").inspect}" unless div(c1, "records") == "comment body 1|comment body 2"
raise "comments p1 meta: #{div(c1, "meta").inspect}" unless div(c1, "meta") == "3|1|2|2"
raise "comments p1 info: #{div(c1, "info").inspect}" unless div(c1, "info") == %(<span class="pagy info">Displaying items 1-2 of 3 in total</span>)
raise "comments p1 nav: #{div(c1, "nav").inspect}" unless div(c1, "nav").include?("kind=comments&amp;page=2")

c2 = get("kind=comments&page=2")
raise "comments p2 records: #{div(c2, "records").inspect}" unless div(c2, "records") == "comment body 3"
raise "comments p2 meta: #{div(c2, "meta").inspect}" unless div(c2, "meta") == "3|2|2|2"
puts "PASS offset"
"##,
    )
    .assert_passes();

    // 2. Explicit `:offset` with `count_over: true` over grouped Relation(Article) | Relation(Comment).
    pagy_multi_model_app::app_with_index(
        "scope = if params[:kind] == \"comments\"\n      Comment.select(\"body, MAX(id) AS latest_id\").group(:body).having(\"COUNT(*) >= 2\").order(\"latest_id DESC\")\n    else\n      Article.select(\"body, MAX(id) AS latest_id\").group(:body).having(\"COUNT(*) >= 2\").order(\"latest_id DESC\")\n    end\n    @pagy, @records = pagy(:offset, scope, limit: 2, count_over: true)",
    )
    .run_ruby(
        r##"
def get(query)
  status, _h, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/articles", "QUERY_STRING" => query, "rack.input" => StringIO.new(""))
  raise "GET /articles?#{query} answered #{status}" unless status == 200
  body.join
end
def div(html, id)
  m = html.match(%r{<div id="#{id}">(.*?)</div>}m)
  m && m[1]
end

Comment.delete_all
Article.delete_all
a1 = nil
%w[art_group_a art_group_b art_single_c art_group_d art_group_a art_group_d art_group_b].each_with_index do |grp, idx|
  rec = Article.create!(title: "T#{idx}", body: grp)
  a1 ||= rec
end
%w[cmt_group_x cmt_single_y cmt_group_z cmt_group_x cmt_group_z].each_with_index do |grp, idx|
  Comment.create!(article_id: a1.id, commenter: "u#{idx}", body: grp)
end

ga1 = get("kind=articles&page=1")
raise "grouped articles p1: #{div(ga1, "records").inspect} #{div(ga1, "meta").inspect}" unless div(ga1, "records") == "art_group_b|art_group_d" && div(ga1, "meta") == "3|1|2|2"
ga2 = get("kind=articles&page=2")
raise "grouped articles p2: #{div(ga2, "records").inspect} #{div(ga2, "meta").inspect}" unless div(ga2, "records") == "art_group_a" && div(ga2, "meta") == "3|2|2|2"

gc1 = get("kind=comments&page=1")
raise "grouped comments p1: #{div(gc1, "records").inspect} #{div(gc1, "meta").inspect}" unless div(gc1, "records") == "cmt_group_z|cmt_group_x" && div(gc1, "meta") == "2|1|1|1"
puts "PASS count_over"
"##,
    )
    .assert_passes();

    // 3. `:offset` over Relation(Article) | Relation(Comment) | Array[Article].
    pagy_multi_model_app::app_with_index(
        "scope = if params[:kind] == \"comments\"\n      Comment.order(:id)\n    elsif params[:kind] == \"array\"\n      Article.order(:id).to_a\n    else\n      Article.order(:id)\n    end\n    @pagy, @records = pagy(:offset, scope, limit: 2)",
    )
    .run_ruby(
        r##"
def get(query)
  status, _h, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/articles", "QUERY_STRING" => query, "rack.input" => StringIO.new(""))
  raise "GET /articles?#{query} answered #{status}" unless status == 200
  body.join
end
def div(html, id)
  m = html.match(%r{<div id="#{id}">(.*?)</div>}m)
  m && m[1]
end

Comment.delete_all
Article.delete_all
a1 = Article.create!(title: "A1", body: "article body one")
Article.create!(title: "A2", body: "article body two")
Article.create!(title: "A3", body: "article body three")
Comment.create!(article_id: a1.id, commenter: "c1", body: "comment body 1")
Comment.create!(article_id: a1.id, commenter: "c2", body: "comment body 2")
Comment.create!(article_id: a1.id, commenter: "c3", body: "comment body 3")

for kind, page2_want in [["articles", "article body three"], ["array", "article body three"], ["comments", "comment body 3"]]
  h2 = get("kind=#{kind}&page=2")
  raise "#{kind} p2 records: #{div(h2, "records").inspect}" unless div(h2, "records") == page2_want
  raise "#{kind} p2 meta: #{div(h2, "meta").inspect}" unless div(h2, "meta") == "3|2|2|2"
  raise "#{kind} p2 info: #{div(h2, "info").inspect}" unless div(h2, "info") == %(<span class="pagy info">Displaying items 3-3 of 3 in total</span>)
  raise "#{kind} p2 nav: #{div(h2, "nav").inspect}" unless div(h2, "nav").include?("kind=#{kind}")
end
puts "PASS offset+array"
"##,
    )
    .assert_passes();

    // 4. `:countless` over Relation(Article) | Relation(Comment), verifying zero COUNT queries on both models.
    pagy_multi_model_app::app_with_index(
        "scope = params[:kind] == \"comments\" ? Comment.order(:id) : Article.order(:id)\n    @pagy, @records = pagy(:countless, scope, limit: 2)",
    )
    .run_ruby(
        r##"
def get(query)
  status, _h, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/articles", "QUERY_STRING" => query, "rack.input" => StringIO.new(""))
  raise "GET /articles?#{query} answered #{status}" unless status == 200
  body.join
end
def div(html, id)
  m = html.match(%r{<div id="#{id}">(.*?)</div>}m)
  m && m[1]
end

Comment.delete_all
Article.delete_all
a1 = Article.create!(title: "A1", body: "article body one")
Article.create!(title: "A2", body: "article body two")
Article.create!(title: "A3", body: "article body three")
3.times { |i| Comment.create!(article_id: a1.id, commenter: "c#{i + 1}", body: "comment body #{i + 1}") }

queries = []
adapter = ActiveRecord.adapter
orig = adapter.method(:select_rows)
adapter.define_singleton_method(:select_rows) do |sql, *a, **kw|
  queries << sql
  orig.call(sql, *a, **kw)
end

begin
  for kind, p1_want, p2_want in [
    ["articles", "article body one|article body two", "article body three"],
    ["comments", "comment body 1|comment body 2", "comment body 3"],
  ]
    h1 = get("kind=#{kind}")
    raise "#{kind} countless p1 records: #{div(h1, "records").inspect}" unless div(h1, "records") == p1_want
    raise "#{kind} countless p1 nav: #{div(h1, "nav").inspect}" unless div(h1, "nav").include?("page=2+2")
    raise "#{kind} countless p1 info: #{div(h1, "info").inspect}" unless div(h1, "info") == %(<span class="pagy info">Page 1 of 2</span>)

    h2 = get("kind=#{kind}&page=2+2")
    raise "#{kind} countless p2 records: #{div(h2, "records").inspect}" unless div(h2, "records") == p2_want
    raise "#{kind} countless p2 meta: #{div(h2, "meta").inspect}" unless div(h2, "meta") == "|2|2|2"
  end
  raise "expected no COUNT query for countless, saw: #{queries.inspect}" if queries.any? { |q| q.match?(/COUNT\s*\(/i) }
ensure
  adapter.define_singleton_method(:select_rows) { |*a, **kw| orig.call(*a, **kw) }
end
puts "PASS countless"
"##,
    )
    .assert_passes();
}

#[test]
fn multi_model_paginator_on_native_ruby() {
    let run = pagy_multi_model_app::app().run_ruby(pagy_multi_model_app::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("pagy43 multi-model spinel passed"), "{}", run.stdout);

    // Also verify Spinel emit succeeds cleanly with valid Ruby syntax across
    // the runtime, controller, and emitted views.
    let (emitted, errors) = pagy_multi_model_app::app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "Spinel emit reported errors: {errors:#?}");
    for rel in [
        "runtime/action_controller/pagy.rb",
        "app/controllers/articles_controller.rb",
    ] {
        let path = emitted.join(rel);
        let check = std::process::Command::new("ruby")
            .args(["-c"])
            .arg(&path)
            .output()
            .expect("ruby -c");
        assert!(
            check.status.success(),
            "Spinel emitted {rel} failed `ruby -c`:\n{}",
            String::from_utf8_lossy(&check.stderr)
        );
    }
    let mut view_paths = Vec::new();
    let mut stack = vec![emitted.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rb") {
                let rel = path.strip_prefix(&emitted).unwrap().to_string_lossy().into_owned();
                if rel.contains("views") && rel.contains("articles") {
                    view_paths.push((rel, path));
                }
            }
        }
    }
    assert!(!view_paths.is_empty(), "expected emitted Spinel view files for articles");
    for (rel, path) in view_paths {
        let check = std::process::Command::new("ruby")
            .args(["-c"])
            .arg(&path)
            .output()
            .expect("ruby -c");
        assert!(
            check.status.success(),
            "Spinel emitted view {rel} failed `ruby -c`:\n{}",
            String::from_utf8_lossy(&check.stderr)
        );
    }
}
