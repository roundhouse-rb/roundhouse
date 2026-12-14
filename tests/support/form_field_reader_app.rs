//! A form field named after a model's own reader (a `def`, an `attr_reader` or a `delegate`), not a column, renders the reader's
//! value: Rails' field reads `public_send(field)`, so a private one reads nothing. lobsters' mod note form writes `f.hidden_field :username`, which
//! `ModNote` delegates to its user, and the field rendered no `value=`. Shared by `emit_and_run::form_field_reader`
//! (ruby) and `spinel_toolchain::form_field_reader` (the Spinel lane).

use super::emit_and_run;

pub const TEST: &str = "test/controllers/field_readers_controller_test.rb";

const CONTROLLER: &str = "class FieldReadersController < ApplicationController\n  def show\n    @comment = Comment.find(params[:id])\n    @comment.mood = \"calm\"\n    @comment.prime\n  end\nend\n";

const VIEW: &str = "<%= form_with model: @comment, url: \"/field_readers\" do |f| %>\n<%= f.hidden_field :title %>\n<%= f.text_field :shout %>\n<%= f.text_field :commenter %>\n<%= f.text_field :nothing %>\n<%= f.text_field :whisper %>\n<%= f.text_field :greeting %>\n<%= f.text_field :mood %>\n<%= f.text_field :secret %>\n<%= f.text_field :veiled %>\n<% end %>\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/comment.rb",
            "  belongs_to :article\n",
            "  belongs_to :article\n  delegate :title, to: :article\n  attr_accessor :mood\n  attr_accessor :veiled\n\n  def prime\n    @secret = \"hush\"\n  end\n\n  def shout\n    commenter.upcase\n  end\n\n  def nothing\n    \"\"\n  end\n\n  def greeting(prefix = \"hi \")\n    prefix + commenter\n  end\n\n  private\n\n  attr_reader :secret\n\n  def veiled\n    \"v\"\n  end\n\n  def whisper\n    commenter.downcase\n  end\n",
        )
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/field_readers/:id\", to: \"field_readers#show\"\n")
        .write("app/controllers/field_readers_controller.rb", CONTROLLER)
        .write("app/views/field_readers/show.html.erb", VIEW)
        .write(
            TEST,
            r#"require "test_helper"

class FieldReadersControllerTest < ActionDispatch::IntegrationTest
  test "a field named after a reader renders its value" do
    article = Article.create!(title: "Readers", body: "Body long enough.")
    comment = article.comments.create!(commenter: "bea", body: "hello")
    get "/field_readers/#{comment.id}"
    assert_response :success
    assert_includes response.body, %(type="hidden" value="Readers" name="comment[title]" id="comment_title")
    assert_includes response.body, %(type="text" value="BEA" name="comment[shout]" id="comment_shout")
    assert_includes response.body, %(type="text" value="bea" name="comment[commenter]" id="comment_commenter")
    assert_includes response.body, %(type="text" value="" name="comment[nothing]" id="comment_nothing")
    assert_includes response.body, %(type="text" name="comment[whisper]" id="comment_whisper")
    assert_includes response.body, %(type="text" value="hi bea" name="comment[greeting]" id="comment_greeting")
    assert_includes response.body, %(type="text" value="calm" name="comment[mood]" id="comment_mood")
    assert_includes response.body, %(type="text" name="comment[secret]" id="comment_secret")
    assert_includes response.body, %(type="text" name="comment[veiled]" id="comment_veiled")
  end
end
"#,
        )
}
