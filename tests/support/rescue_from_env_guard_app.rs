//! A `rescue_from` declared under a class-body `unless Rails.env.development?` handles its exception outside
//! development, and one under `if Rails.env.development?` does not. lobsters answers an unknown format with its 404
//! page this way; the declaration was dropped with the conditional, and `/comments.json` answered 406. A handler the
//! condition leaves undeclared leaves an earlier one for the same exception in charge; an environment the runtime
//! names no predicate for (`review?`) is read as the name it compares. An exception only an undeclared handler names goes on to its `cause`.
//! Shared by `emit_and_run::rescue_from_env_guard` (ruby) and `spinel_toolchain::rescue_from_env_guard`.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/format_probes_controller_test.rb";

const CONTROLLER: &str = "class FormatProbesController < ApplicationController\n  rescue_from ArgumentError do\n    render plain: \"any env\", status: :unprocessable_entity\n  end\n\n  if Rails.env.development?\n    rescue_from ArgumentError do\n      render plain: \"dev arg\", status: :gone\n    end\n  end\n\n  unless Rails.env.review?\n    rescue_from KeyError do\n      render plain: \"not review\", status: :conflict\n    end\n  end\n\n  if Rails.env.test?\n    rescue_from NotImplementedError do\n      render plain: \"not implemented\", status: :not_implemented\n    end\n  end\n\n  if Rails.env.local?\n    rescue_from FloatDomainError do\n      render plain: \"local\", status: :conflict\n    end\n  end\n\n  if Rails.env.development?\n    rescue_from RangeError do\n      render plain: \"dev range\", status: :gone\n    end\n  end\n\n  if Rails.env.review?\n    rescue_from IndexError do\n      render plain: \"review\", status: :gone\n    end\n  end\n\n  unless Rails.env.development?\n    rescue_from ActionController::UnknownFormat do\n      render plain: \"not here\", status: :not_found\n    end\n  end\n\n  if Rails.env.development?\n    rescue_from ActiveRecord::RecordNotFound do\n      render plain: \"dev only\", status: :gone\n    end\n  end\n\n  def show\n    respond_to do |format|\n      format.html { render plain: \"html\" }\n    end\n  end\n\n  def unbuilt\n    raise NotImplementedError, \"later\"\n  end\n\n  def floaty\n    raise FloatDomainError, \"nan\"\n  end\n\n  def wrapped\n    begin\n      raise ArgumentError, \"inner\"\n    rescue ArgumentError\n      raise RangeError, \"outer\"\n    end\n  end\n\n  def keyed\n    raise KeyError, \"x\"\n  end\n\n  def bad\n    raise ArgumentError, \"no\"\n  end\n\n  def missing\n    Article.find(0)\n    render plain: \"found\"\n  end\nend\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/format_probes/show\", to: \"format_probes#show\"\n  get \"/format_probes/missing\", to: \"format_probes#missing\"\n  get \"/format_probes/bad\", to: \"format_probes#bad\"\n  get \"/format_probes/keyed\", to: \"format_probes#keyed\"\n  get \"/format_probes/wrapped\", to: \"format_probes#wrapped\"\n  get \"/format_probes/floaty\", to: \"format_probes#floaty\"\n  get \"/format_probes/unbuilt\", to: \"format_probes#unbuilt\"\n",
        )
        .write("app/controllers/format_probes_controller.rb", CONTROLLER)
        .write(
            TEST,
            r#"require "test_helper"

class FormatProbesControllerTest < ActionDispatch::IntegrationTest
  test "a rescue_from under a Rails.env condition handles as the environment says" do
    get "/format_probes/show.json"
    assert_response :not_found
    assert_equal "not here", response.body
    status = begin
      get "/format_probes/missing"
      response.status
    rescue ActiveRecord::RecordNotFound
      404
    end
    assert_equal 404, status
    get "/format_probes/bad"
    assert_response :unprocessable_entity
    assert_equal "any env", response.body
    get "/format_probes/keyed"
    assert_response :conflict
    assert_equal "not review", response.body
    get "/format_probes/wrapped"
    assert_response :unprocessable_entity
    assert_equal "any env", response.body
    get "/format_probes/floaty"
    assert_response :conflict
    assert_equal "local", response.body
    get "/format_probes/unbuilt"
    assert_response :not_implemented
    assert_equal "not implemented", response.body
  end
end
"#,
        )
}
