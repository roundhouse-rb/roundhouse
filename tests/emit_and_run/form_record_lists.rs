//! A partial whose form reads its record list from a local, rendered with literal lists of two shapes
//! (`[:admin, @article]` and `[@article]`): each render gets a copy of the partial for its shape, and the forms post
//! where Rails' do (`support/form_record_lists/oracle.rb`, Rails 8.1.4 with `load_defaults 8.1`).

const PARTIAL: &str = include_str!("../support/form_record_lists/views/articles/_list_form.html.erb");
const EXPECTED: &str = include_str!("../support/form_record_lists/expected.txt");

fn app() -> super::emit_and_run::Overlay {
    super::emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  namespace :admin do\n    resources :articles\n  end\n")
        .write("app/views/articles/_list_form.html.erb", PARTIAL)
        .write("app/views/articles/edit.html.erb", "<%= render \"list_form\", model: [:admin, @article] %>|<%= render \"list_form\", model: [@article] %>\n")
}

#[test]
fn a_partial_handed_record_lists_posts_where_rails_does() {
    let run = app().run_ruby(&format!(
        r##"EXPECTED = {EXPECTED:?}
want = EXPECTED.lines.first(4).map {{ |l| l.split(": ", 2)[1].strip }}
render = ->(article) {{
  io = +""
  Views::Articles.edit_into(io, article, nil, nil)
  io.gsub(/<input type="hidden" name="authenticity_token"[^>]*>/, "").split("|").map(&:strip)
}}
saved = Article.create!(title: "T", body: "A body long enough to validate.")
got = render.(Article.find(saved.id)) + render.(Article.new)
raise "forms:\n#{{got.join("\n")}}\nwant:\n#{{want.join("\n")}}" unless got == want
puts "record lists passed"
"##
    ));
    run.assert_passes();
    assert!(run.stdout.contains("record lists passed"), "{}", run.stdout);
}

/// A copy keeps what the partial leaves unsupported as an error: the original, which nothing renders now, is gone
/// rather than reported unreachable over the spans the copies share.
#[test]
fn an_unsupported_form_beside_it_stays_an_error_in_the_copies() {
    let (_, errors) = app()
        .write(
            "app/views/articles/_list_form.html.erb",
            "<%= form_with(model: model) do |f| %><%= f.text_field :title %><% end %><% route = [:admin] + [@article] %><%= form_with(model: route) do |g| %><%= g.text_field :title %><% end %>\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("form record list")), "{errors:#?}");
}

/// Only the form reads `model: [@article]` as `@article`; the partial's local is still the one-element list.
#[test]
fn a_one_element_list_stays_a_list_outside_the_form() {
    let run = app()
        .write("app/views/articles/_list_form.html.erb", "<%= model.length %><%= form_with(model: model) do |f| %><%= f.text_field :title %><% end %>\n")
        .write("app/views/articles/edit.html.erb", "<%= render \"list_form\", model: [@article] %>\n")
        .run_ruby(
            r##"io = +""
Views::Articles.edit_into(io, Article.new, nil, nil)
raise "body: #{io}" unless io.start_with?("1<form action=\"/articles\"")
puts "singleton passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("singleton passed"), "{}", run.stdout);
}

/// A view's own local holding the list, reassigned under a condition: the form posts where the list the local holds
/// when it runs sends it (`support/form_record_lists/oracle.rb`).
#[test]
fn a_views_own_list_local_posts_where_rails_does() {
    let run = app()
        .write("app/views/articles/edit.html.erb", include_str!("../support/form_record_lists/views/articles/local_list.html.erb"))
        .run_ruby(&format!(
            r##"EXPECTED = {EXPECTED:?}
want = EXPECTED.lines.last(2).map {{ |l| l.split(": ", 2)[1].strip }}
got = ["T", "P"].map do |title|
  a = Article.create!(title: title, body: "A body long enough to validate.")
  io = +""
  Views::Articles.edit_into(io, Article.find(a.id), nil, nil)
  io.gsub(/<input type="hidden" name="authenticity_token"[^>]*>/, "").gsub(%r{{/#{{a.id}}"}}, "/ID\"").strip
end
raise "forms:\n#{{got.join("\n")}}\nwant:\n#{{want.join("\n")}}" unless got == want
puts "local list passed"
"##
        ));
    run.assert_passes();
    assert!(run.stdout.contains("local list passed"), "{}", run.stdout);
}

/// One render passes a list and another the record itself (`model: @article`): the second gets a copy that reads
/// the record as it is, and both post where Rails' do.
#[test]
fn a_render_passing_the_record_itself_shares_the_specialization() {
    let run = app()
        .write("app/views/articles/edit.html.erb", "<%= render \"list_form\", model: [:admin, @article] %>\n")
        .write("app/views/articles/new.html.erb", "<%= render \"list_form\", model: @article %>\n")
        .run_ruby(&format!(
            r##"EXPECTED = {EXPECTED:?}
want = EXPECTED.lines.first(2).map {{ |l| l.split(": ", 2)[1].strip }}
saved = Article.create!(title: "T", body: "A body long enough to validate.")
got = [:edit_into, :_new_into].map do |m|
  io = +""
  Views::Articles.public_send(m, io, Article.find(saved.id), nil, nil)
  io.gsub(/<input type="hidden" name="authenticity_token"[^>]*>/, "").strip
end
raise "forms:\\n#{{got.join("\\n")}}" unless got == want
puts "bare passed"
"##
        ));
    run.assert_passes();
    assert!(run.stdout.contains("bare passed"), "{}", run.stdout);
}

/// A render naming the partial through `partial:`/`locals:` is one the copies cannot take: the partial is left as it
/// was, reported, rather than its original removed under that render.
#[test]
fn a_keyword_form_render_leaves_the_partial_reported() {
    let (_, errors) = app()
        .write(
            "app/views/articles/new.html.erb",
            "<%= render partial: \"articles/list_form\", locals: { model: [@article] } %>\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("form record list")), "{errors:#?}");
}

/// A list reassigned inside the statement that holds the form: the form takes the list the local holds where it
/// runs, after that reassignment.
#[test]
fn a_reassignment_inside_the_forms_statement_is_the_one_it_reads() {
    let run = app()
        .write(
            "app/views/articles/edit.html.erb",
            "<% route = [:admin, @article] %><% if @article.title == \"P\" %><% route = [@article] %><%= form_with(model: route) do |f| %><%= f.text_field :title %><% end %><% end %>\n",
        )
        .run_ruby(
            r##"a = Article.create!(title: "P", body: "A body long enough to validate.")
io = +""
Views::Articles.edit_into(io, Article.find(a.id), nil, nil)
raise "form: #{io}" unless io.include?(%(action="/articles/#{a.id}"))
puts "inner passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("inner passed"), "{}", run.stdout);
}

/// Only lists of Symbols and named reads are written in place: `[:admin, Article.new]`, whose record the form
/// lowering does not read from a list, and a partial list aliased then changed, stay reported.
#[test]
fn lists_the_lowering_cannot_read_stay_reported() {
    for (view, partial) in [
        ("<% route = [:admin, Article.new] %><%= form_with(model: route) do |f| %><%= f.text_field :title %><% end %>\n", None),
        (
            "<%= render \"list_form\", model: [:admin, @article] %>\n",
            Some("<% m = model %><% m.shift %><%= form_with(model: model) do |f| %><%= f.text_field :title %><% end %>\n"),
        ),
        // A view list changed in place before the form.
        ("<% route = [:admin, @article] %><% route.shift %><%= form_with(model: route) do |f| %><%= f.text_field :title %><% end %>\n", None),
        // A computed render name that may spell the partial keeps it as it was.
        (
            "<%= render \"list_form\", model: [:admin, @article] %><%= render partial: \"articles/#{@article.title ? 'list_form' : 'form'}\", locals: { model: @article } %>\n",
            Some("<%= form_with(model: model) do |f| %><%= f.text_field :title %><% end %>\n"),
        ),
    ] {
        let mut overlay = app().write("app/views/articles/edit.html.erb", view);
        if let Some(p) = partial {
            overlay = overlay.write("app/views/articles/_list_form.html.erb", p);
        }
        let (_, errors) = overlay.emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("form record list")), "{view}: {errors:#?}");
    }
}

/// A computed render name whose fixed prefix names another directory (`other/#{…}/list_form`) cannot render this
/// partial, so it does not keep the partial from its copies.
#[test]
fn a_computed_name_under_another_directory_does_not_veto() {
    let (_, errors) = app()
        .write(
            "app/views/articles/new.html.erb",
            "<%= render partial: \"other/#{@article.title ? 'a' : 'b'}/list_form\", locals: { model: @article } %>\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(!errors.iter().any(|e| e.contains("form record list")), "{errors:#?}");
}

/// In a vetoed partial, a form inside a block that rebinds the local reads the block's value, not the list.
#[test]
fn a_vetoed_partial_does_not_report_a_form_on_a_rebound_local() {
    let (_, errors) = app()
        .write(
            "app/views/articles/_list_form.html.erb",
            "<% [@article].each do |model| %><%= form_with(model: model) do |f| %><%= f.text_field :title %><% end %><% end %><%= form_with(model: model) do |g| %><%= g.text_field :title %><% end %>\n",
        )
        .write("app/views/articles/new.html.erb", "<%= render partial: \"articles/list_form\", locals: { model: [@article] } %>\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    // Only the outer form's position, whichever passes report it.
    let mut at: Vec<&str> = errors.iter().filter(|e| e.contains("form record list")).filter_map(|e| e.split(": ").next()).collect();
    at.dedup();
    assert_eq!(at.len(), 1, "{errors:#?}");
}

/// `local_assigns[:other]` reads another local and leaves the partial copied; `local_assigns[:model]` reads the list
/// itself, which a copy no longer receives, and keeps it reported.
#[test]
fn local_assigns_vetoes_only_a_read_of_the_list() {
    let form = "<%= form_with(model: model) do |f| %><%= f.text_field :title %><% end %>\n";
    let (_, errors) = app()
        .write("app/views/articles/_list_form.html.erb", &format!("<% if local_assigns[:note] %>n<% end %>{form}"))
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(!errors.iter().any(|e| e.contains("form record list")), "{errors:#?}");
    let (_, errors) = app()
        .write("app/views/articles/_list_form.html.erb", &format!("<% if local_assigns[:model] %>m<% end %>{form}"))
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("form record list")), "{errors:#?}");
}
