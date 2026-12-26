//! #1793: a word known only when it runs takes the plural `config/initializers/inflections.rb` gives it. The expected
//! words are Active Support 8.1.4's own with the same rules.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "config/initializers/inflections.rb",
            "ActiveSupport::Inflector.inflections(:en) do |inflect|\n  inflect.irregular \"gizmo\", \"gizmoz\"\n  inflect.irregular \"cow\", \"kine\"\n  inflect.irregular \"fish\", \"fishes\"\n  inflect.uncountable \"box\", \"Staff\"\n  inflect.plural \"quota\", \"quotae\"\n  inflect.uncountable \"widgit\"\n  inflect.irregular \"widgit\", \"widgitz\"\n  inflect.plural \"lamb\", \"series\"\nend\n",
        )
        .write("app/views/articles/show.html.erb", "<%= pluralize(2, @article.title) %>|<%= pluralize(1, @article.title) %>|<%= pluralize(2, \"fish\") %>|<%= pluralize(2, \"sheep\") %>")
}

pub const SCRIPT: &str = r##"{
  "gizmo" => "gizmoz", "Gizmo" => "Gizmoz", "GIZMO" => "Gizmoz", "gizmoz" => "gizmoz", "megagizmo" => "megagizmoz",
  "cow" => "kine", "Cow" => "Kine", "COW" => "Kine", "kine" => "kine", "brown cow" => "brown kine",
  "fish" => "fishes", "big fish" => "big fishes", "sheep" => "sheep", "box" => "box", "my_box" => "my_boxes",
  "a box" => "a box", "Staff" => "Staff", "quota" => "quotae", "quotas" => "quotaes", "person" => "people",
  "category" => "categories", "widgit" => "widgitz", "lamb" => "series", "status" => "statuses",
}.each do |word, plural|
  got = Views::Articles.show(Article.new(title: word))
  raise "#{word}: #{got}" unless got == "2 #{plural}|1 #{word}|2 fishes|2 sheep"
end
puts "app plurals passed"
"##;
