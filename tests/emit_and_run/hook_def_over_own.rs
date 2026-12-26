//! The Ruby lane of `support/hook_def_over_own_app.rs`.

use super::hook_def_over_own_app::{app, script};

#[test]
fn an_included_def_replaces_the_includers_def_above_the_include() {
    app().run_ruby(&script()).assert_passes();
}

#[test]
fn an_included_def_replaces_a_controllers_def_above_the_include() {
    app()
        .run_ruby(
            r##"def body_of(path)
  _status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
  text = +""
  body.each { |part| text << part }
  text
end
got = [body_of("/before"), body_of("/after")]
raise got.inspect unless got == ['{"label":"concern","saved":"own"}', '{"label":"own"}']
"##,
        )
        .assert_passes();
}

/// A `delegate` with a `prefix:` above the `include` names another method, and stays.
#[test]
fn a_prefixed_delegate_above_the_include_stays() {
    app()
        .write("app/models/profile.rb", "class Profile\n  def name\n    \"p\"\n  end\nend\n")
        .write(
            "app/controllers/before_controller.rb",
            "class BeforeController < ApplicationController\n  delegate :name, to: :profile, prefix: true\n\n  def label\n    \"own\"\n  end\n\n  include Relabel\n\n  def profile\n    Profile.new\n  end\n\n  def show\n    render json: { label: label, name: profile_name }\n  end\nend\n",
        )
        .run_ruby(
            r##"_status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/before", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
text = +""
body.each { |part| text << part }
raise text unless text == '{"label":"concern","name":"p"}'
"##,
        )
        .assert_passes();
}
