//! Rails 7.2's class-level `to_param :title` defines an instance
//! `to_param`: the id, then the title parameterized and truncated to 20
//! characters at a `-`, or the bare id when the title is blank or
//! parameterizes to nothing. It was reported as unmodelled. The values
//! below are what Rails 8.1.4.1 answers for the same titles, except where
//! a comment says otherwise. The record's route segment is that value
//! (links, form actions, `redirect_to @article`), and `find` takes it back
//! to the record by its leading integer, as Rails' Integer cast does.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "  validates :title, presence: true\n",
        "  to_param :title\n  validates :title, presence: true\n",
    )
}

#[test]
fn to_param_values_match_rails() {
    app()
        .run_ruby(
            r##"def check(title, suffix)
  a = Article.create!(title: "Seed", body: "A body long enough to save.")
  a.title = title
  want = "#{a.id}#{suffix}"
  raise "#{title.inspect}: #{a.to_param.inspect}, want #{want.inspect}" unless a.to_param == want
end
check("David Heinemeier", "-david-heinemeier")
check("  Hello   World  ", "-hello-world")
check("a very long title that will be truncated somewhere", "-a-very-long-title")
check("abcdefghijklmnopqrstuvwxyz", "-abcdefghijklmnopqrst")
check("12345678901234567890-x", "-12345678901234567890")
check("", "")
check("!!!", "")
check(nil, "")
check("Ünïcödé Tïtlé", "-unicode-title")
# Rails answers nil for an unsaved record; the synthesized default `to_param` answers "" too.
unsaved = Article.new(title: "David Heinemeier").to_param
raise "unsaved: #{unsaved.inspect}" unless unsaved == ""
a = Article.create!(title: "David Heinemeier", body: "A body long enough to save.")
found = Article.find("#{a.id}-david-heinemeier")
raise "find by slug: #{found.id}" unless found.id == a.id
found = Article.all.find("#{a.id}-david-heinemeier")
raise "relation find by slug: #{found.id}" unless found.id == a.id
puts "to_param passed"
"##,
        )
        .assert_passes();
}

#[test]
fn a_to_param_slug_routes_both_ways() {
    app()
        .run_ruby(
            r##"ActionController::Base.allow_forgery_protection = false
def request(method, path, body = "", accept = "text/html")
  Main.run_rack(
    "REQUEST_METHOD" => method, "PATH_INFO" => path, "QUERY_STRING" => "",
    "CONTENT_TYPE" => "application/x-www-form-urlencoded", "CONTENT_LENGTH" => body.bytesize.to_s,
    "HTTP_ACCEPT" => accept, "rack.input" => StringIO.new(body)
  )
end
def text(response)
  out = +""
  response[2].each { |part| out << part }
  out
end
other = Article.create!(title: "Another One", body: "A body long enough to save.")
created = request("POST", "/articles", "article%5Btitle%5D=David+Heinemeier&article%5Bbody%5D=A+body+long+enough+to+save.")
article = Article.last
slug = "#{article.id}-david-heinemeier"
location = created[1].find { |k, _| k.downcase == "location" }&.last.to_s
raise "create redirected to #{location.inspect}" unless location.end_with?("/articles/#{slug}")
show = request("GET", "/articles/#{slug}")
raise "GET /articles/#{slug} answered #{show[0]}" unless show[0] == 200
page = text(show)
raise "show rendered another record" unless page.include?("David Heinemeier") && !page.include?("Another One")
raise "show's edit link: #{page[/href="[^"]*edit"/]}" unless page.include?("href=\"/articles/#{slug}/edit\"")
index = text(request("GET", "/articles"))
raise "index links" unless index.include?("href=\"/articles/#{slug}\"") && index.include?("href=\"/articles/#{other.id}-another-one\"")
json = text(request("GET", "/articles/#{slug}.json", "", "application/json"))
raise "jbuilder url: #{json}" unless json.include?("/articles/#{slug}.json\"")
puts "to_param routes passed"
"##,
        )
        .assert_passes();
}

/// The macro reads its method through `self`, as Rails' `send` does: the expanded body's own locals (`key`,
/// `param`) don't stand in for a model method of that name.
#[test]
fn the_macro_reads_a_method_named_like_its_locals() {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  to_param :key\n  validates :title, presence: true\n\n  def key\n    title\n  end\n",
        )
        .run_ruby(
            r##"a = Article.create!(title: "David Heinemeier", body: "A body long enough to save.")
raise "to_param: #{a.to_param}" unless a.to_param == "#{a.id}-david-heinemeier"
puts "to_param key passed"
"##,
        )
        .assert_passes();
}

/// The comments controller tests post to `article_comments_url(@article)` and assert a redirect to
/// `article_url(@article)`; neither changes the title, so Rails passes them under the macro too. (The stock
/// articles test updates the title and then expects the old slug, which fails on Rails as well.)
#[test]
fn the_comments_controller_tests_pass_under_the_macro() {
    app().run_tests(&["test/controllers/comments_controller_test.rb"]).assert_passes();
}

/// `parameterize` is a ruby-family/spinel runtime method, so a strict target reports the macro.
#[test]
fn a_strict_target_reports_the_macro() {
    for target in [roundhouse::project::BuildTarget::Rust, roundhouse::project::BuildTarget::Go] {
        let (_emitted, errors) = app().emit(target);
        assert!(
            errors.iter().any(|e| e.contains("Inflector.parameterize is only available on the ruby family and spinel")),
            "{target:?}: {errors:#?}"
        );
    }
}

/// The Spinel binary has no Rack dispatcher: the controller renders the page directly.
#[test]
#[ignore = "requires the Spinel toolchain"]
fn to_param_runs_on_spinel() {
    app()
        .run_spinel_with_db(
            r##"other = Article.create!(title: "Another One", body: "A body long enough to save.")
a = Article.create!(title: "David Heinemeier", body: "A body long enough to save.")
raise "to_param: #{a.to_param}" unless a.to_param == "#{a.id}-david-heinemeier"
controller = ArticlesController.new
controller.request_method = "GET"
controller.params = { "id" => a.to_param }
controller.process_action(:show)
raise "show by slug" unless controller.body.include?("David Heinemeier") && !controller.body.include?("Another One")
raise "edit link" unless controller.body.include?("href=\"/articles/#{a.to_param}/edit\"")
puts "to_param passed"
"##,
        )
        .assert_passes();
}
