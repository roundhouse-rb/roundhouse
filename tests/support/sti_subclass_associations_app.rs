//! `has_many` and `has_one` in a subclass of a concrete model: the key named after the subclass, the `as:` type after the
//! model, and a `dependent:` that acts for the subclass's records alone, however they were loaded. Expected: Rails 8.1.4.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/photo.rb", "class Photo < ApplicationRecord\n  before_destroy { throw :abort if name == \"kept\" }\nend\n")
        .write("app/models/upload.rb", "class Upload < ApplicationRecord\nend\n")
        .write("app/models/seat.rb", "class Seat < ApplicationRecord\nend\n")
        .write("app/models/item.rb", "class Item < ApplicationRecord\nend\n")
        .write("app/models/ticket_item.rb", "class TicketItem < Item\n  has_many :photos, dependent: :destroy\n  has_many :uploads, as: :owner, dependent: :delete_all\n  has_one :seat, dependent: :destroy\n  has_many :tags, dependent: :destroy\nend\n")
        .write("app/models/ticket_item/tag.rb", "class TicketItem::Tag < ApplicationRecord\n  self.table_name = \"item_tags\"\nend\n")
        .write("app/models/tag.rb", "class Tag < ApplicationRecord\nend\n")
        .write("app/models/vip_item.rb", "class VipItem < TicketItem\nend\n")
        .write("app/models/plain_item.rb", "class PlainItem < Item\nend\n")
        .write("app/models/loose_item.rb", "class LooseItem < Item\n  has_many :notes, class_name: \"::Photo\", foreign_key: :item_id, dependent: :nullify\nend\n")
        .write("app/models/coded_item.rb", "class CodedItem < Item\n  has_many :shots, class_name: \"Photo\", foreign_key: :item_id, primary_key: :code, dependent: :delete_all\n  has_many :files, -> { where(name: \"mine\") }, class_name: \"Upload\", as: :owner\nend\n")
        .write("app/models/held_item.rb", "class HeldItem < Item\n  has_many :seats, foreign_key: :ticket_item_id, dependent: :restrict_with_error\n  has_one :record, class_name: \"Photo\", foreign_key: :item_id, dependent: :destroy\nend\n")
        .write("app/models/item_run.rb", RUN)
}

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table "items" do |t|
    t.string "type"
    t.string "name"
    t.integer "code"
  end
  create_table "photos" do |t|
    t.integer "ticket_item_id"
    t.integer "item_id"
    t.string "name"
  end
  create_table "uploads" do |t|
    t.string "owner_type"
    t.integer "owner_id"
    t.string "name"
  end
  create_table "item_tags" do |t|
    t.integer "ticket_item_id"
  end
  create_table "tags" do |t|
    t.integer "ticket_item_id"
  end
  create_table "seats" do |t|
    t.integer "ticket_item_id"
  end
end
"#;

const RUN: &str = r#"class ItemRun
  def self.lines
    ticket = TicketItem.create!(name: "t")
    ticket.photos.create!(name: "p")
    ticket.uploads.create!(name: "u")
    ticket.create_seat!
    vip = VipItem.create!(name: "v")
    vip.photos.create!(name: "vp")
    lines = [Photo.order(:id).pluck(:ticket_item_id) == [ticket.id, vip.id], Upload.first.owner_type, ticket.photos.map(&:name), VipItem.find(vip.id).photos.count]
    plain = PlainItem.create!(name: "q")
    Photo.create!(name: "same id", ticket_item_id: plain.id)
    Upload.create!(name: "same id", owner_type: "Item", owner_id: plain.id)
    Seat.create!(ticket_item_id: plain.id)
    Item.find(plain.id).destroy
    lines << [Photo.count, Upload.count, Seat.count]
    Item.find(ticket.id).destroy
    vip.destroy
    lines << [Photo.pluck(:name), Upload.pluck(:name), Seat.count]
    loose = LooseItem.create!(name: "l")
    loose.notes.create!(name: "n")
    lines << [loose.notes.first.class.name, LooseItem.find(loose.id).notes.map(&:name)]
    loose.destroy
    lines << Photo.where(name: "n").pluck(:item_id)
    tagged = TicketItem.create!(name: "g")
    tagged.tags.create!
    Tag.create!(ticket_item_id: tagged.id)
    lines << [tagged.tags.first.class.name, TicketItem::Tag.count]
    Item.find(tagged.id).destroy
    lines << [TicketItem::Tag.count, Tag.count]
    held = TicketItem.create!(name: "h")
    held.photos.create!(name: "kept")
    lines << [Item.find(held.id).destroy == false, Item.exists?(held.id), Photo.where(name: "kept").count]
    lines + more
  end

  def self.more
    coded = CodedItem.create!(name: "c", code: 77)
    Photo.create!(name: "coded", item_id: 77)
    coded.files.create!(name: "mine")
    Upload.create!(name: "other", owner_type: "Item", owner_id: coded.id)
    coded.destroy
    lines = [Photo.where(name: "coded").count, coded.files.map(&:name)]
    held = HeldItem.create!(name: "r")
    seat = Seat.create!(ticket_item_id: held.id)
    lines << [held.destroy, held.errors.full_messages]
    seat.destroy
    held.create_record!(name: "first")
    held.create_record!(name: "second")
    lines << Photo.where(name: ["first", "second"]).pluck(:name)
    Item.find(held.id).destroy
    lines << Photo.where(name: ["first", "second"]).count
  end
end
"#;

pub const SCRIPT: &str = r#"got = ItemRun.lines
want = [true, "Item", ["p"], 1, [3, 2, 2], [["same id"], ["same id"], 1], ["Photo", ["n"]], [nil], ["TicketItem::Tag", 1], [0, 1], [true, true, 1], 0, ["mine"], [false, ["Cannot delete record because dependent seats exist"]], ["second"], 0]
raise got.inspect unless got == want
puts "subclass associations passed"
"#;
