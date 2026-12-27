module Audited::Row
  extend ActiveSupport::Concern

  included do
    self.table_name = "audits"
    belongs_to :auditable, polymorphic: true, optional: true
    belongs_to :user_as_model, polymorphic: true, foreign_key: "user_id", foreign_type: "user_type", optional: true
    belongs_to :associated, polymorphic: true, optional: true
    before_create :set_version_number, :set_audit_user, :set_request_uuid, :set_remote_address
    scope :ascending, -> { reorder(version: :asc) }
    scope :descending, -> { reorder(version: :desc) }
    scope :creates, -> { where(action: "create") }
    scope :updates, -> { where(action: "update") }
    scope :destroys, -> { where(action: "destroy") }
    scope :up_until, ->(date_or_time) { where("created_at <= ?", date_or_time) }
    scope :from_version, ->(version) { where("version >= ?", version) }
    scope :to_version, ->(version) { where("version <= ?", version) }
    scope :auditable_finder, ->(auditable_id, auditable_type) { where(auditable_id: auditable_id, auditable_type: auditable_type) }
  end

  class_methods do
    def as_user(user)
      before = Audited.audited_user
      Audited.audited_user = user
      yield
    ensure
      Audited.audited_user = before
    end
  end

  def user
    user_as_model || username
  end

  def user=(user)
    self.user_as_model = nil
    self.username = nil
    if user.is_a?(ActiveRecord::Base)
      self.user_as_model = user
    else
      self.username = user
    end
  end

  def new_attributes
    changes = audited_changes || {}
    return changes.to_h { |name, value| [name, value] } unless action == "update"

    changes.to_h { |name, value| [name, value.last] }
  end

  def old_attributes
    changes = audited_changes || {}
    return changes.to_h { |name, value| [name, value] } unless action == "update"

    changes.to_h { |name, value| [name, value.first] }
  end

  private

  def set_version_number
    if action == "create"
      self.version = 1
    else
      self.version = (self.class.unscoped.auditable_finder(auditable_id, auditable_type).maximum(:version) || 0) + 1
    end
  end

  def set_audit_user
    self.user = Audited.current_user if user.nil?
  end

  def set_request_uuid
    self.request_uuid = Audited.request_uuid || SecureRandom.uuid if request_uuid.nil?
  end

  def set_remote_address
    self.remote_address = Audited.remote_address if remote_address.nil?
  end
end
