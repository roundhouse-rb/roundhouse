# frozen_string_literal: true

# What audited 5.8 keeps for the running request: who acts, and which tables are not audited just now. The rows are written
# by the models (`src/ingest/audited.rs`).
module Audited
  @auditing_enabled = true

  def self.auditing_enabled = @auditing_enabled

  def self.auditing_enabled=(value)
    @auditing_enabled = value
  end

  def self.audited_user = Thread.current[:audited_user]

  def self.audited_user=(user)
    Thread.current[:audited_user] = user
  end

  # A datetime column's value as the gem's JSON has it, compared with the text the last audit keeps. `attributes` holds what
  # the database stores, the record's changes a Time.
  def self.time(value)
    return ActiveSupport.json_time(value) if value.is_a?(String)
    value.is_a?(Time) ? ActiveSupport::JSON.time_json(value) : value
  end

  # The tables a block switched, and to what.
  def self.switches = Thread.current[:audited_switches] ||= {}

  def self.auditing?(table) = @auditing_enabled && table_audited?(table)

  def self.table_audited?(table) = switches.fetch(table, true)

  def self.switch(table, value)
    switches[table] = value
  end

  # Around each action, as the gem's Sweeper. Not `ActionController::Current`, which keeps the last request's controller:
  # what the thread does next would be written as that user's.
  def self.during(controller)
    before = Thread.current[:audited_controller]
    Thread.current[:audited_controller] = controller
    yield
  ensure
    Thread.current[:audited_controller] = before
  end

  # Asked of the controller only when an audit is written.
  def self.current_user
    user = audited_user
    return user unless user.nil?

    controller = Thread.current[:audited_controller]
    controller.nil? ? nil : controller.__audited_user
  end

  def self.request_uuid
    controller = Thread.current[:audited_controller]
    controller.nil? ? nil : controller.request.uuid
  end

  def self.remote_address
    controller = Thread.current[:audited_controller]
    controller.nil? ? nil : controller.request.remote_ip
  end
end

module ActionController
  class Base
    # A controller with the app's `current_user` answers it (`src/ingest/audited.rs`).
    def __audited_user = nil
  end
end
