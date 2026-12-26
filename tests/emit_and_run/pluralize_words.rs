//! `pluralize(count, word)` takes Rails' plural of the word, not the word and an `s`: written out in a helper or a
//! template, or known only at run time. The expected text is Action View 8.1.4's own.

use super::emit_and_run;
use super::app_plurals_app;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/helpers/articles_helper.rb",
            "module ArticlesHelper
  def held(count, word) = pluralize(count, word)
  def written(count) = [pluralize(count, \"category\"), pluralize(count, \"child\"), pluralize(count, \"news\"), pluralize(count, \"CHILD\"), pluralize(count, \"Woman\"), pluralize(count, \"comment\")].join(\", \")
end
",
        )
        .write(
            "app/views/articles/show.html.erb",
            "<%= pluralize(2, \"box\") %>|<%= pluralize(1, \"box\") %>|<%= pluralize(3, \"city\") %>|<%= pluralize(2, \"user\", \"folks\") %>|<%= held(2, @article.title) %>|<%= held(1, @article.title) %>|<%= written(2) %>|<%= written(1) %>",
        )
}

const SCRIPT: &str = r##"got = Views::Articles.show(Article.new(title: "status", body: "A body long enough."))
want = "2 boxes|1 box|3 cities|2 folks|2 statuses|1 status|2 categories, 2 children, 2 news, 2 Children, 2 Women, 2 comments|1 category, 1 child, 1 news, 1 CHILD, 1 Woman, 1 comment"
raise got unless got.strip == want
puts "plurals passed"
"##;

#[test]
fn a_counted_word_takes_its_plural() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("plurals passed"), "{}", run.stdout);
}

/// A strict target's runtime only adds an `s`, so a word written out is settled at compile time.
#[test]
fn a_strict_target_is_handed_the_plural() {
    let (emitted, _) = app().emit(roundhouse::project::BuildTarget::Rust);
    let page = std::fs::read_to_string(emitted.join("src/views/articles.rs")).expect("the page");
    assert!(page.contains("\"boxes\"") && page.contains("\"cities\""), "{page}");
}

#[test]
fn a_word_known_only_at_run_time_takes_the_app_s_own_plural() {
    let run = app_plurals_app::app().run_ruby(app_plurals_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("app plurals passed"), "{}", run.stdout);
}

/// The runtime a strict target loads would write `2 categorys`, so a word it learns when it runs is an error there.
#[test]
fn a_strict_target_refuses_a_word_known_only_at_run_time() {
    let page = |text: &str| emit_and_run::real_blog().write("app/views/articles/show.html.erb", text).emit(roundhouse::project::BuildTarget::Rust).1;
    for text in ["<%= pluralize(2, @article.title) %>", "<%= pluralize(2, @article.title, plural: nil) %>", "<%= pluralize(2, \"category\", nil) %>"] {
        let errors = page(text);
        assert!(errors.iter().any(|e| e.contains("pluralize not supported (rust)")), "{text}: {errors:?}");
    }
    for text in ["<%= pluralize(2, \"category\") %>", "<%= pluralize(2, @article.title, \"things\") %>", "<%= pluralize(2, \"comment\", nil) %>", "<%= pluralize(1, @article.title) %>"] {
        let errors = page(text);
        assert!(errors.is_empty(), "{text}: {errors:?}");
    }
}
