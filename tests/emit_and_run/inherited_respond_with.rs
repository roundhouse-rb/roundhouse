//! `respond_with` in an action a controller inherits answers the formats that controller declares, as Rails reads them
//! from the receiver's class (#2915). `tests/support/inherited_respond_with_app.rs` holds the app and Rails' answers,
//! `tests/spinel_toolchain/inherited_respond_with.rs` its Spinel run.

use roundhouse::build_target::BuildTarget;

use super::{emit_and_run, inherited_respond_with_app as shared};

#[test]
fn an_inherited_respond_with_answers_the_subclasss_formats() {
    let mut script = String::from(
        r##"
def check(verb, path, body, accept, status, location, part)
  env = { "REQUEST_METHOD" => verb, "PATH_INFO" => path, "QUERY_STRING" => "", "REMOTE_ADDR" => "127.0.0.1",
          "HTTP_HOST" => "localhost", "CONTENT_TYPE" => "application/json", "CONTENT_LENGTH" => body.bytesize.to_s,
          "HTTP_ACCEPT" => accept, "rack.input" => StringIO.new(body) }
  got, headers, out = Main.run_rack(env)
  sent = (headers["location"] || headers["Location"]).to_s.sub("http://localhost", "")
  text = +""
  out.each { |chunk| text << chunk }
  raise "#{verb} #{path} #{body} (#{accept}): got #{[got, sent, text].inspect}" unless got == status && sent == location && text.include?(part)
end
"##,
    );
    for (verb, path, body, accept, status, location, part) in shared::CASES {
        script.push_str(&format!("check({verb:?}, {path:?}, {body:?}, {accept:?}, {status}, {location:?}, {part:?})\n"));
    }
    script.push_str("puts \"inherited respond_with passed\"\n");
    let run = shared::app().run_ruby(&script);
    run.assert_passes();
    assert!(run.stdout.contains("inherited respond_with passed"), "{}", run.stdout);
}

/// Formats or an override the lowering does not take are refused by name, not left to raise on a request; an action no
/// route of the class reaches is not reported.
#[test]
fn an_inherited_respond_with_not_answered_is_refused() {
    let controller = |body: &str| {
        shared::app()
            .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"/refused\", to: \"refused#create\"\n")
            .write("app/controllers/refused_controller.rb", &format!("class RefusedController < Kit::RecordsController\n{body}end\n"))
            .emit(BuildTarget::Ruby)
            .1
    };
    for body in ["  respond_to :html, :json\n", "  respond_to :json, only: :create\n", "  respond_to :json\n\n  def create\n    super\n  end\n"] {
        let errors = controller(body);
        assert!(
            errors.len() == 1 && errors[0].contains("inherited respond_with") && errors[0].contains("`RefusedController` inherits `create`"),
            "{body}: {errors:#?}"
        );
    }
    assert!(controller("  respond_to :json\n").is_empty());
}

/// Declaring the formats the superclass already answers changes nothing.
#[test]
fn the_same_formats_make_no_copy() {
    let (tree, errors) = emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"/same\", to: \"same#create\"\n")
        .write("app/controllers/kit_controller.rb", "class KitController < ApplicationController\n  respond_to :json\n\n  def create\n    @article = Article.new\n    respond_with @article, location: \"/x\"\n  end\nend\n")
        .write("app/controllers/same_controller.rb", "class SameController < KitController\n  respond_to :json\nend\n")
        .emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let same = std::fs::read_to_string(tree.join("app/controllers/same_controller.rb")).expect("same_controller.rb");
    assert!(!same.contains("def create"), "{same}");
}
