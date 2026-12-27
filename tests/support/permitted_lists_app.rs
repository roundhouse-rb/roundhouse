//! `to_h` of permitted params with a list and a hash beside the scalars, as Rails 8.1.4 answers.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/labels_controller_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  post \"/labels/shown\", to: \"labels#shown\"\n  post \"/labels/keys\", to: \"labels#keys\"\n  post \"/labels/scalars\", to: \"labels#scalars\"\n",
        )
        .write(
            "app/controllers/labels_controller.rb",
            r##"class LabelsController < ApplicationController
  def shown
    render json: label_params.to_h
  end

  def keys
    sent = label_params.to_h
    render plain: "#{sent.keys.sort.join(",")} #{sent["tags"].inspect} #{sent["name"]}"
  end

  def scalars
    render json: params.require(:label).permit(:name).to_h
  end

  private

  def label_params
    params.require(:label).permit(:name, tags: [], place: [:city])
  end
end
"##,
        )
        .write(
            TEST,
            r##"require "test_helper"

class LabelsControllerTest < ActionDispatch::IntegrationTest
  test "the list is in it" do
    sent = { label: { name: "n", tags: ["p", "q"], place: { city: "Oslo", zip: "9" }, admin: "1" } }
    post "/labels/shown", params: sent
    assert_equal "{\"name\":\"n\",\"tags\":[\"p\",\"q\"],\"place\":{\"city\":\"Oslo\"}}", response.body
    post "/labels/keys", params: sent
    assert_equal "name,place,tags [\"p\", \"q\"] n", response.body
    post "/labels/scalars", params: sent
    assert_equal "{\"name\":\"n\"}", response.body
  end

  test "what is not sent is not" do
    post "/labels/shown", params: { label: { name: "n" } }
    assert_equal "{\"name\":\"n\"}", response.body
  end
end
"##,
        )
}
