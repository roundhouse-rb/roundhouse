//! A `respond_to` arm names the response's type before its block runs, which `render body:` and `plain:` do not replace. The
//! answers are Rails 8.1.4's.

use super::emit_and_run;

#[test]
fn a_json_arm_sends_json_whatever_its_render_is_given() {
    let run = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write(
            "app/controllers/kinds_controller.rb",
            r##"class KindsController < ApplicationController
  def body
    respond_to do |format|
      format.json { render body: "[1]" }
      format.html { render body: "one" }
    end
  end

  def plain
    respond_to do |format|
      format.json { render plain: "[2]", status: :created }
    end
  end

  def value
    respond_to do |format|
      format.json { render json: { a: 3 } }
    end
  end

  def named
    respond_to do |format|
      format.json { render body: "[4]", content_type: "application/vnd.api+json" }
    end
  end
end
"##,
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/body\", to: \"kinds#body\"\n  get \"/plain\", to: \"kinds#plain\"\n  get \"/value\", to: \"kinds#value\"\n  get \"/named\", to: \"kinds#named\"\nend\n",
        )
        .run_ruby(
            r##"
require "stringio"
[["/body", "json"], ["/body", "html"], ["/plain", "json"], ["/value", "json"], ["/named", "json"]].each do |path, format|
  status, headers, body = Main.run_rack({ "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "format=#{format}", "HTTP_HOST" => "x", "REMOTE_ADDR" => "1.1.1.1", "rack.input" => StringIO.new("") })
  text = +""
  body.each { |part| text << part }
  puts "#{path} #{format} #{status.to_i} #{headers["content-type"] || headers["Content-Type"]} #{text}"
end
"##,
        );
    run.assert_passes();
    for line in [
        "/body json 200 application/json; charset=utf-8 [1]\n",
        "/body html 200 text/html; charset=utf-8 one\n",
        "/plain json 201 application/json; charset=utf-8 [2]\n",
        "/value json 200 application/json; charset=utf-8 {\"a\":3}\n",
        "/named json 200 application/vnd.api+json; charset=utf-8 [4]\n",
    ] {
        assert!(run.stdout.contains(line), "{line}\n{}", run.stdout);
    }
}
