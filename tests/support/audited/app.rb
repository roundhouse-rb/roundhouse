# file app/models/application_record.rb
class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
# file app/models/user.rb
class User < ApplicationRecord
end
# file app/models/shop_audit.rb
class ShopAudit < Audited::Audit # the app's own
  def shown_by = "#{self.class.name} of #{auditable_type}"

  scope :of_items, ->(shop_ids) { where(associated_type: "Shop", associated_id: shop_ids, auditable_type: "Item") }
end
# file app/models/shop.rb
class Shop < ApplicationRecord
  audited redacted: [:secret, :hidden_at]
  has_associated_audits
  has_many :items, dependent: :destroy
  enum :status, { draft: 0, live: 1 }
end
# file app/models/item.rb
class Item < ApplicationRecord
  belongs_to :shop, touch: true
  audited associated_with: :shop, except: [:shop_id]
end
# file app/models/label.rb
class Label < ApplicationRecord
  self.table_name = "items"
  audited only: :label, on: [:update, :destroy]
end
# file app/models/keyed_record.rb
class KeyedRecord < ApplicationRecord
  self.abstract_class = true
  self.primary_key = "key"
end
# file app/models/bolt.rb
class Bolt < ApplicationRecord
  audited
end
# file app/models/part.rb
class Part < KeyedRecord
  audited
end
# file app/models/recorder.rb
class Recorder
  def self.shown(audit)
    [audit.auditable_type, audit.action, audit.version, audit.audited_changes.to_a.sort_by(&:first), audit.comment, audit.associated_type, audit.username, audit.user_type].inspect
  end

  def self.trail(lines)
    ShopAudit.where("id > ?", @seen || 0).order(:id).each { |audit| lines << shown(audit) }
    @seen = ShopAudit.maximum(:id)
    lines
  end

  def self.changes
    lines = []
    shop = Shop.create!(name: "one", rate: "1.50", opened_on: Date.new(2025, 1, 2), secret: "s")
    lines << "create"
    trail(lines)
    shop.update!(name: "two", status: :live, secret: "t")
    lines << "update"
    trail(lines)
    shop.update!(updated_at: Time.utc(2025, 1, 2))
    lines << "only ignored columns"
    trail(lines)
    shop.audit_comment = "why"
    shop.save!
    lines << "a comment alone #{shop.audit_comment.inspect}"
    trail(lines)
    shop.touch(:visited_at)
    touched = ShopAudit.last.audited_changes
    lines << "touch #{touched.keys} #{touched["visited_at"].first.inspect} #{touched["visited_at"].last.nil?}"
    @seen = ShopAudit.maximum(:id)
    shop.touch(:hidden_at)
    lines << "touch of a redacted column #{ShopAudit.last.audited_changes.inspect}"
    @seen = ShopAudit.maximum(:id)
    shop.touch
    lines << "touch of no audited column"
    shop.update_columns(visited_at: Time.utc(2024, 1, 1))
    shop.update!(visited_at: Time.utc(2025, 1, 2, 3, 4, 5.678901r), opened_on: nil, rate: 2)
    lines << ShopAudit.last.audited_changes.slice("visited_at").transform_values(&:last).inspect
    shop.update!(visited_at: Time.utc(2026, 1, 2))
    trail(lines)
    item = shop.items.create!(label: "a", price: 1)
    item.update!(price: 2)
    lines << "an item"
    trail(lines)
    label = Label.create!(label: "x", price: 1)
    label.update!(price: 3)
    label.update!(label: "y")
    label.destroy!
    lines << "only and on"
    trail(lines)
    shop.update_columns(visited_at: nil, hidden_at: nil)
    shop.reload.destroy!
    lines << "destroy"
    trail(lines)
  end

  def self.keyed
    part = Part.create!(key: 7, name: "p")
    part.update!(name: "q")
    part.audits.map { |a| a.audited_changes.inspect } << Bolt.create!(name: "b").audits.last.audited_changes.inspect
  end

  # A redacted value beside the last audit's: the touched column is in it, or the change a child's touch finds.
  def self.redacted
    shop = Shop.create!(name: "f")
    shop.touch(:hidden_at)
    lines = [shop.audits.pluck(:action, :version).inspect, shop.audits.last.audited_changes.inspect]
    shop.update!(secret: "one")
    shop.items.create!(label: "x")
    lines << shop.audits.reload.map { |a| [a.version, a.audited_changes.keys.sort] }.last(2).inspect
    begin
      Shop.transaction do
        shop.update!(name: "undone")
        raise ActiveRecord::Rollback
      end
    end
    shop.items.create!(label: "y")
    lines << shop.audits.reload.map(&:version).inspect << shop.audits.last.audited_changes.inspect
  end

  def self.readers
    shop = Shop.create!(name: "r")
    item = shop.items.create!(label: "a")
    lines = [shop.audits.count, shop.audits.last&.action, shop.associated_audits.map(&:auditable_type), shop.own_and_associated_audits.map(&:auditable_type).sort].map(&:inspect)
    lines << [shop.audits.first.shown_by, ShopAudit.last.shown_by, Audited::Audit.count == ShopAudit.count, shop.audits.first.is_a?(Audited::Audit)].inspect
    lines << ShopAudit.of_items([shop.id]).count.to_s << (item.audits.first.associated == shop).inspect << (shop.audits.first.auditable == shop).inspect
    user = User.create!(name: "u")
    answer = Audited.audit_class.as_user(user) { shop.update!(name: "by u"); 7 }
    Audited.audit_class.as_user("a name") { shop.update!(name: "by name") }
    shop.update!(name: "by none")
    lines << answer.inspect << shop.audits.map { |a| a.user.is_a?(User) ? a.user.name : a.user }.inspect
    before = ShopAudit.count
    Shop.without_auditing { shop.update!(name: "unseen") }
    shop.save_without_auditing
    shop.without_auditing { shop.update!(name: "unseen too") }
    lines << (ShopAudit.count - before).to_s
    Item.disable_auditing
    shop.items.create!(label: "off")
    Item.enable_auditing
    lines << [Item.auditing_enabled, Item.non_audited_columns.sort, Label.audited_columns, Label.non_audited_columns.sort].inspect
    shop.audits.create(action: "update", comment: "touch by other model")
    last = shop.audits.last
    lines << [last.comment, last.version, last.audited_changes, last.request_uuid.to_s.length].inspect
    lines << [last.new_attributes.to_a, shop.audits.first.new_attributes["name"], shop.audits.second.old_attributes["name"]].inspect
  end
end
