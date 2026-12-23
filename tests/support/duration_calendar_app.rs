//! A Duration moves a Time by the calendar, as Rails does, wherever it was held on the way.
//! The expected values are Active Support 8.1.4's own.

use super::emit_and_run;

const MODEL: &str = r##"
  LEASE = 1.month

  def self.duration_got
    t = Time.utc(2020, 1, 31, 3, 4, 5)
    leap = Time.utc(2020, 2, 29, 3, 4, 5)
    count = 13
    held = 1.month + 1.day
    [
      (t + 1.month).to_s,
      (t - 1.month).to_s,
      (t + 1.year + 1.month).to_s,
      (t + LEASE).to_s,
      (t - LEASE).to_s,
      (t + count.months).to_s,
      (t + held).to_s,
      (t - held).to_s,
      (t + (1.day + 1.month)).to_s,
      (t + 2.weeks).to_s,
      (t + 90.minutes).to_s,
      (t + 1.month * 2).to_s,
      (t + 4.months / 2).to_s,
      (t + -1.month).to_s,
      (leap + 1.year).to_s,
      (leap - 4.years).to_s,
      LEASE.inspect,
      (1.day + 2.hours).inspect,
      (1.year + 1.month + 3.days).inspect,
      (2.weeks - 1.day).inspect,
      1.second.inspect,
      (1.month + 1.day - 1.month).inspect,
      LEASE.to_i,
      (1.month + 1.day).to_i,
      1.year == 31556952,
      1.month > 4.weeks,
    ]
  end

  def self.duration_ago
    [1.month.ago.month, LEASE.ago.day, 1.year.from_now.year, 1.month.ago.to_i]
  end

  def self.zoned_time_moved
    [
      (Time.at(1583600400).in_time_zone("America/New_York") + 24.hours).hour,
      (Time.at(1583600400).in_time_zone("America/New_York") + 1.day).hour,
      (Time.at(1583600400).in_time_zone("America/New_York") + 1.month).utc.to_s,
    ]
  end

  def self.utc_time_moved
    [Time.utc(2020, 1, 31, 20, 4, 5).next_month.utc.to_s, (Time.utc(2020, 1, 31, 20, 4, 5) + 1.month).utc.to_s, Time.utc(2020, 1, 31, 20, 4, 5).tomorrow.utc.to_s]
  end
"##;

pub const SCRIPT: &str = r##"want = [
  "2020-02-29 03:04:05 UTC",
  "2019-12-31 03:04:05 UTC",
  "2021-02-28 03:04:05 UTC",
  "2020-02-29 03:04:05 UTC",
  "2019-12-31 03:04:05 UTC",
  "2021-02-28 03:04:05 UTC",
  "2020-03-01 03:04:05 UTC",
  "2019-12-30 03:04:05 UTC",
  "2020-03-01 03:04:05 UTC",
  "2020-02-14 03:04:05 UTC",
  "2020-01-31 04:34:05 UTC",
  "2020-03-31 03:04:05 UTC",
  "2020-03-31 03:04:05 UTC",
  "2019-12-31 03:04:05 UTC",
  "2021-02-28 03:04:05 UTC",
  "2016-02-29 03:04:05 UTC",
  "1 month",
  "1 day and 2 hours",
  "1 year, 1 month, and 3 days",
  "2 weeks and -1 days",
  "1 second",
  "1 day",
  2629746,
  2716146,
  true,
  true,
]
got = Article.duration_got
want.each_with_index { |value, i| raise "#{i}: want #{value.inspect}, got #{got[i].inspect}" unless got[i] == value }
raise "size" unless got.size == want.size
now = ActiveSupport.now
earlier = ActiveSupport.months_ago(now, 1)
ago = Article.duration_ago
raise "ago: #{ago.inspect}" unless ago[0] == earlier.getutc.month && (ago[3] - earlier.to_i).abs <= 2
ActiveSupport.set_default_zone("Asia/Tokyo")
moved = Article.utc_time_moved
raise "zone: #{moved.inspect}" unless moved == ["2020-02-29 20:04:05 UTC", "2020-02-29 20:04:05 UTC", "2020-02-01 20:04:05 UTC"]
ActiveSupport.set_default_zone("America/New_York")
moved = Article.zoned_time_moved
raise "clock change: #{moved.inspect}" unless moved == [13, 12, "2020-04-07 16:00:00 UTC"]
puts "duration calendar passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit("app/models/article.rb", "class Article < ApplicationRecord\n", &format!("class Article < ApplicationRecord\n{MODEL}"))
}
