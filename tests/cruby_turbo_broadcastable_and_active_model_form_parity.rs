//! CRuby Turbo::Broadcastable instance methods, Turbo::StreamsChannel
//! multi-streamable / `_later_to` parity, and tableless ActiveModel::Model
//! `assign_attributes` + CRuby `ErrorMessages` (`errors.where(dynamic_attr)`).
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn cruby_turbo_broadcastable_and_active_model_form_parity() {
    let run = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :accounts do |t|
    t.string :name
  end
end
"#,
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/views/accounts/_signal.html.erb",
            r#"<span class="signal"><%= account.name %></span>"#,
        )
        .write(
            "app/models/account.rb",
            r#"class Account < ApplicationRecord
  def notify_heartbeat!
    broadcast_replace_later_to [ self, :heartbeat ], target: "signal_#{id}", partial: "accounts/signal", locals: { account: self }
    broadcast_replace_to self, :install, target: "install_#{id}", html: "<span>ok</span>"
    broadcast_update_later_to [ self, :heartbeat ], target: "count_#{id}", content: "1"
    broadcast_remove_to [ self, :heartbeat ], target: "old_#{id}"
    broadcast_render_to [ self, :heartbeat ], html: "<turbo-stream action=\"replace\" target=\"raw_#{id}\"><template>hi</template></turbo-stream>"
  end
end
"#,
        )
        .write(
            "app/models/sample_form.rb",
            r#"class SampleForm
  include ActiveModel::Model
  include ActiveModel::Attributes

  attribute :title, :string
  attribute :interval_minutes, :integer
  attribute :enabled, :boolean

  attr_reader :tag_list

  def initialize(seed = nil)
    @title = seed
    @tag_list = []
  end

  def tag_list=(val)
    @tag_list = Array(val)
  end

  def apply_params(raw)
    assign_attributes(raw)
    self
  end

  def validate_form
    errors.add(:title, :blank) if title.to_s.empty?
    errors.add(:interval_minutes, "must be positive") if interval_minutes.to_i <= 0
  end
end
"#,
        )
        .run_ruby(
            r#"
acct = Account.create!(name: "Worker 1")
Broadcasts.reset_log! if defined?(Broadcasts)
acct.notify_heartbeat!

entries = Broadcasts.log
raise "expected 5 broadcasts, got #{entries.inspect}" unless entries.length == 5
raise "unexpected actions: #{entries.map { |e| e[:action] }.inspect}" unless entries.map { |e| e[:action] } == [ :replace, :replace, :update, :remove, :message ]
raise "target 0 mismatch" unless entries[0][:target] == "signal_#{acct.id}"
raise "partial html 0 mismatch: #{entries[0][:html].inspect}" unless entries[0][:html].include?('<span class="signal">Worker 1</span>')
raise "html 1 mismatch" unless entries[1][:html] == "<span>ok</span>"
raise "html 2 mismatch" unless entries[2][:html] == "1"
raise "target 3 mismatch" unless entries[3][:target] == "old_#{acct.id}"
raise "render raw payload mismatch: #{entries[4].inspect}" unless entries[4][:payload] == "<turbo-stream action=\"replace\" target=\"raw_#{acct.id}\"><template>hi</template></turbo-stream>"

begin
  acct.broadcast_replace_to([ acct, :heartbeat ], target: "missing", partial: "accounts/nonexistent")
  raise "expected missing partial broadcast to raise"
rescue NotImplementedError
  # expected: never silently broadcast empty body when partial is missing
end

form = SampleForm.new("Initial")
form.apply_params({ "interval_minutes" => "15", "enabled" => "1", "tag_list" => [ "a", "b" ] })
raise "title clobbered: #{form.title.inspect}" unless form.title == "Initial"
raise "interval_minutes cast failed: #{form.interval_minutes.inspect}" unless form.interval_minutes == 15
raise "enabled cast failed: #{form.enabled.inspect}" unless form.enabled == true
raise "tag_list writer failed: #{form.tag_list.inspect}" unless form.tag_list == [ "a", "b" ]

form.apply_params({ title: "", interval_minutes: 0 })
raise "symbol key title failed" unless form.title == ""
raise "symbol key interval_minutes failed" unless form.interval_minutes == 0

form.validate_form
dyn_sym = :interval_minutes
dyn_str = "interval_minutes"
raise "errors.where(sym) failed" unless form.errors.where(dyn_sym).map(&:message) == [ "must be positive" ]
raise "errors.where(str) failed" unless form.errors.where(dyn_str).map(&:message) == [ "must be positive" ]
raise "errors.where(sym, str) should not match symbolic :blank" unless form.errors.where(:title, "can't be blank").empty?
raise "errors.of_kind?(sym, str) should match message" unless form.errors.of_kind?(:title, "can't be blank")
raise "errors.of_kind? failed" unless form.errors.of_kind?(:title, :blank)
raise "errors.include? failed" unless form.errors.include?(:interval_minutes)
raise "errors.messages_for failed" unless form.errors.messages_for(:interval_minutes) == [ "must be positive" ]
raise "errors.delete failed" unless form.errors.delete(:interval_minutes) == [ "must be positive" ]
raise "errors.where after delete failed" unless form.errors.where(dyn_sym) == []
puts "PASS cruby_turbo_broadcastable_and_active_model_form_parity"
"#,
        );

    run.assert_passes();
    assert!(run.stdout.contains("PASS cruby_turbo_broadcastable_and_active_model_form_parity"));
}
