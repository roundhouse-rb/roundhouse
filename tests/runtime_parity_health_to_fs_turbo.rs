//! End-to-end runtime parity tests for:
//! - subclassing `Rails::HealthController`
//! - `Numeric#to_fs(:delimited, delimiter:, separator:)` in constants & bodies
//! - `Rails.application.config.enable_reloading`
//! - `ActiveJob::Base.queue_adapter_name`, `queue_adapter=`, `log_arguments=`, `AsyncAdapter.new(max_threads:)`
//! - `GlobalID.app`, `GlobalID::Locator::UnscopedLocator`, `GlobalID::Locator.use`
//! - `token_list` helper in views & helpers
//! - `turbo_frame_request?` and `turbo_frame_request_id` in controllers, views, and helpers

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn health_subclass_to_fs_turbo_frame_token_list_job_and_global_id_run_on_ruby() {
    let run = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"up\" => \"health#show\"\n  get \"frame_probe\" => \"frame_probes#show\"\n",
        )
        .write(
            "app/controllers/health_controller.rb",
            r#"class HealthController < Rails::HealthController
  before_action :add_rev

  private

  def add_rev
    response.set_header("X-App-Rev", "abc123")
  end
end
"#,
        )
        .write(
            "app/controllers/frame_probes_controller.rb",
            r#"class FrameProbesController < ApplicationController
  def show
    @controller_frame = turbo_frame_request?
    @controller_frame_id = turbo_frame_request_id
  end
end
"#,
        )
        .write(
            "app/helpers/frame_probes_helper.rb",
            r##"module FrameProbesHelper
  def helper_frame_summary
    "#{turbo_frame_request?}:#{turbo_frame_request_id || "none"}"
  end
end
"##,
        )
        .write(
            "app/views/frame_probes/show.html.erb",
            r##"<%= tag.div data: { controller: token_list("alpha beta", active: turbo_frame_request?) } do %>
ctrl=<%= @controller_frame %>:<%= @controller_frame_id || "none" %>|view=<%= turbo_frame_request? %>:<%= turbo_frame_request_id || "none" %>|helper=<%= helper_frame_summary %>
<% end %>
"##,
        )
        .write(
            "app/models/metric_limit.rb",
            r##"class MetricLimit
  LIMIT = 2_000
  NOTE = "max #{LIMIT.to_fs(:delimited, delimiter: ".")} and #{1234.56.to_fs(:delimited, delimiter: ".", separator: ",")}"

  def self.reloading?
    Rails.application.config.enable_reloading
  end
end
"##,
        )
        .write(
            "app/jobs/serial_job.rb",
            r#"class SerialJob < ApplicationJob
  if ActiveJob::Base.queue_adapter_name == "async"
    self.queue_adapter = ActiveJob::QueueAdapters::AsyncAdapter.new(max_threads: 1)
  end
  self.log_arguments = false

  def perform(label)
    label
  end
end
"#,
        )
        .write(
            "app/services/custom_locator.rb",
            r#"class CustomLocator < GlobalID::Locator::UnscopedLocator
  def locate(gid, options = {})
    super
  end
end
"#,
        )
        .write(
            "config/initializers/custom_locator.rb",
            "GlobalID::Locator.use GlobalID.app, CustomLocator.new\n",
        )
        .run_ruby(
            r##"
raise "NOTE=#{MetricLimit::NOTE.inspect}" unless MetricLimit::NOTE == "max 2.000 and 1.234,56"
raise "reloading?=#{MetricLimit.reloading?.inspect}" unless MetricLimit.reloading? == false
orig_reloading = Rails.application.config.method(:enable_reloading)
Rails.application.config.define_singleton_method(:enable_reloading) { true }
begin
  raise "reloading? stub failed: #{MetricLimit.reloading?.inspect}" unless MetricLimit.reloading? == true
ensure
  Rails.application.config.singleton_class.remove_method(:enable_reloading)
end
raise "reloading? after restore=#{MetricLimit.reloading?.inspect}" unless MetricLimit.reloading? == false
raise "adapter=#{ActiveJob::Base.queue_adapter_name.inspect}" unless ActiveJob::Base.queue_adapter_name == "async"
raise "gid_app=#{GlobalID.app.inspect}" if GlobalID.app.to_s.empty?
a = Article.create!(title: "GID", body: "Long enough body text")
located = GlobalID::Locator.locate("gid://#{GlobalID.app}/Article/#{a.id}")
raise "located=#{located.inspect}" unless located && located.id == a.id

out = StringIO.new
Main.run({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/up", "HTTP_ACCEPT" => "text/html" }, StringIO.new(""), out)
up = out.string
raise "/up:\n#{up}" unless up.start_with?("Status: 200") && up.include?("X-App-Rev: abc123") && up.include?("background-color: green")

plain = StringIO.new
Main.run({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/frame_probe", "HTTP_ACCEPT" => "text/html" }, StringIO.new(""), plain)
p_str = plain.string
raise "plain:\n#{p_str}" unless p_str.start_with?("Status: 200") &&
  p_str.include?('data-controller="alpha beta"') &&
  p_str.include?("ctrl=false:none|view=false:none|helper=false:none")

framed = StringIO.new
Main.run({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/frame_probe", "HTTP_ACCEPT" => "text/html", "HTTP_TURBO_FRAME" => "card_drawer" }, StringIO.new(""), framed)
f_str = framed.string
raise "framed:\n#{f_str}" unless f_str.start_with?("Status: 200") &&
  f_str.include?('data-controller="alpha beta active"') &&
  f_str.include?("ctrl=true:card_drawer|view=true:card_drawer|helper=true:card_drawer")

puts "all parity checks passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("all parity checks passed"), "{}", run.stdout);
}
