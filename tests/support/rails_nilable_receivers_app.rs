//! Rails' methods on a value that may be nil. The expected values are Rails 8.1.4's own.

use super::emit_and_run::{Overlay, real_blog};

pub fn app() -> Overlay {
    real_blog().write("app/models/figure.rb", r##"class Figure
  def self.half(text)
    n = "#{text}".to_i
    n > 1 ? n / 2.0 : nil
  end

  def self.whole(text)
    n = "#{text}".to_i
    n > 1 ? n * 1000 : nil
  end

  def self.shown(text)
    [half(text).to_fs(:delimited), whole(text).to_fs(:delimited, delimiter: "."), whole(text).to_fs(:human_size)]
  end

  def self.mixed(text)
    n = "#{text}".to_i
    [n + 0.5, n - 0.5, n * 1.5, n / 2.0, n % 1.5, n ** 0.5].map { |x| x.to_s }
  end

  def self.added(text)
    n = "#{text}".to_i
    n += 0.5
    n
  end

  def self.root(text)
    ("#{text}".to_i ** Rational(1, 2)).to_s
  end

  def self.mean(text)
    n = "#{text}".to_i
    n / 2.0
  end

  def self.day(text)
    "#{text}".to_date
  end

  def self.either(text)
    given = "#{text}" == "" ? Date.new(2020, 1, 31) : "#{text}"
    given.to_date
  end

  def self.touch_first
    article = Article.find_by(title: "figures")
    article.increment!(:id, 0)
    article.title
  end
end
"##)
}

pub const SCRIPT: &str = r##"def check(name, got, want) = got == want || raise("#{name}: want #{want.inspect}, got #{got.inspect}")
check "numbers", Figure.shown("5000"), ["2,500.0", "5.000.000", "4.77 MB"]
error = begin; Figure.shown("1"); rescue NoMethodError => e; e.message; end
check "nil", error, "undefined method 'to_fs' for nil"
check "an Integer with a Float", Figure.mixed("9"), ["9.5", "8.5", "13.5", "4.5", "0.0", "3.0"]
check "added in place", Figure.added("9").to_s, "9.5"
check "a root", Figure.root("9"), "3.0"
check "a mean", Figure.mean("9").to_s, "4.5"
check "a day", Figure.day("2020-02-29").to_s, "2020-02-29"
check "a day in words", Figure.day("3rd Feb 2001 04:05").to_s, "2001-02-03"
check "two digits", Figure.day("20-02-01").to_s, "0020-02-01"
check "a String or a Date", [Figure.either("2020-02-29").to_s, Figure.either("").to_s], ["2020-02-29", "2020-01-31"]
check "blank", [Figure.day(""), Figure.day(" \n")], [nil, nil]
check "no day", (begin; Figure.day("x"); rescue Date::Error => e; e.message; end), "invalid date"
Article.create!(title: "figures", body: "long enough a body")
check "a record", Figure.touch_first, "figures"
puts "nilable receivers passed"
"##;
