//! A controller method that overrides an included concern's method and calls
//! `super` must chain into the concern's definition (renamed to `__super_<name>`)
//! rather than dropping the concern's copy and leaving `super` dangling against
//! `ActionController::Base`.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

const CONCERN_BASE: &str = r##"module BaseAuth
  extend ActiveSupport::Concern

  private

  def resolved_actor
    "base-actor"
  end

  def trace_label(tag)
    "base:#{tag}"
  end
end
"##;

const CONCERN_MID: &str = r##"module MidAuth
  extend ActiveSupport::Concern
  include BaseAuth

  private

  def trace_label(tag)
    "mid->#{super}"
  end
end
"##;

const CONTROLLER: &str = r##"class ActorProbesController < ApplicationController
  include MidAuth

  def show
    render plain: "#{resolved_actor}|#{trace_label("ok")}"
  end

  private

  def resolved_actor
    return "override" if params[:override] == "1"
    super
  end

  def trace_label(tag)
    "ctrl->#{super}"
  end
end
"##;

const SCRIPT: &str = r##"
def get(path)
  out = StringIO.new
  Main.run({ "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "" }, StringIO.new, out)
  out.string
end

def get_q(path, query)
  out = StringIO.new
  Main.run({ "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => query }, StringIO.new, out)
  out.string
end

r1 = get("/actor_probe")
raise "expected super chain, got: #{r1}" unless r1.include?("base-actor|ctrl->mid->base:ok")

r2 = get_q("/actor_probe", "override=1")
raise "expected override branch, got: #{r2}" unless r2.include?("override|ctrl->mid->base:ok")

puts "controller_concern_super passed"
"##;

#[test]
fn controller_method_super_chains_into_included_concerns_on_ruby() {
    let run = emit_and_run::real_blog()
        .write("app/controllers/concerns/base_auth.rb", CONCERN_BASE)
        .write("app/controllers/concerns/mid_auth.rb", CONCERN_MID)
        .write("app/controllers/actor_probes_controller.rb", CONTROLLER)
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/actor_probe\", to: \"actor_probes#show\"\n",
        )
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("controller_concern_super passed"), "{}", run.stdout);
}
