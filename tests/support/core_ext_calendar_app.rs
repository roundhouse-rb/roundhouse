//! ActiveSupport calls that `check` passed and the program answered wrongly or not at all.
//! The expected values are Active Support 8.1.4's own.

use super::emit_and_run;

const MODEL: &str = r##"
  def self.core_ext_calendar_got
    [
      Date.new(2020, 5, 17).beginning_of_quarter.iso8601,
      Date.new(2020, 5, 17).end_of_quarter.iso8601,
      Date.new(2020, 12, 1).end_of_quarter.iso8601,
      Date.new(2020, 5, 17).quarter,
      Date.new(2020, 11, 30).next_quarter.iso8601,
      Date.new(2020, 5, 31).prev_quarter.iso8601,
      Date.new(2020, 5, 17).monday.iso8601,
      Date.new(2020, 5, 13).sunday.iso8601,
      Date.new(2020, 5, 15).next_weekday.iso8601,
      Date.new(2020, 5, 16).next_weekday.iso8601,
      Date.new(2020, 5, 13).next_weekday.iso8601,
      Date.new(2020, 5, 18).prev_weekday.iso8601,
      Date.new(2020, 5, 17).prev_weekday.iso8601,
      Date.new(2020, 5, 13).prev_weekday.iso8601,
      Date.new(2020, 5, 17).next_occurring(:monday).iso8601,
      Date.new(2020, 5, 17).next_occurring(:sunday).iso8601,
      Date.new(2020, 5, 17).prev_occurring(:monday).iso8601,
      Date.new(2020, 5, 17).prev_occurring(:sunday).iso8601,
      Date.new(2020, 2, 29).advance(years: 1, months: 1).iso8601,
      Date.new(2020, 1, 31).advance(months: 1, days: 2).iso8601,
      Date.new(2020, 5, 17).advance(weeks: -1).iso8601,
      Date.new(2020, 5, 17).change(day: 1).iso8601,
      Date.new(2020, 5, 17).change(year: 2019, month: 2).iso8601,
      Time.utc(2020, 5, 17, 3, 4, 5).beginning_of_quarter.to_s,
      Time.utc(2020, 5, 17, 3, 4, 5).end_of_quarter.to_s,
      Time.utc(2020, 5, 17, 3, 4, 5).quarter,
      Time.utc(2020, 11, 30, 3, 4, 5).next_quarter.to_s,
      Time.utc(2020, 5, 15, 3, 4, 5).next_weekday.to_s,
      Time.utc(2020, 5, 18, 3, 4, 5).prev_weekday.to_s,
      Time.utc(2020, 5, 17, 3, 4, 5).next_occurring(:friday).to_s,
      Time.utc(2020, 5, 17, 3, 4, 5).advance(days: 1, hours: 2).to_s,
      Time.utc(2020, 2, 29, 3, 4, 5).advance(years: 1, months: 1, seconds: -5).to_s,
      Time.utc(2020, 5, 17, 3, 4, 5).ago(60).to_s,
      Time.utc(2020, 5, 17, 3, 4, 5).since(60).to_s,
      Time.utc(2020, 5, 17, 3, 4, 5).in(60).to_s,
      Time.utc(2020, 5, 17, 3, 4, 5).seconds_since_midnight,
      Time.utc(2020, 5, 17, 3, 4, 5).seconds_until_end_of_day,
      Time.days_in_month(2, 2020),
      Time.days_in_month(2, 2021),
      [{ a: 1, b: 2 }].pick(:a),
      [{ a: 1, b: 2 }].pick(:a, :b),
      [{ a: 1, b: 2 }, { a: 3, b: 4 }].pluck(:a, :b),
      (1..3).overlaps?(3..5),
      (1...3).overlaps?(3..5),
      "foo\n\nbar\n".indent(2),
      "\tfoo\nbar".indent(1),
      "foo\n\nbar".indent(1, "-", true),
      1.ordinal,
      112.ordinal,
      "Ærøskøbing Ñandú".parameterize,
      "^très|Jolie-- ".parameterize,
      "日本 go".parameterize,
      1234567.to_fs(:human),
      1234567.to_fs(:human_size),
      123.to_fs(:currency),
      123.5.to_fs(:currency, precision: 0),
      12.to_fs(:percentage, precision: 1),
      5551234.to_fs(:phone),
      1234.56.to_fs(:rounded, precision: 1),
    ]
  end

  def self.zoned_calendar_got
    [
      Time.at(1581147000).in_time_zone("America/New_York").advance(months: 1, days: 1).utc.to_s,
      Time.at(1581147000).in_time_zone("America/New_York").advance(months: 1).utc.to_s,
      Time.at(1583600400).in_time_zone("America/New_York").advance(hours: 24).hour,
      Time.at(1583600400).in_time_zone("America/New_York").advance(days: 1).hour,
      Time.at(1583600400).in_time_zone("America/New_York").beginning_of_quarter.utc.to_s,
      Time.at(1583600400).in_time_zone("America/New_York").end_of_quarter.utc.to_s,
      Time.at(1604206800).in_time_zone("America/New_York").change(hour: 1).utc.to_s,
      Time.utc(2020, 5, 17).beginning_of_quarter.to_s,
      Time.utc(2020, 5, 17).end_of_quarter.to_s,
      Time.utc(2020, 1, 31, 20, 4, 5).next_month.to_s,
      Time.utc(2020, 1, 31, 20, 4, 5).next_occurring(:monday).to_s,
      Time.at(0, 123456789, :nsec).utc.seconds_since_midnight,
    ]
  end
"##;

const SCRIPT: &str = r##"want = [
  "2020-04-01",
  "2020-06-30",
  "2020-12-31",
  2,
  "2021-02-28",
  "2020-02-29",
  "2020-05-11",
  "2020-05-17",
  "2020-05-18",
  "2020-05-18",
  "2020-05-14",
  "2020-05-15",
  "2020-05-15",
  "2020-05-12",
  "2020-05-18",
  "2020-05-24",
  "2020-05-11",
  "2020-05-10",
  "2021-03-28",
  "2020-03-02",
  "2020-05-10",
  "2020-05-01",
  "2019-02-17",
  "2020-04-01 00:00:00 UTC",
  "2020-06-30 23:59:59 UTC",
  2,
  "2021-02-28 03:04:05 UTC",
  "2020-05-18 03:04:05 UTC",
  "2020-05-15 03:04:05 UTC",
  "2020-05-22 03:04:05 UTC",
  "2020-05-18 05:04:05 UTC",
  "2021-03-28 03:04:00 UTC",
  "2020-05-17 03:03:05 UTC",
  "2020-05-17 03:05:05 UTC",
  "2020-05-17 03:05:05 UTC",
  11045.0,
  75354,
  29,
  28,
  1,
  [1, 2],
  [[1, 2], [3, 4]],
  true,
  false,
  "  foo\n\n  bar\n",
  "\t\tfoo\n\tbar",
  "-foo\n-\n-bar",
  "st",
  "th",
  "aeroskobing-nandu",
  "tres-jolie",
  "go",
  "1.23 Million",
  "1.18 MB",
  "$123.00",
  "$124",
  "12.0%",
  "555-1234",
  "1234.6",
]
got = Article.core_ext_calendar_got
want.each_with_index { |value, i| raise "#{i}: want #{value.inspect}, got #{got[i].inspect}" unless got[i] == value }
raise "size" unless got.size == want.size
zoned = [
  "2020-03-09 06:30:00 UTC",
  "2020-03-08 07:30:00 UTC",
  13,
  12,
  "2020-01-01 05:00:00 UTC",
  "2020-04-01 03:59:59 UTC",
  "2020-11-01 05:00:00 UTC",
  "2020-04-01 00:00:00 UTC",
  "2020-06-30 23:59:59 UTC",
  "2020-02-29 20:04:05 UTC",
  "2020-02-03 20:04:05 UTC",
  0.123456,
]
# Not the first rows under Asia/Tokyo: a Time names no zone of its own on Spinel, where one presented in a zone that
# is not the app's keeps the offset it has.
{ "America/New_York" => 0, "Asia/Tokyo" => NAMED_ROWS }.each do |zone, from|
  ActiveSupport.set_default_zone(zone)
  got = Article.zoned_calendar_got
  zoned.each_with_index { |value, i| raise "#{zone} #{i}: want #{value.inspect}, got #{got[i].inspect}" unless i < from || got[i] == value }
end
raise "pick" unless ActiveSupport.pick([false], [:a]).nil?
puts "core ext calendar passed"
"##;

/// `named_zones`: whether a Time keeps the zone it was put in (CRuby and JRuby).
pub fn script(named_zones: bool) -> String {
    SCRIPT.replace("NAMED_ROWS", if named_zones { "0" } else { "7" })
}

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit("app/models/article.rb", "class Article < ApplicationRecord\n", &format!("class Article < ApplicationRecord\n{MODEL}"))
}
