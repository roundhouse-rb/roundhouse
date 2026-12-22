//! `ActiveModel::Name.new(self, nil, "Post")` in a form object, Rails' way to answer `model_name` as another model.
//! The runtime's `Name` takes the six derived forms, so the Rails call raised ArgumentError (given 3, expected 6) the
//! first time the form was built. The expected forms are activemodel 8.1.4.1's.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const LOCALE: &str = "en:\n  activemodel:\n    models:\n      blog/article: Story\n";

/// The forms `ArticleForm.model_name` answers, for a form at `path` whose class body starts with `head`.
fn forms(path: &str, head: &str, locale: bool) -> String {
    let mut app = emit_and_run::real_blog().write(
        path,
        &format!("class ArticleForm\n{head}  def self.model_name\n    ActiveModel::Name.new(self, nil, \"Blog::Article\")\n  end\nend\n"),
    );
    if locale {
        app = app.write("config/locales/forms.en.yml", LOCALE);
    }
    let run = app.run_ruby(
        "n = ArticleForm.model_name\nputs [n.to_s, n.param_key, n.route_key, n.element, n.human, n.i18n_key].inspect\n",
    );
    assert!(run.program_succeeded(), "{}\n{}", run.stdout, run.stderr);
    run.stdout.clone()
}

fn expected(human: &str) -> String {
    format!("[\"Blog::Article\", \"blog_article\", \"blog_articles\", \"article\", \"{human}\", :\"blog/article\"]\n")
}

const INCLUDE: &str = "  include ActiveModel::Model\n  attr_accessor :title\n\n";

/// No `ActiveModel::Translation`, so Rails does not look the name up.
#[test]
fn a_plain_class_names_itself_as_another_model() {
    assert_eq!(forms("app/models/article_form.rb", "", true), expected("Article"));
}

/// Under `app/models` the include makes the class a tableless model, not a library class.
#[test]
fn a_form_object_in_app_models_names_itself_as_another_model() {
    assert_eq!(forms("app/models/article_form.rb", INCLUDE, false), expected("Article"));
    assert_eq!(forms("app/models/article_form.rb", INCLUDE, true), expected("Story"));
}

#[test]
fn a_form_object_elsewhere_names_itself_as_another_model() {
    assert_eq!(forms("app/services/article_form.rb", INCLUDE, false), expected("Article"));
    assert_eq!(forms("app/services/article_form.rb", INCLUDE, true), expected("Story"));
}

#[test]
fn an_extended_translation_looks_the_name_up() {
    let head = "  extend ActiveModel::Translation\n\n";
    assert_eq!(forms("app/services/article_form.rb", head, true), expected("Story"));
}
