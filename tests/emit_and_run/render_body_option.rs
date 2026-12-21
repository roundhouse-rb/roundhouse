//! `render body:` sends its value as it is: no escaping, no layout, and
//! the response's default content type (`text/plain`) unless the call
//! names one. The lowering turned `html:`, `plain:` and `json:` into the
//! runtime's positional `render(body, ...)` but left `body:` a keyword,
//! so the runtime `render`, whose body is a required positional, raised
//! `ArgumentError (given 0, expected 1)`.

use super::emit_and_run;

const ASSERTIONS: &str = r#"
def get(path)
  Main.run_rack(
    "REQUEST_METHOD" => "GET",
    "PATH_INFO" => path,
    "QUERY_STRING" => "",
    "HTTP_HOST" => "localhost",
    "rack.input" => StringIO.new("")
  )
end

status, headers, body = get("/gadgets/raw")
raise "typed status #{status} #{body.inspect}" unless status == 202
raise "typed content type #{headers.inspect}" unless headers["content-type"].to_s.start_with?("text/plain")
raise "typed body #{body.inspect}" unless body.join == "gadget"

status, headers, body = get("/gadgets/bare")
raise "bare status #{status} #{body.inspect}" unless status == 200
raise "bare content type #{headers.inspect}" unless headers["content-type"].to_s.start_with?("text/plain")
raise "bare body #{body.inspect}" unless body.join == "<b>gadget</b>"

status, headers, body = get("/gadgets/typed")
raise "explicit type status #{status} #{body.inspect}" unless status == 200
raise "explicit type #{headers.inspect}" unless headers["content-type"].to_s.start_with?("application/octet-stream")
raise "explicit type body #{body.inspect}" unless body.join == "raw"
puts "render body passed"
"#;

#[test]
fn render_body_sends_its_value_with_the_status_and_content_type() {
    let run = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/gadgets/raw\" => \"gadgets#raw\"\n  get \"/gadgets/bare\" => \"gadgets#bare\"\n  get \"/gadgets/typed\" => \"gadgets#typed\"\n",
        )
        .write(
            "app/controllers/gadgets_controller.rb",
            r#"class GadgetsController < ApplicationController
  def raw
    render body: "gadget", status: 202, content_type: "text/plain"
  end

  def bare
    render body: "<b>gadget</b>"
  end

  def typed
    render body: "raw", content_type: "application/octet-stream"
  end
end
"#,
        )
        .run_ruby(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("render body passed"));
    let emitted = std::fs::read_to_string(run.emitted.join("app/controllers/gadgets_controller.rb"))
        .expect("emitted controller");
    assert!(!emitted.contains("body:"), "body: is lowered to the positional body:\n{emitted}");
    assert_eq!(emitted.matches("content_type:").count(), 3, "one content type per render:\n{emitted}");
}

/// Rails picks `body:` before `plain:`, `html:` and a template, whatever
/// the order the options are written in.
#[test]
fn render_body_wins_over_plain_and_a_template() {
    let run = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/gadgets/body_first\" => \"gadgets#body_first\"\n  get \"/gadgets/plain_first\" => \"gadgets#plain_first\"\n  get \"/gadgets/templated\" => \"gadgets#templated\"\n",
        )
        .write(
            "app/controllers/gadgets_controller.rb",
            r##"class GadgetsController < ApplicationController
  def body_first
    render body: "B", plain: "P"
  end

  def plain_first
    render plain: "P", body: "B"
  end

  def templated
    render template: "articles/index", body: "payload"
  end
end
"##,
        )
        .run_ruby(
            r##"
def get(path)
  Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "HTTP_HOST" => "localhost", "rack.input" => StringIO.new(""))
end
[["/gadgets/body_first", "B"], ["/gadgets/plain_first", "B"], ["/gadgets/templated", "payload"]].each do |path, text|
  status, headers, body = get(path)
  raise "#{path}: #{status} #{headers.inspect} #{body.inspect}" unless status == 200 && headers["content-type"].to_s.start_with?("text/plain") && body.join == text
end
puts "render body precedence passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("render body precedence passed"));
}

/// `render_to_string(body: x)` answers `x` and leaves the response alone.
#[test]
fn render_to_string_body_answers_the_body() {
    let run = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/gadgets/stringified\" => \"gadgets#stringified\"\n",
        )
        .write(
            "app/controllers/gadgets_controller.rb",
            r##"class GadgetsController < ApplicationController
  def stringified
    text = render_to_string(body: "payload")
    render plain: "got #{text}", status: 201
  end
end
"##,
        )
        .run_ruby(
            r##"
status, headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/gadgets/stringified", "QUERY_STRING" => "", "HTTP_HOST" => "localhost", "rack.input" => StringIO.new(""))
raise "#{status} #{headers.inspect} #{body.inspect}" unless status == 201 && body.join == "got payload"
puts "render_to_string body passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("render_to_string body passed"));
}

/// `render_to_string` with `plain:` or a String `xml:` answers its string and leaves the response alone, as `body:`
/// does.
#[test]
fn render_to_string_plain_and_xml_answer_their_string() {
    let run = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/gadgets/strings\" => \"gadgets#strings\"\n",
        )
        .write(
            "app/controllers/gadgets_controller.rb",
            r##"class GadgetsController < ApplicationController
  def strings
    plain = render_to_string(plain: "p")
    xml = render_to_string(xml: "<root/>")
    render plain: "#{plain}|#{xml}", status: 201
  end
end
"##,
        )
        .run_ruby(
            r##"
status, headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/gadgets/strings", "QUERY_STRING" => "", "HTTP_HOST" => "localhost", "rack.input" => StringIO.new(""))
raise "#{status} #{headers.inspect} #{body.inspect}" unless status == 201 && body.join == "p|<root/>"
puts "render_to_string strings passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("render_to_string strings passed"));
}

/// A renderer (`json:`) runs before Rails looks at `body:`, so beside it
/// the JSON is sent, JSONP and its content type included, and `body:` is
/// ignored (Rails 8.1.4).
#[test]
fn render_json_wins_over_body() {
    let run = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/gadgets/json_beside\" => \"gadgets#json_beside\"\n  get \"/gadgets/jsonp_beside\" => \"gadgets#jsonp_beside\"\n",
        )
        .write(
            "app/controllers/gadgets_controller.rb",
            r##"class GadgetsController < ApplicationController
  def json_beside
    render body: "B", json: { a: 1 }
  end

  def jsonp_beside
    render body: "B", json: { a: 1 }, callback: "cb", content_type: "application/json"
  end
end
"##,
        )
        .run_ruby(
            r##"
# An XMLHttpRequest: Rails' same-origin check answers another GET of JavaScript 422.
def get(path)
  Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "HTTP_HOST" => "localhost", "HTTP_X_REQUESTED_WITH" => "XMLHttpRequest", "rack.input" => StringIO.new(""))
end
[["/gadgets/json_beside", "application/json", "{\"a\":1}"], ["/gadgets/jsonp_beside", "text/javascript", "/**/cb({\"a\":1})"]].each do |path, type, text|
  status, headers, body = get(path)
  raise "#{path}: #{status} #{headers["content-type"].inspect} #{body.inspect}" unless status == 200 && headers["content-type"].to_s.start_with?(type) && body.join == text
end
puts "render json beside body passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("render json beside body passed"));
}

/// A `body:` render that would drop an option's evaluation keeps the call
/// as written instead of answering without it: `render_to_string` with a
/// `status:` (which Rails applies to the response) and a competing mode
/// whose value is not a plain read.
#[test]
fn render_body_keeps_calls_it_cannot_lower_whole() {
    let (tree, _) = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/gadgets/stringified\" => \"gadgets#stringified\"\n  get \"/gadgets/beside\" => \"gadgets#beside\"\n",
        )
        .write(
            "app/controllers/gadgets_controller.rb",
            r##"class GadgetsController < ApplicationController
  def stringified
    text = render_to_string(body: "B", status: (@seen = 201))
    render plain: "#{text}|#{@seen}"
  end

  def beside
    render body: "B", plain: (@seen = 201).to_s
  end
end
"##,
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    let emitted = std::fs::read_to_string(tree.join("app/controllers/gadgets_controller.rb")).expect("emitted controller");
    let flat = emitted.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("render_to_string(body: \"B\""), "render_to_string with a status keeps its call:\n{emitted}");
    assert!(flat.contains("body: \"B\", plain:"), "a body beside a computed plain: keeps its call:\n{emitted}");
}

/// Two shapes the lowering cannot answer exactly keep the call as written:
/// `body:` beside `json:` and another mode, whose winner depends on how
/// `json:` and `plain:` are ordered (#2660), and `render_to_string(body:)`
/// with a value that is not a String, which Rails turns into one (`nil`
/// answers "", 123 answers "123"), or with a `layout:` that is not a plain
/// read, which Rails still evaluates. `render body: 123` keeps its call for
/// the same reason as `render_to_string(body: 123)`, and so does
/// `render_to_string(body:, layout: true)`, which Rails answers by selecting
/// a layout (an ArgumentError when there is none).
#[test]
fn render_body_keeps_shapes_it_cannot_answer_exactly() {
    let (tree, errors) = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/gadgets/json_then_plain\" => \"gadgets#json_then_plain\"\n  get \"/gadgets/plain_then_json\" => \"gadgets#plain_then_json\"\n  get \"/gadgets/nil_string\" => \"gadgets#nil_string\"\n  get \"/gadgets/integer_string\" => \"gadgets#integer_string\"\n  get \"/gadgets/layout_call\" => \"gadgets#layout_call\"\n  get \"/gadgets/integer_body\" => \"gadgets#integer_body\"\n  get \"/gadgets/layout_true\" => \"gadgets#layout_true\"\n",
        )
        .write(
            "app/controllers/gadgets_controller.rb",
            r##"class GadgetsController < ApplicationController
  def json_then_plain
    render body: "B", json: { a: 1 }, plain: "P"
  end

  def plain_then_json
    render body: "B", plain: "P", json: { a: 1 }
  end

  def nil_string
    text = render_to_string(body: nil)
    render plain: "got #{text}"
  end

  def integer_string
    text = render_to_string(body: 123)
    render plain: "got #{text}"
  end

  def layout_call
    text = render_to_string(body: "B", layout: pick_layout)
    render plain: "got #{text} #{@seen}"
  end

  def integer_body
    render body: 123
  end

  def layout_true
    text = render_to_string(body: "B", layout: true)
    render plain: "got #{text}"
  end

  private

  def pick_layout
    @seen = 201
    false
  end
end
"##,
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:?}");
    let emitted = std::fs::read_to_string(tree.join("app/controllers/gadgets_controller.rb")).expect("emitted controller");
    let flat = emitted.split_whitespace().collect::<Vec<_>>().join(" ");
    for kept in [
        "body: \"B\", json: { a: 1 }, plain: \"P\"",
        "body: \"B\", plain: \"P\", json: { a: 1 }",
        "render_to_string(body: nil)",
        "render_to_string(body: 123)",
        "render_to_string(body: \"B\", layout: self.pick_layout)",
        "render(body: 123)",
        "render_to_string(body: \"B\", layout: true)",
    ] {
        assert!(flat.contains(kept), "{kept} keeps its call:\n{emitted}");
    }
}
