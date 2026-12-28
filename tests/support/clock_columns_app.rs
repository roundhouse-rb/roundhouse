//! The expected lines are Rails 8.1.4's, for UTC and for `America/Los_Angeles` (#3384).

use super::emit_and_run;

pub const TEST: &str = "test/controllers/shifts_controller_test.rb";

const SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define do
  create_table "shifts", force: :cascade do |t|
    t.string "name"
    t.time "opens"
    t.time "closes", default: "2000-01-01 09:30:00", null: false
    t.time "rests", default: "12:15"
  end
end
"#;

const MODEL: &str = r##"class Shift < ApplicationRecord
  def self.show(t)
    t.nil? ? "nil" : t.strftime("%F %T %z")
  end

  # Not the whole text: this tree writes the fraction Rails leaves out when it is zero.
  def self.stored(id)
    connection.select_value("select opens from shifts where id = #{id}").to_s[0, 19].to_s
  end

  def self.written
    out = []
    ["3:04", "3:04 PM", "2026-05-06 07:08", "12:30 am", "03:04+09:00", "24:00", "5", "junk", "25:00", ""].each do |text|
      s = Shift.create!(name: "w", opens: text)
      out << "#{text}|#{show(s.opens)}|#{stored(s.id)}|#{show(Shift.find(s.id).opens)}"
    end
    s = Shift.create!(name: "t", opens: Time.utc(2026, 5, 6, 7, 8, 9))
    out << "time|#{show(s.opens)}|#{stored(s.id)}|#{show(Shift.find(s.id).opens)}"
    s = Shift.create!(name: "z", opens: Time.zone.local(2026, 7, 6, 10, 0))
    out << "summer|#{show(s.opens)}|#{stored(s.id)}"
    out
  end

  def self.changed_over
    out = []
    s = Shift.find(Shift.create!(name: "a", opens: "15:04").id)
    out << "read|#{show(s[:opens])}|#{show(s.read_attribute(:opens))}|#{show(s.attributes["opens"])}|#{show(s.closes)}|#{show(s.rests)}"
    s.opens = "3:04 pm"
    out << "same|#{s.changed?}"
    s.write_attribute(:opens, "05:06")
    out << "was|#{s.opens_changed?}|#{show(s.opens_was)}|#{show(s.changes["opens"][1])}"
    s.save!
    out << "saved|#{show(s.saved_change_to_opens[0])}|#{stored(s.id)}"
    s.update!(opens: "07:08")
    out << "update|#{stored(s.id)}"
    s.update_columns(opens: "08:09")
    out << "update_columns|#{stored(s.id)}"
    s.opens = nil
    out << "nil|#{show(s.opens)}"
    out
  end

  def self.in_bulk
    Shift.delete_all
    Shift.insert_all([{ name: "i", opens: "3:04" }, { name: "j", opens: Time.utc(2026, 7, 6, 7, 8) }])
    out = Shift.order(:name).map { |s| "insert_all|#{stored(s.id)}|#{show(s.opens)}" }
    Shift.where(name: "i").update_all(opens: "4:05")
    out << "update_all|#{stored(Shift.find_by!(name: "i").id)}"
    out
  end

  def self.queried
    Shift.delete_all
    Shift.create!(name: "a", opens: "03:04")
    Shift.create!(name: "b", opens: "12:30")
    Shift.create!(name: "c", opens: "23:59:59")
    Shift.create!(name: "d", opens: nil)
    first = Shift.find_by!(name: "a")
    out = []
    out << "string|#{Shift.where(opens: "3:04 AM").count}|#{Shift.where(opens: "junk").count}|#{Shift.where.not(opens: "03:04").count}"
    out << "time|#{Shift.where(opens: Time.utc(2026, 5, 6, 3, 4)).count}|#{Shift.where(opens: Time.zone.local(2026, 1, 6, 3, 4)).count}"
    out << "own|#{Shift.where(opens: first.opens).count}|#{Shift.where("opens = ?", first.opens).count}"
    out << "list|#{Shift.where(opens: ["03:04", "12:30"]).count}|#{Shift.where(opens: ["03:04", nil]).count}"
    out << "range|#{Shift.where(opens: "03:00".."12:30").count}|#{Shift.where(opens: "03:04"..."12:30").count}|#{Shift.where(opens: "03:00"..).count}"
    out << "find_by|#{Shift.find_by(opens: "03:04").nil?}|#{Shift.exists?(opens: "12:30")}"
    out << "order|#{Shift.where.not(opens: nil).order(:opens).map(&:name).join}"
    out << "pluck|#{Shift.order(:name).pluck(:opens).map { |t| show(t) }.join(",")}|#{show(Shift.order(:name).pick(:opens))}"
    out << "extremes|#{show(Shift.minimum(:opens))}|#{show(Shift.maximum(:opens))}"
    out << "group|#{Shift.group(:opens).count.map { |k, v| show(k) + "=" + v.to_s }.sort.join(",")}"
    out << "json|#{first.as_json(only: [:opens]).to_json}|#{first.to_json(only: [:closes])}"
    out
  end

  def self.lines
    written + changed_over + in_bulk + queried
  end
end
"##;

const CONTROLLER: &str = r#"class ShiftsController < ApplicationController
  def show
    @shift = Shift.find(params[:id])
  end

  def create
    @shift = Shift.create!(shift_params)
    render :show
  end

  def update
    @shift = Shift.find(params[:id])
    @shift.update(shift_params)
    render :show
  end

  private

  def shift_params
    params.require(:shift).permit(:name, :opens)
  end
end
"#;

const VIEW: &str = "json.extract! @shift, :name, :opens\njson.closes @shift.closes\njson.utc @shift.opens.utc\n";

const FIXTURES: &str = "quoted: { name: quoted, opens: \"09:30\" }\nday: { name: day, opens: 2026-05-06 07:08:09 }\nhalf: { name: half, opens: 3:04 PM }\nerb: { name: erb, opens: <%= Time.utc(2026, 7, 6, 7, 8, 9).to_fs(:db).inspect %> }\n";

fn requests(zoned: bool) -> String {
    let (fixtures, shown, created, updated, parts) = if zoned {
        (
            "quoted 01:30:00 -0800,day 23:08:09 -0800,half 07:04:00 -0800,erb 23:08:09 -0800",
            r#""opens":"2000-01-01T01:30:00.000-08:00","closes":"2000-01-01T01:30:00.000-08:00","utc":"2000-01-01T09:30:00.000Z""#,
            r#""opens":"2000-01-01T15:04:00.000-08:00","closes":"2000-01-01T01:30:00.000-08:00","utc":"2000-01-01T23:04:00.000Z""#,
            r#""opens":"2000-01-01T17:45:00.000-08:00","closes":"2000-01-01T01:30:00.000-08:00","utc":"2000-01-02T01:45:00.000Z""#,
            r#""opens":"2000-01-01T18:20:00.000-08:00","closes":"2000-01-01T01:30:00.000-08:00","utc":"2000-01-02T02:20:00.000Z""#,
        )
    } else {
        (
            "quoted 09:30:00 +0000,day 07:08:09 +0000,half 15:04:00 +0000,erb 07:08:09 +0000",
            r#""opens":"2000-01-01T09:30:00.000Z","closes":"2000-01-01T09:30:00.000Z","utc":"2000-01-01T09:30:00.000Z""#,
            r#""opens":"2000-01-01T15:04:00.000Z","closes":"2000-01-01T09:30:00.000Z","utc":"2000-01-01T15:04:00.000Z""#,
            r#""opens":"2000-01-01T17:45:00.000Z","closes":"2000-01-01T09:30:00.000Z","utc":"2000-01-01T17:45:00.000Z""#,
            r#""opens":"2000-01-01T18:20:00.000Z","closes":"2000-01-01T09:30:00.000Z","utc":"2000-01-01T18:20:00.000Z""#,
        )
    };
    format!(
        r##"require "test_helper"

class ShiftsControllerTest < ActionDispatch::IntegrationTest
  test "fixtures, submitted times and jbuilder" do
    loaded = %w[quoted day half erb].map {{ |n| "#{{n}} #{{Shift.find_by!(name: n).opens.strftime("%T %z")}}" }}
    assert_equal {fixtures:?}, loaded.join(",")
    get shift_url(shifts(:quoted), format: :json)
    assert_equal '{{"name":"quoted",{shown}}}', response.body
    post shifts_url(format: :json), params: {{ shift: {{ name: "a", opens: "3:04 PM" }} }}
    assert_equal '{{"name":"a",{created}}}', response.body
    shift = Shift.find_by!(name: "a")
    patch shift_url(shift, format: :json), params: {{ shift: {{ opens: "17:45" }} }}
    assert_equal '{{"name":"a",{updated}}}', response.body
    patch shift_url(shift, format: :json), params: {{ shift: {{ "opens(4i)" => "18", "opens(5i)" => "20" }} }}
    assert_equal '{{"name":"a",{parts}}}', response.body
  end
end
"##
    )
}

pub fn app(zoned: bool) -> emit_and_run::Overlay {
    let zone = if zoned { "    config.time_zone = \"America/Los_Angeles\"\n" } else { "" };
    emit_and_run::empty_app()
        .write("config/application.rb", &format!("module Rota\n  class Application < Rails::Application\n    config.load_defaults 8.1\n{zone}  end\nend\n"))
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :shifts, only: [:show, :create, :update]\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/shift.rb", MODEL)
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/shifts_controller.rb", CONTROLLER)
        .write("app/views/shifts/show.json.jbuilder", VIEW)
        .write("test/fixtures/shifts.yml", FIXTURES)
        .write(TEST, &requests(zoned))
}

pub fn script(zoned: bool) -> String {
    let want = if zoned { include_str!("clock_columns/los_angeles.txt") } else { include_str!("clock_columns/utc.txt") };
    format!(
        "want = {want:?}.lines.map(&:chomp)\ngot = Shift.lines\nraise \"#{{got.length}} lines, not #{{want.length}}\" unless got.length == want.length\ngot.zip(want).each {{ |line, other| raise \"want #{{other}}\\ngot  #{{line}}\" unless line == other }}\nputs \"time columns passed\"\n"
    )
}
