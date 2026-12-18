//! Emitted-execution regression for destructured method parameters across
//! controller, model, and service methods, including one-element destructuring,
//! defaults referencing destructured locals, anonymous rest forwarding, and
//! whitespace-separated shorthand `.()` constant lookups.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n\n  def format_pair((left, right))\n    \"#{left}:#{right}\"\n  end\n\n  def first_only((first))\n    first\n  end\n\n  def with_default((a, b), c = a)\n    [a, b, c]\n  end\n",
        )
        .write(
            "app/services/pair_service.rb",
            r##"class PairService
  def self.collect(*items)
    items
  end

  def self.combine((a, b), suffix)
    "#{a}-#{b}-#{suffix}"
  end

  def self.single((only))
    only
  end

  def self.with_defaults((a, b), c = a)
    [a, b, c]
  end

  def self.with_kw_default((a, b), req:, d: b)
    [a, b, req, d]
  end

  def self.with_rest((a, b), *)
    [[a, b], collect(*)]
  end

  def self.shorthand_json(value)
    encode = ->(s) { s }
    encode. (JSON.generate(value))
  end

  def self.word_or
    a, = (nil or [5])
    a
  end
end
"##,
        )
        .write(
            "app/controllers/destructure_probes_controller.rb",
            r##"class DestructureProbesController < ApplicationController
  def show
    render plain: format_pair_response(["alpha", "beta"]) + "|" + first_item(["first", "second"]) + "|" + with_dep_default(["x", "y"])
  end

  private

  def format_pair_response((left, right))
    "#{left}=#{right}"
  end

  def first_item((head))
    head
  end

  def with_dep_default((a, b), c = a)
    "#{a}:#{b}:#{c.inspect}"
  end
end
"##,
        )
        .write(
            "app/services/probe_outer.rb",
            r##"module ProbeOuter
  module Marker
    TOKEN = "outer"
  end

  module Inner
    CALL = ->(x) { x }
    EARLY = CALL.(Marker::TOKEN)

    module Marker
      TOKEN = "inner"
    end
  end
end
"##,
        )
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/destructure_probe\", to: \"destructure_probes#show\"\n",
        )
        .write(
            "test/models/destructured_params_test.rb",
            r##"require "test_helper"

class DestructuredParamsTest < ActiveSupport::TestCase
  test "model and service destructured params execute with Ruby semantics" do
    article = articles(:one)
    assert_equal "left:right", article.format_pair(["left", "right"])
    assert_equal 10, article.first_only([10, 20])
    assert_equal [3, 4, nil], article.with_default([3, 4])
    assert_equal [3, 4, 9], article.with_default([3, 4], 9)

    assert_equal "x-y-z", PairService.combine(["x", "y"], "z")
    assert_equal 1, PairService.single([1, 2])
    assert_equal [5, 6, nil], PairService.with_defaults([5, 6])
    assert_equal [5, 6, 7], PairService.with_defaults([5, 6], 7)
    assert_equal [5, 6, 1, nil], PairService.with_kw_default([5, 6], req: 1)
    assert_equal [5, 6, 1, 8], PairService.with_kw_default([5, 6], req: 1, d: 8)
    assert_equal [[1, 2], [3, 4]], PairService.with_rest([1, 2], 3, 4)
    assert_equal "{\"ok\":true}", PairService.shorthand_json({ ok: true })
    assert_equal 5, PairService.word_or
    assert_equal "outer", ProbeOuter::Inner::EARLY
  end
end
"##,
        )
        .write(
            "test/controllers/destructured_params_controller_test.rb",
            r##"require "test_helper"

class DestructuredParamsControllerTest < ActionDispatch::IntegrationTest
  test "controller destructured helpers execute with Ruby semantics" do
    get "/destructure_probe"
    assert_response :success
    assert_equal "alpha=beta|first|x:y:nil", response.body
  end
end
"##,
        )
}

#[test]
fn destructured_params_execute_with_ruby_semantics() {
    app()
        .run_test("test/models/destructured_params_test.rb")
        .assert_passes();
    app()
        .run_test("test/controllers/destructured_params_controller_test.rb")
        .assert_passes();
}
