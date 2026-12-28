//! A record read and written by a String name, in a local and written out. The expected lines are ActiveRecord 8.1.4's.

use super::emit_and_run;

pub const SCRIPT: &str = "IndexProbe.run\n";

pub const EXPECTED: &str = r##""Hello"
"Hello"
"Hello"
[5, 34]
Changed
Another body long enough.
nil
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/index_probe.rb", r##"class IndexProbe
  def self.run
    a = Article.create!(title: "Hello", body: "A body long enough for validation.")
    key = +"title"
    puts a[key].inspect
    puts a["title"].inspect, a[:title].inspect
    puts %w[title body].map { |name| a[name].length }.inspect
    a[key] = "Changed"
    puts a.title
    a["body"] = "Another body long enough."
    puts a[:body]
    puts a["nothing"].inspect
  end
end
"##)
}
