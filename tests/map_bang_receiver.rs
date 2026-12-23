//! `xs.map! { … }` replaces the array's elements, so a later read of `xs` answers what the block returned (#406): the
//! controller below rendered its payloads as `JSON.generate` writes an object, where Rails calls `as_json`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

fn app(show: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/payloads\", to: \"payloads#show\"\n")
        .write(
            "app/models/custom_payload.rb",
            "class CustomPayload\n  def as_json(options = {})\n    { \"value\" => \"rails\" }\n  end\nend\n",
        )
        .write("app/controllers/payloads_controller.rb", &format!("class PayloadsController < ApplicationController\n  def show\n{show}  end\nend\n"))
}

fn answers(show: &str, want: &str) {
    app(show)
        .run_ruby(&format!(
            r##"_, _, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/payloads", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
got = body.respond_to?(:join) ? body.join : body.to_s
raise "got #{{got}}" unless got == {want:?}
"##
        ))
        .assert_passes();
}

#[test]
fn a_later_read_sees_the_blocks_elements() {
    for bang in ["map!", "collect!"] {
        answers(
            &format!("    items = [\"primitive\"]\n    items.{bang} {{ CustomPayload.new }}\n    render json: items\n"),
            r#"[{"value":"rails"}]"#,
        );
    }
}

#[test]
fn a_call_that_may_not_run_keeps_the_old_element_too() {
    let show = "    items = [\"primitive\"]\n    items.map! { CustomPayload.new } if params[:wrap]\n    render json: items\n";
    answers(show, r#"["primitive"]"#);
}

#[test]
fn an_instance_variables_array_is_read_the_same_way() {
    let show = "    @items = [\"primitive\"]\n    @items.map! { CustomPayload.new }\n    render json: @items\n";
    answers(show, r#"[{"value":"rails"}]"#);
}
