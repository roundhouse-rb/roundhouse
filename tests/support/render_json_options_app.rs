//! `render json:` with `only:`/`except:`/`methods:` on a model whose JSON is not written ahead (it has a json column), and
//! on a value that may be nil. The answers are Rails 8.1.4.1's. Shared with the Spinel lane.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/docs_controller_test.rb";

const ANSWERS: &str = r####"record_except 200 {"id":1,"name":"a","meta":{"k":[1,"<x>"]}}
list_except 200 [{"id":1,"name":"a","meta":{"k":[1,"<x>"]}}]
record_only 200 {"meta":{"k":[1,"<x>"]}}
one_name_and_status 201 {"id":1,"name":"a","meta":{"k":[1,"<x>"]}}
whole 200 {"id":1,"name":"a","meta":{"k":[1,"<x>"]},"secret":"s"}
with_methods 200 {"name":"a","meta":{"k":[1,"<x>"]},"shout":"A"}
methods_of_a_list 200 [{"id":1,"name":"a","shout":"A"}]
array_only 200 [{"meta":{"k":[1,"<x>"]}}]
text 200 [{"id":1,"name":"a","meta":{"k":[1,"\u003cx\u003e"]}}]
both 200 {"name":"a","meta":{"k":[1,"<x>"]}}
no_record 200 null
found 200 {"id":1,"name":"a","meta":{"k":[1,"<x>"]},"shout":"A"}
plain_columns 200 {"id":1,"name":"t"}
plain_list 200 [{"name":"t"}]
own_as_json 200 {"id":1,"name":"a","meta":{"k":[1,"<x>"]}}
own_text 200 {"name":"a","meta":{"k":[1,"\u003cx\u003e"]}}
array_text 200 [{"name":"a"}]
"####;

const ROUTES: &str = r####"  root "articles#index"
  get "/record_except", to: "docs#record_except"
  get "/list_except", to: "docs#list_except"
  get "/record_only", to: "docs#record_only"
  get "/one_name_and_status", to: "docs#one_name_and_status"
  get "/whole", to: "docs#whole"
  get "/with_methods", to: "docs#with_methods"
  get "/methods_of_a_list", to: "docs#methods_of_a_list"
  get "/array_only", to: "docs#array_only"
  get "/text", to: "docs#text"
  get "/both", to: "docs#both"
  get "/no_record", to: "docs#no_record"
  get "/found", to: "docs#found"
  get "/plain_columns", to: "docs#plain_columns"
  get "/plain_list", to: "docs#plain_list"
  get "/own_as_json", to: "docs#own_as_json"
  get "/own_text", to: "docs#own_text"
  get "/array_text", to: "docs#array_text"
"####;

const CONTROLLER: &str = r####"class DocsController < ApplicationController
  def record_except
    render json: Doc.first, except: [:secret]
  end

  def list_except
    render json: Doc.all, except: [:secret]
  end

  def record_only
    render json: Doc.first, only: [:meta]
  end

  def one_name_and_status
    render json: Doc.first, except: :secret, status: :created
  end

  def whole
    render json: Doc.first
  end

  def with_methods
    render json: Doc.first, only: [:name, :meta], methods: [:shout]
  end

  def methods_of_a_list
    render json: Doc.all, except: [:meta, :secret], methods: :shout
  end

  def array_only
    render json: Doc.all.to_a, only: [:meta]
  end

  def text
    render json: Doc.where(name: "a").to_json(except: [:secret])
  end

  def both
    render json: Doc.first, only: [:name, :meta], except: [:meta]
  end

  def no_record
    render json: Doc.find_by(name: "z"), except: [:secret]
  end

  def found
    render json: Doc.find_by!(name: "a"), except: [:secret], methods: [:shout]
  end

  def plain_columns
    render json: Tag.first, except: [:secret]
  end

  def plain_list
    render json: Tag.all, only: [:name]
  end

  def own_as_json
    render json: Doc.first.as_json(except: [:secret])
  end

  def own_text
    render json: Doc.first.to_json(only: [:name, :meta])
  end

  def array_text
    render json: [Doc.first].to_json(only: [:name])
  end
end
"####;

const REQUESTS: &str = r####"    get "/record_except"
    out << "record_except #{response.status} #{response.body}"
    get "/list_except"
    out << "list_except #{response.status} #{response.body}"
    get "/record_only"
    out << "record_only #{response.status} #{response.body}"
    get "/one_name_and_status"
    out << "one_name_and_status #{response.status} #{response.body}"
    get "/whole"
    out << "whole #{response.status} #{response.body}"
    get "/with_methods"
    out << "with_methods #{response.status} #{response.body}"
    get "/methods_of_a_list"
    out << "methods_of_a_list #{response.status} #{response.body}"
    get "/array_only"
    out << "array_only #{response.status} #{response.body}"
    get "/text"
    out << "text #{response.status} #{response.body}"
    get "/both"
    out << "both #{response.status} #{response.body}"
    get "/no_record"
    out << "no_record #{response.status} #{response.body}"
    get "/found"
    out << "found #{response.status} #{response.body}"
    get "/plain_columns"
    out << "plain_columns #{response.status} #{response.body}"
    get "/plain_list"
    out << "plain_list #{response.status} #{response.body}"
    get "/own_as_json"
    out << "own_as_json #{response.status} #{response.body}"
    get "/own_text"
    out << "own_text #{response.status} #{response.body}"
    get "/array_text"
    out << "array_text #{response.status} #{response.body}"
"####;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"docs\", force: :cascade do |t|\n    t.string \"name\"\n    t.json \"meta\"\n    t.string \"secret\"\n  end\n\n  create_table \"tags\", force: :cascade do |t|\n    t.string \"name\"\n    t.string \"secret\"\n  end\n\n  create_table \"articles\"",
        )
        .edit("config/routes.rb", "  root \"articles#index\"\n", ROUTES)
        .write("app/models/doc.rb", "class Doc < ApplicationRecord\n  def shout\n    name.upcase\n  end\nend\n")
        .write("app/models/tag.rb", "class Tag < ApplicationRecord\nend\n")
        .write("app/controllers/docs_controller.rb", CONTROLLER)
        .write(
            TEST,
            &format!(
                "require \"test_helper\"\n\nclass DocsControllerTest < ActionDispatch::IntegrationTest\n  test \"the options choose the columns\" do\n    Doc.create!(id: 1, name: \"a\", meta: {{ \"k\" => [1, \"<x>\"] }}, secret: \"s\")\n    Tag.create!(id: 1, name: \"t\", secret: \"s\")\n    out = []\n{REQUESTS}    assert_equal <<~'ANSWERS', out.join(\"\\n\") + \"\\n\"\n{}    ANSWERS\n  end\nend\n",
                ANSWERS.lines().map(|l| format!("      {l}\n")).collect::<String>()
            ),
        )
}
