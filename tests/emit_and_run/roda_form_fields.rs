//! #1706: the Roda conversion's page has no form builder. Each call on one is written as the HTML Rails renders, or is
//! an error of the emit; `roda_toolchain::roda_form_fields_match_rails` renders the written ones in the converted app.

use super::emit_and_run;
use super::roda_form_fields_app::{RAILS, STATES, app, fields_erb};
use roundhouse::project::BuildTarget;

#[path = "../support/prerequisite.rs"]
mod prerequisite;

#[test]
fn the_expected_fields_are_rails_own() {
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/rails_oracle.rb");
    let script = format!(
        r##"require {helper:?}
unless RailsOracle.available?("activerecord", "actionview", "actionpack", sqlite3: ">= 2.9")
  warn "skipping Roda form field oracle: #{{RailsOracle.label}} needs activerecord, actionview, actionpack and sqlite3"
  exit 77
end
RailsOracle.activate("activerecord", "actionview", "actionpack", sqlite3: ">= 2.9")
require "active_record"
require "action_view"
require "action_controller"
ActiveRecord::Base.logger = nil
ActiveRecord::Migration.verbose = false
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.define do
  create_table :articles do |t|
    t.string :title
    t.integer :views, default: 0
    t.float :rating
    t.boolean :active, default: true
    t.string :color
    t.integer :author_id
    t.text :body
  end
end
class Article < ActiveRecord::Base
  validates :title, presence: true
  validates :body, presence: true, length: {{ minimum: 10 }}
end
ActionView::Helpers::FormHelper.form_with_generates_ids = true
ActionView::Base.remove_hidden_field_autocomplete = true
PAGE = {:?}
{STATES}
render = lambda do |article|
  view = ActionView::Base.with_empty_template_cache.new(ActionView::LookupContext.new([]), {{}}, nil)
  view.define_singleton_method(:protect_against_forgery?) {{ false }}
  view.render(inline: "<%= form_with(model: article, url: '/') do |form| %>" + PAGE + "<% end %>", locals: {{ article: article }})
end
show("new", render.(Article.new))
{{ "full" => FULL, "none" => NONE }}.each do |state, values|
  article = Article.new(values)
  article.save(validate: false)
  show(state, render.(Article.find(article.id)))
end
article = Article.find(1)
raise "saved" if article.update(REFUSED)
show("refused", render.(article))
"##,
        fields_erb()
    );
    let output = std::process::Command::new("ruby").args(["-e", &script]).output().expect("Rails oracle");
    if output.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&output.stderr).trim());
        return;
    }
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), RAILS);
}

#[test]
fn no_builder_call_is_left_in_the_page() {
    let (out, errors) = app().emit(BuildTarget::Roda);
    assert!(errors.is_empty(), "{errors:?}");
    let page = std::fs::read_to_string(out.join("views/articles/_form.erb")).unwrap();
    assert!(!page.contains("form.") && !page.contains("ROUNDHOUSE-TODO"), "{page}");
    assert!(page.trim_end().ends_with("</form>"), "{page}");
}

fn before_submit(lines: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit("app/views/articles/_form.html.erb", "    <%= form.submit", &format!("{lines}\n    <%= form.submit"))
}

/// One error, for the line that has no HTML here.
#[test]
fn a_call_with_no_html_here_is_refused() {
    for line in [
        "<%= form.file_field :title %>",
        "<%= form.date_field :title %>",
        "<%= form.datetime_local_field :created_at %>",
        "<%= form.button \"Go\" %>",
        "<%= form.collection_select :title, Article.all, :id, :title %>",
        "<%= form.select :title, Article.pluck(:title) %>",
        "<%= form.text_field :nickname %>",
        "<%= form.text_field :created_at %>",
        "<%= form.text_field :title, placeholder: article.body %>",
        "<%= form.text_field :title, index: 1 %>",
        "<%= form.label(:title) { \"T\" } %>",
        "<%= form.text_field(:title) if article.id %>",
        "<%= form.label(:title) + form.text_field(:title) %>",
        "<% field = form.text_field(:title) %>",
        "<%= form.object.title %>",
        "<%= render \"fields\", form: form %>",
    ] {
        let (_, errors) = before_submit(&format!("    <div>{line}</div>")).write("app/views/articles/_fields.html.erb", "<p>none</p>\n").emit(BuildTarget::Roda);
        // Two calls stand in one tag there.
        let expected = if line.contains(" + ") { 2 } else { 1 };
        assert_eq!(errors.iter().filter(|e| e.contains("form builder field not supported (roda)")).count(), expected, "{line}: {errors:?}");
        assert_eq!(errors.len(), expected, "{line}: {errors:?}");
    }
}

/// A column the model reads its own way has another text than the one Sequel answers.
#[test]
fn a_column_the_model_redefines_is_refused() {
    for own in ["  def title\n    \"mine\"\n  end\n", "  enum :title, { a: \"a\", b: \"b\" }\n"] {
        let class = "class Article < ApplicationRecord\n";
        let (_, errors) = before_submit("").edit("app/models/article.rb", class, &format!("{class}{own}")).emit(BuildTarget::Roda);
        assert!(errors.iter().any(|e| e.contains("form builder field not supported (roda)")), "{own}: {errors:?}");
    }
}

/// `scope:` and `url:` were dropped, and the fields kept the names and the action of the record's own form.
#[test]
fn a_form_with_another_option_is_refused() {
    for form in ["model: article, scope: :post", "model: article, url: \"/x\"", "url: \"/search\"", "model: article, id: \"f\""] {
        let (_, errors) = emit_and_run::real_blog()
            .write("app/views/articles/_form.html.erb", &format!("<%= form_with({form}) do |form| %>\n  <%= form.text_field :title %>\n<% end %>\n"))
            .emit(BuildTarget::Roda);
        assert!(errors.iter().any(|e| e.contains("form helper not supported (roda)")), "{form}: {errors:?}");
    }
}

/// The builder goes by its block parameter, and a block parameter of that name inside is another value.
#[test]
fn a_builder_is_the_block_parameter() {
    let (out, errors) = emit_and_run::real_blog()
        .write(
            "app/views/articles/_form.html.erb",
            "<div><%= form_with(model: article) do |f| %><%= f.text_field :title,\n  class: \"é\" %><% [\"a\"].each do |f| %><i><%= f.upcase %></i><% end %><% end %></div>\n",
        )
        .emit(BuildTarget::Roda);
    assert!(errors.is_empty(), "{errors:?}");
    let page = std::fs::read_to_string(out.join("views/articles/_form.erb")).unwrap();
    assert!(page.contains("<input class=\"é\" type=\"text\"") && page.contains("<i><%= f.upcase %></i>") && page.contains("</form></div>"), "{page}");
    assert!(!page.contains("f.text_field"), "{page}");
}
