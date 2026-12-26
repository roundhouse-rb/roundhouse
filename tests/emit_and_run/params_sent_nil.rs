//! A permitted key a JSON body sends as null is a nil the model is given, not a key left out (#2921): Rails' `permit`
//! keeps nil as a permitted scalar. `tests/support/params_sent_nil_app.rs` holds the app and Rails' answers,
//! `tests/spinel_toolchain/params_sent_nil.rs` its Spinel run.

use super::{emit_and_run, params_sent_nil_app};

const POST: &str = r##"
def post(path, body)
  env = { "REQUEST_METHOD" => "POST", "PATH_INFO" => path, "QUERY_STRING" => "", "REMOTE_ADDR" => "127.0.0.1",
          "HTTP_HOST" => "localhost", "CONTENT_TYPE" => "application/json", "CONTENT_LENGTH" => body.bytesize.to_s,
          "rack.input" => StringIO.new(body) }
  status, _headers, out = Main.run_rack(env)
  text = +""
  out.each { |part| text << part }
  [status, text]
end
def check(path, body, want)
  got = post(path, body)
  raise "#{path} #{body}: got #{got.inspect}, want #{want.inspect}" unless got == [200, want]
end
"##;

fn checks(cases: &[(&str, &str, &str)]) -> String {
    let checks: String = cases.iter().map(|(path, body, want)| format!("check(%q({path}), %q({body}), %q({want}))\n")).collect();
    format!("{POST}{checks}puts \"sent nil passed\"\n")
}

#[test]
fn a_nil_the_request_sends_reaches_a_model_built_from_params() {
    let run = params_sent_nil_app::app().run_ruby(&checks(params_sent_nil_app::CASES));
    run.assert_passes();
    assert!(run.stdout.contains("sent nil passed"), "{}", run.stdout);
}

const WRITES: &str = r#"class PartsController < ApplicationController
  skip_forgery_protection

  def update
    part = Part.create!(name: "n", note: "old", size: 9, status: :low)
    part.update(part_params)
    show(Part.find(part.id))
  end

  def assign
    part = Part.new(name: "n", note: "old", size: 9)
    part.assign_attributes(part_params)
    show(part)
  end

  def create
    show(Part.create!(part_params))
  end

  def read
    list = part_params
    render json: { note: list[:note], key: list.key?(:note), h: list.to_h }
  end

  def except
    show(Part.new(part_params.except(:name)))
  end

  def merge
    show(Part.new(part_params.merge(name: "srv")))
  end

  # A top-level permit is a Hash, not a params object.
  def top
    part = Part.new(size: 7)
    part.update(params.permit(:name, :size))
    show(part)
  end

  private

  def show(part)
    render json: { name: part.name, note: part.note, size: part.size, status: part.status }
  end

  def part_params
    params.expect(part: [:name, :note, :size, :status])
  end
end
"#;

/// The other writes a permitted list reaches; the answers are Rails 8.1.4's.
#[test]
fn a_nil_the_request_sends_is_written_by_every_model_write() {
    let null = r#"{"part":{"name":null,"note":null,"size":null,"status":null}}"#;
    let cases = [
        ("/parts/update", null, r#"{"name":null,"note":null,"size":null,"status":null}"#),
        ("/parts/update", r#"{"part":{"name":"z"}}"#, r#"{"name":"z","note":"old","size":9,"status":"low"}"#),
        ("/parts/assign", r#"{"part":{"note":null,"size":null}}"#, r#"{"name":"n","note":null,"size":null,"status":"high"}"#),
        ("/parts/create", null, r#"{"name":null,"note":null,"size":null,"status":null}"#),
        ("/parts/read", r#"{"part":{"name":"a","note":null}}"#, r#"{"note":null,"key":true,"h":{"name":"a","note":null}}"#),
        ("/parts/read", r#"{"part":{"name":"a"}}"#, r#"{"note":null,"key":false,"h":{"name":"a"}}"#),
        ("/parts/except", r#"{"part":{"name":"a","note":null}}"#, r#"{"name":null,"note":null,"size":5,"status":"high"}"#),
        ("/parts/merge", r#"{"part":{"name":null,"note":null}}"#, r#"{"name":"srv","note":null,"size":5,"status":"high"}"#),
        ("/parts/top", r#"{"name":null,"size":null}"#, r#"{"name":null,"note":"dflt","size":null,"status":"high"}"#),
        ("/parts/top", r#"{"name":"q"}"#, r#"{"name":"q","note":"dflt","size":7,"status":"high"}"#),
    ];
    let routes: String = ["update", "assign", "create", "read", "except", "merge", "top"]
        .map(|a| format!("  post \"/parts/{a}\", to: \"parts#{a}\"\n"))
        .concat();
    let run = emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"comments\", force: :cascade do |t|\n",
            "  create_table \"parts\", force: :cascade do |t|\n    t.string \"name\"\n    t.string \"note\", default: \"dflt\"\n    t.integer \"size\", default: 5\n    t.integer \"status\", default: 1\n  end\n\n  create_table \"comments\", force: :cascade do |t|\n",
        )
        .edit("config/routes.rb", "  root \"articles#index\"\n", &format!("  root \"articles#index\"\n{routes}"))
        .write("app/models/part.rb", "class Part < ApplicationRecord\n  enum :status, { low: 0, high: 1 }\nend\n")
        .write("app/controllers/parts_controller.rb", WRITES)
        .run_ruby(&checks(&cases));
    run.assert_passes();
    assert!(run.stdout.contains("sent nil passed"), "{}", run.stdout);
}
