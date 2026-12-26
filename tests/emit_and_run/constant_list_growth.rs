//! Constants that join other constant lists fold only up to a length (#3163): a chain of them, each twice the one
//! before, asked ingest for 33,554,432 elements at the 25th.

use super::emit_and_run;

/// `{prefix}1` to `{prefix}25`, each joining the one before with itself.
fn chain(prefix: &str, join: &str) -> String {
    let mut out = format!("  {prefix}0 = %w[draft].freeze\n");
    for i in 1..=25 {
        out.push_str(&format!("  {prefix}{i} = {}\n", join.replace("LIST", &format!("{prefix}{}", i - 1))));
    }
    out
}

fn article(body: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "class Article < ApplicationRecord\n",
        &format!("class Article < ApplicationRecord\n{body}"),
    )
}

/// The first links of each chain still fold, so the validation that reads one is as Rails'.
#[test]
fn a_chain_of_doubled_lists_is_read_up_to_a_length() {
    // Not run past the emit for the 25th: Ruby builds that array too.
    let body = [chain("S", "[*LIST, *LIST].freeze"), chain("P", "LIST + LIST"), chain("H", "{ a: LIST, b: LIST }.values.flatten")].concat();
    let errors = article(&body).check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
}

#[test]
fn a_joined_list_validates_as_rails_does() {
    let run = article(
        r#"  LIVE = %w[published pinned].freeze
  ALL = [*LIVE, "draft"].freeze
  MORE = ALL + %w[archived]
  validates :title, inclusion: { in: MORE }
"#,
    )
    .run_ruby(
        "body = \"A body long enough.\"\nputs %w[published draft archived gone].map { |t| Article.new(title: t, body: body).valid? }.inspect\n",
    );
    run.assert_passes();
    assert!(run.stdout.contains("[true, true, true, false]"), "{}", run.stdout);
}

/// One element of the source adds one to the list, whatever the length of the list beside it.
#[test]
fn a_long_list_written_out_still_folds() {
    let words: Vec<String> = (0..5000).map(|i| format!("w{i}")).collect();
    let body = format!("  WORDS = %w[{}].freeze\n  OPEN = [*WORDS, \"other\"].freeze\n  validates :title, inclusion: {{ in: OPEN }}\n", words.join(" "));
    let run = article(&body).run_ruby(
        "body = \"A body long enough.\"\nputs %w[w0 w4999 other w5000].map { |t| Article.new(title: t, body: body).valid? }.inspect\n",
    );
    run.assert_passes();
    assert!(run.stdout.contains("[true, true, true, false]"), "{}", run.stdout);
}
