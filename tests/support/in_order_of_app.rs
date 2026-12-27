//! `in_order_of` on a model, a relation and an association, which none answered. The expected values are Rails 8.1.4's.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "blocks", force: :cascade do |t|
    t.string "domain"
    t.string "language"
    t.integer "severity", default: 0, null: false
    t.integer "weight"
    t.integer "list_id"
  end

  create_table "lists", force: :cascade do |t|
    t.string "name"
  end
end
"##;

const BLOCK: &str = r##"class Block < ApplicationRecord
  belongs_to :list, optional: true
  alias_attribute :host, :domain

  enum :severity, { silence: 0, suspend: 1, noop: 2 }

  scope :by_severity, -> { in_order_of(:severity, %w[noop silence suspend]).order(:domain) }
  scope :localized, ->(locale) { in_order_of(:language, [locale], filter: false).order(:id) }
end
"##;

const LIST: &str = r##"class List < ApplicationRecord
  has_many :blocks

  def ordered(ids) = blocks.in_order_of(:id, ids).map(&:domain)

  def held(ids)
    held = blocks
    held.in_order_of(:id, ids).map(&:domain)
  end

  def held_after_loading(ids)
    held = blocks
    held.each(&:domain)
    held.in_order_of(:id, ids).map(&:domain)
  end
end
"##;

/// In the app, so that it is compiled as an app's own code is.
const PROBE: &str = r##"module Probe
  def self.same(label, got, want)
    raise "#{label}: #{got.inspect}, not #{want.inspect}" unless got == want
  end

  def self.run
    [["a", "en", "suspend", 3], ["b", "ja", "silence", nil], ["c", "en", "noop", 1], ["it's", nil, "noop", 2]].each do |domain, language, severity, weight|
      Block.create!(domain: domain, language: language, severity: severity, weight: weight)
    end
    ids = Block.order(:id).ids
    wanted = [ids[2], ids[0]]
    same "on the class", Block.in_order_of(:id, wanted).pluck(:id), wanted
    same "with a limit", Block.in_order_of(:id, wanted).limit(1).pluck(:id), [ids[2]]
    same "after a condition", Block.where(language: "en").in_order_of(:id, ids.reverse).map(&:domain), %w[c a]
    same "an enum's labels", Block.by_severity.map(&:domain), ["c", "it's", "b", "a"]
    same "the others last", Block.localized("ja").map(&:domain), ["b", "a", "c", "it's"]
    same "a quote", Block.in_order_of(:domain, ["it's", "a"]).pluck(:domain), ["it's", "a"]
    same "nil", Block.in_order_of(:weight, [nil, 2, 1]).pluck(:domain), ["b", "it's", "c"]
    Block.create!(domain: "z,y")
    commas = Block.in_order_of(:domain, ["b", "z,y"])
    same "reversed, with a comma", [commas.last.domain, commas.reverse_order.map(&:domain)], ["z,y", ["z,y", "b"]]
    same "the last two", commas.last(2).map(&:domain), ["b", "z,y"]
    same "by an alias", [Block.in_order_of(:host, %w[c a]).pluck(:domain), Block.where(language: "en").in_order_of("host", %w[c a]).map(&:host)], [%w[c a], %w[c a]]
    Block.find_by!(domain: "z,y").destroy
    same "none", Block.in_order_of(:id, []).to_a, []
    same "a string name", Block.in_order_of("weight", [3, 1]).count, 2
    same "a condition after", Block.in_order_of(:id, wanted).where(domain: "a").pluck(:id), [ids[0]]
    list = List.create!(name: "l")
    Block.where(domain: %w[a b]).each { |block| block.update!(list_id: list.id) }
    same "an association", list.ordered(ids.reverse), %w[b a]
    same "one held", [list.held(ids.reverse), List.find(list.id).held(ids.reverse)], [%w[b a], %w[b a]]
    names = Block.includes(:list).in_order_of("lists.name", ["l"], filter: false).order(:id).map(&:domain)
    same "another table's column", names, ["a", "b", "c", "it's"]
    same "one held and loaded", list.held_after_loading(ids.reverse), %w[b a]
    "order passed"
  end
end
"##;

pub const SCRIPT: &str = "puts Probe.run\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/probe.rb", PROBE)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/block.rb", BLOCK)
        .write("app/models/list.rb", LIST)
}
