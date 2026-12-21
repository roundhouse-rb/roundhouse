//! `javascript_tag(content, html_options)` writes the inline script Rails writes: the content in a CDATA section,
//! unescaped, with a `]]>` in it split. The expected strings were measured with actionview 8.1. It had no runtime
//! method, so jquery-rails-cdn's `javascript_tag(...)` was an unresolved call on the Spinel tree. The block form is
//! not carried.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn javascript_tag_writes_rails_cdata_script() {
    emit_and_run::real_blog()
        .write(
            "app/helpers/inline_script_helper.rb",
            "module InlineScriptHelper\n  def inline_script\n    javascript_tag(\"window.a = 1;\")\n  end\nend\n",
        )
        .write(
            "app/controllers/probes_controller.rb",
            "class ProbesController < ApplicationController\n  def show\n    render plain: [helpers.javascript_tag(\"x\", id: \"q\"), helpers.javascript_tag(\"a ]]> b\"), helpers.javascript_tag(\"var s = \\\"<b>\\\"\"), helpers.inline_script, helpers.javascript_tag(\"y\", nonce: false), helpers.javascript_tag(\"z\", nonce: true)].join(\"|\")\n  end\nend\n",
        )
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"probes/show\", to: \"probes#show\", as: :probe\n",
        )
        .write(
            "test/controllers/probes_controller_test.rb",
            r##"require "test_helper"

class ProbesControllerTest < ActionDispatch::IntegrationTest
  test "javascript_tag is Rails' cdata script" do
    get "/probes/show"
    assert_response :success
    assert_equal [
      "<script id=\"q\">\n//<![CDATA[\nx\n//]]>\n</script>",
      "<script>\n//<![CDATA[\na ]]]]><![CDATA[> b\n//]]>\n</script>",
      "<script>\n//<![CDATA[\nvar s = \"<b>\"\n//]]>\n</script>",
      "<script>\n//<![CDATA[\nwindow.a = 1;\n//]]>\n</script>",
      "<script>\n//<![CDATA[\ny\n//]]>\n</script>",
      "<script>\n//<![CDATA[\nz\n//]]>\n</script>"
    ].join("|"), response.body
  end
end
"##,
        )
        .run_test("test/controllers/probes_controller_test.rb")
        .assert_passes();
}
