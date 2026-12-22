//! Which record a `fields_for` builder holds, as actionview 8.1.4 decides it (`support/fields_for_records/oracle.rb`):
//! each record of a nested-attributes collection, nil for an association without nested attributes unless an object
//! is given, and the scope and record of a form read from a literal list only.

const STARTS_AT: (&str, &str) = (
    "    t.text \"body\"\n    t.datetime \"created_at\", null: false\n    t.datetime \"updated_at\", null: false\n  end\n\n  create_table \"comments\"",
    "    t.text \"body\"\n    t.time \"starts_at\"\n    t.datetime \"created_at\", null: false\n    t.datetime \"updated_at\", null: false\n  end\n\n  create_table \"comments\"",
);
const COMMENT_STARTS_AT: (&str, &str) = ("    t.string \"commenter\"\n", "    t.string \"commenter\"\n    t.time \"starts_at\"\n");

fn timed() -> super::emit_and_run::Overlay {
    super::emit_and_run::real_blog()
        .edit("db/schema.rb", STARTS_AT.0, STARTS_AT.1)
        .edit("db/schema.rb", COMMENT_STARTS_AT.0, COMMENT_STARTS_AT.1)
}

/// A nested-attributes has_many: the builder is each comment's, so its `time_select` reads the comment's time column.
#[test]
fn a_nested_collections_time_select_reads_each_record() {
    let run = timed()
        .edit("app/models/article.rb", "  has_many :comments, dependent: :destroy\n", "  has_many :comments, dependent: :destroy\n  accepts_nested_attributes_for :comments\n")
        .write(
            "app/views/articles/_form.html.erb",
            "<%= form_with(model: article) do |form| %><%= form.fields_for :comments do |comment_form| %><%= comment_form.time_select :starts_at %><% end %><% end %>\n",
        )
        .run_ruby(&format!(
            r##"EXPECTED = {expected:?}
a = Article.create!(title: "T", body: "A body long enough for validation.")
a.update!(starts_at: "2000-01-01 07:30:00")
c = Comment.create!(article_id: a.id, commenter: "C", body: "C")
c.update!(starts_at: "2000-01-01 09:15:00")
io = +""
Views::Articles.form_into(io, Article.find(a.id), nil, nil)
from = io.index("<input type=\"hidden\" id=\"article_comments")
to = io.rindex("</form>")
raise "no fields in:\n#{{io}}" if from.nil? || to.nil?
want = EXPECTED.sub("value=\"1\" name=\"article[comments_attributes][0][id]\"", "value=\"#{{c.id}}\" name=\"article[comments_attributes][0][id]\"")
raise "markup:\n#{{io[from...to]}}" unless io[from...to] == want
puts "nested passed"
"##,
            expected = include_str!("../support/fields_for_records/rails_nested.html"),
        ));
    run.assert_passes();
    assert!(run.stdout.contains("nested passed"), "{}", run.stdout);
}

/// A belongs_to without nested attributes: Rails' nested builder holds nil, so the field is empty, unless the record
/// is given after the name.
#[test]
fn an_association_without_nested_attributes_is_read_only_when_given() {
    let run = super::emit_and_run::real_blog()
        .write(
            "app/views/articles/_form.html.erb",
            "<% comment = article.comments.first %><%= form_with(model: comment, url: \"/x\") do |form| %><%= form.fields_for :article do |a| %><%= a.text_field :title %><% end %>|<%= form.fields_for :article, comment.article do |a| %><%= a.text_field :title %><% end %><% end %>\n",
        )
        .run_ruby(
            r##"a = Article.create!(title: "T", body: "A body long enough for validation.")
Comment.create!(article_id: a.id, commenter: "C", body: "C")
io = +""
Views::Articles.form_into(io, Article.find(a.id), nil, nil)
got = io.scan(/<input type="text"[^>]*>/)
want = ['<input type="text" name="comment[article][title]" id="comment_article_title" />', '<input type="text" value="T" name="comment[article][title]" id="comment_article_title" />']
raise "fields: #{got.inspect}" unless got == want
puts "unread passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("unread passed"), "{}", run.stdout);
}

/// A writer from a plain module the model includes makes the association a nested-attributes one, as Rails'
/// `respond_to?` sees it; the same writer in a module the model does not include changes nothing.
#[test]
fn a_nested_writer_from_an_included_module_reads_the_association() {
    let view = "<% comment = article.comments.first %><%= form_with(model: comment, url: \"/x\") do |form| %><%= form.fields_for :article do |a| %><%= a.text_field :title %><% end %><% end %>\n";
    let script = |want: &str| {
        format!(
            r##"a = Article.create!(title: "T", body: "A body long enough for validation.")
c = Comment.create!(article_id: a.id, commenter: "C", body: "C")
io = +""
Views::Articles.form_into(io, Article.find(a.id), nil, nil)
got = io.scan(/<input type="(?:text|hidden)" [^>]*(?:title|article_attributes)[^>]*>/)
want = {want}
raise "fields: #{{got.inspect}}" unless got == want
puts "module writer passed"
"##
        )
    };
    let writer = "module ArticleWriter\n  def article_attributes=(attributes)\n    attributes\n  end\nend\n";
    let included = super::emit_and_run::real_blog()
        .write("app/models/article_writer.rb", writer)
        .edit("app/models/comment.rb", "  belongs_to :article\n", "  include ::ArticleWriter\n  belongs_to :article\n")
        .write("app/views/articles/_form.html.erb", view)
        .run_ruby(&script(r##"['<input type="text" value="T" name="comment[article_attributes][title]" id="comment_article_attributes_title" />', %(<input type="hidden" value="#{a.id}" name="comment[article_attributes][id]" id="comment_article_attributes_id" />)]"##));
    included.assert_passes();
    assert!(included.stdout.contains("module writer passed"), "{}", included.stdout);
    let unrelated = super::emit_and_run::real_blog()
        .write("app/models/article_writer.rb", writer)
        .write("app/views/articles/_form.html.erb", view)
        .run_ruby(&script(r#"['<input type="text" name="comment[article][title]" id="comment_article_title" />']"#));
    unrelated.assert_passes();
    assert!(unrelated.stdout.contains("module writer passed"), "{}", unrelated.stdout);
}

/// Only a public instance writer makes a Comment respond to `article_attributes=`; a module's private or singleton
/// writer leaves the association without nested attributes.
#[test]
fn only_a_public_instance_writer_from_a_module_counts() {
    let view = "<% comment = article.comments.first %><%= form_with(model: comment, url: \"/x\") do |form| %><%= form.fields_for :article do |a| %><%= a.text_field :title %><% end %><% end %>\n";
    for writer in [
        "module ArticleWriter\n  def self.article_attributes=(attributes)\n    attributes\n  end\nend\n",
        "module ArticleWriter\n  private\n\n  def article_attributes=(attributes)\n    attributes\n  end\nend\n",
        // A private writer shadows the public one of a module it includes, as Ruby's lookup meets it first.
        "module BaseWriter\n  def article_attributes=(attributes)\n    attributes\n  end\nend\n\nmodule ArticleWriter\n  include BaseWriter\n\n  private\n\n  def article_attributes=(attributes)\n    attributes\n  end\nend\n",
    ] {
        let run = super::emit_and_run::real_blog()
            .write("app/models/article_writer.rb", writer)
            .edit("app/models/comment.rb", "  belongs_to :article\n", "  include ::ArticleWriter\n  belongs_to :article\n")
            .write("app/views/articles/_form.html.erb", view)
            .run_ruby(
                r##"a = Article.create!(title: "T", body: "A body long enough for validation.")
Comment.create!(article_id: a.id, commenter: "C", body: "C")
io = +""
Views::Articles.form_into(io, Article.find(a.id), nil, nil)
got = io.scan(/<input type="text"[^>]*>/)
raise "fields: #{got.inspect}" unless got == ['<input type="text" name="comment[article][title]" id="comment_article_title" />']
puts "writer passed"
"##,
            );
        run.assert_passes();
        assert!(run.stdout.contains("writer passed"), "{writer}: {}", run.stdout);
    }
}

/// Under a builder that holds nil, a nested `fields_for` holds nil too: Rails asks nil whether it accepts nested
/// attributes.
#[test]
fn a_fields_for_under_a_nil_builder_holds_nil() {
    let run = super::emit_and_run::real_blog()
        .write(
            "app/views/articles/_form.html.erb",
            "<% comment = article.comments.first %><%= form_with(model: comment, url: \"/x\") do |form| %><%= form.fields_for :article do |a| %><%= a.fields_for :comments do |c| %><%= c.label :body %><%= c.text_field :body %><% end %><% end %><% end %>\n",
        )
        .run_ruby(
            r##"a = Article.create!(title: "T", body: "A body long enough for validation.")
Comment.create!(article_id: a.id, commenter: "C", body: "C")
io = +""
Views::Articles.form_into(io, Article.find(a.id), nil, nil)
want = '<label for="comment_article_comments_body">Body</label><input type="text" name="comment[article][comments][body]" id="comment_article_comments_body" />'
raise "fields:\n#{io}" unless io.include?(want)
puts "nil builder passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("nil builder passed"), "{}", run.stdout);
}

/// A form's record list built other than as a literal list, in a local or handed to a partial: the lowering reads
/// scope and record from a literal list's elements only, and used to take the list itself for the record without a
/// word.
#[test]
fn a_record_list_held_in_a_local_is_reported() {
    for (view, partial) in [
        ("<% route = [:admin] + [@article] %><%= form_with(model: route) do |f| %><%= f.text_field :title %><% end %>\n", None),
        // A render that passes the partial's list through a local, which the copy per literal list cannot read.
        (
            "<% route = [:admin] + [@article] %><%= render \"list_form\", model: route %>\n",
            Some("<%= form_with(model: model) do |f| %><%= f.text_field :title %><% end %>\n"),
        ),
    ] {
        let mut overlay = super::emit_and_run::real_blog().write("app/views/articles/edit.html.erb", view);
        if let Some(p) = partial {
            overlay = overlay.write("app/views/articles/_list_form.html.erb", p);
        }
        let (_, errors) = overlay.emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("form record list")), "{view}: {errors:#?}");
    }
}
