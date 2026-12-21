//! The app `tests/params_as_json.rs` and `tests/params_as_json_spinel.rs`
//! share for a String inflection on a params value map's `[]` read:
//! `as_json` on the helper's value keeps the value map, so
//! `probe_params[:kind]` is the request's value as given.

const CONTROLLER: &str = r#"class ProbesController < ApplicationController
  def humanized
    render plain: probe_params[:kind].humanize
  end

  def underscored
    render plain: probe_params[:kind].underscore
  end

  def demodulized
    render plain: probe_params[:kind].demodulize
  end

  def removed
    render plain: probe_params[:kind].remove(record_attempt)
  end

  def remove_raising
    render plain: probe_params[:kind].remove(refuse)
  end

  def echo
    render json: probe_params.as_json
  end

  def attempts
    @attempts || 0
  end

  private

  def record_attempt
    @attempts = attempts + 1
    "_"
  end

  def refuse
    raise ArgumentError, "refused"
  end

  def probe_params
    params.require(:probe).permit(:kind, :name)
  end
end
"#;

const ROUTES: &str = "  root \"articles#index\"\n  post \"probes/humanized\", to: \"probes#humanized\"\n  post \"probes/underscored\", to: \"probes#underscored\"\n  post \"probes/demodulized\", to: \"probes#demodulized\"\n  post \"probes/removed\", to: \"probes#removed\"\n  post \"probes/remove_raising\", to: \"probes#remove_raising\"\n  post \"probes/echo\", to: \"probes#echo\"\n";

/// Rails 8.1.4's answers: the inflection of a String, and NoMethodError
/// for a key the request left out (nil) or an Integer from a JSON body.
pub const SCRIPT: &str = r##"
def probe(action, raw)
  c = ProbesController.new
  c.params = { "probe" => raw }
  c.process_action(action)
  c.response_body
rescue NoMethodError => e
  "NoMethodError: " + e.message
end

def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end

given = { "kind" => "Admin::WidgetKinds" }
check("humanized", probe(:humanized, given), "Admin::widgetkinds")
check("underscored", probe(:underscored, given), "admin/widget_kinds")
check("demodulized", probe(:demodulized, given), "WidgetKinds")
[:humanized, :underscored, :demodulized].each do |action|
  method = { humanized: "humanize", underscored: "underscore", demodulized: "demodulize" }[action]
  check("#{action} absent", probe(action, { "name" => "x" }), "NoMethodError: undefined method '#{method}' for nil")
  check("#{action} integer", probe(action, { "kind" => 123 }), "NoMethodError: undefined method '#{method}' for an instance of Integer")
end
puts "value map inflection passed"
"##;

/// An inflection with an argument on the read evaluates the argument
/// before the method fails on a nil receiver, as Ruby does: the
/// argument's side effect happens, and its own exception is the one
/// raised.
pub const ORDER_SCRIPT: &str = r##"
c = ProbesController.new
c.params = { "probe" => { "name" => "x" } }
failed = false
begin
  c.process_action(:removed)
rescue NoMethodError
  failed = true
end
raise "removed: no NoMethodError" unless failed
raise "removed: the argument did not run (#{c.attempts})" unless c.attempts == 1
c = ProbesController.new
c.params = { "probe" => { "name" => "x" } }
got = "nothing raised"
begin
  c.process_action(:remove_raising)
rescue ArgumentError => e
  got = "ArgumentError: " + e.message
rescue NoMethodError
  got = "NoMethodError"
end
raise "remove_raising: #{got}" unless got == "ArgumentError: refused"
puts "value map argument order passed"
"##;

pub fn app() -> super::emit_and_run::Overlay {
    super::emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", ROUTES)
        .write("app/controllers/probes_controller.rb", CONTROLLER)
}
