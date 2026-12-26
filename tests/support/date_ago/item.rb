class Item < ApplicationRecord
  def self.day = Date.new(2025, 3, 31)
  def self.time = Time.zone.local(2025, 3, 31, 15, 30)
  def self.back(from, span) = from.ago(span)
  def self.month_back = back(time, 1.month)

  def month_before = day.ago(1.month)
  def two_hours_on = at.since(2.hours)

  def self.answers
    [
      day.ago(1.month), day.ago(3.months), day.since(1.month), day.since(90), day.in(1.day), day.ago(1.year + 2.days), day.ago(1.5),
      day.ago(3.months).beginning_of_month.to_date, day.since(36.hours).to_date,
      time.ago(1.month), time.since(90), time.in(2.weeks), time.ago(1.day + 30.minutes)
    ]
  end

  def self.within = where(at: day.ago(1.month)..day).order(:id).pluck(:name)
  def self.within_before = Item.where(at: day.ago(1.month)...day, day: Date.new(2024, 2, 29)).pluck(:name)
  def self.from_day = Item.order(:id).where(at: day..day.since(1.day)).pluck(:name)
  def self.found = Item.find_by(at: day.ago(1.month)..day, name: "in").name
  def self.at_time = [where(day: Time.zone.local(2024, 2, 29, 5)).pluck(:name), find_by(day: Time.zone.local(2024, 2, 29, 23))&.name]
  def self.asked_at(name) = find_by(name: name)&.at
  # A Time that may be nil, asked of the date column: the day it falls on, and no bound where there is none.
  def self.on_days = %w[in none].map { |name| [where(day: asked_at(name)..Date.new(2025, 3, 1)).pluck(:name), where(day: asked_at(name)).count] }
  def self.on_day = where(day: Date.new(2024, 2, 28)..Date.new(2024, 2, 28).since(1.day)).pluck(:name)

  def self.seed
    item = create!(name: "in", day: Date.new(2024, 2, 29), at: Time.zone.local(2025, 3, 1, 9))
    create!(name: "before", at: Time.zone.local(2025, 2, 27, 23, 59))
    create!(name: "march", day: Date.new(2025, 3, 1))
    create!(name: "after", at: Time.zone.local(2025, 3, 31, 12))
    item
  end

  def self.compared(time, date)
    [time < date, time <= date, time == date, time != date, time >= date, time > date, time <=> date,
     date < time, date <= time, date == time, date >= time, date > time, date <=> time]
  end

  def self.compared_around
    [Time.zone.local(2025, 3, 31, 8, 59), Time.zone.local(2025, 3, 31, 9), Time.zone.local(2025, 3, 31, 10)].map { |time| compared(time, day) }
  end

  # A DateTime, and a day of the calendar before 1582.
  def self.compared_apart
    [compared(DateTime.iso8601("2025-03-31T00:00:00+00:00"), day), compared(DateTime.iso8601("2025-03-31T09:30:00+09:00"), day)] +
      [5, 10, 11, 12].map { |of_march| compared(Time.utc(1500, 3, of_march), Date.new(1500, 3, 1)) }
  end

  def due? = !day.nil? && day < at
  def same? = day == at
  def self.through(rows) = rows.where(at: day.ago(1.month)..day).pluck(:name)
  def self.through_all = through(Item.order(:id))
end
