use super::emit_and_run;

/// `form.collection_check_boxes` as Rails' `Tags::CollectionCheckBoxes`
/// renders it: a hidden `name[]` with an empty value first, then per
/// item a box valued by its id, checked when the record's `_ids`
/// include it, named `name[]` and identified by the field's id and the
/// item's. With a block, each item renders as the template writes it,
/// its builder answering `check_box` and `text`; without one, the box
/// and its `<label for=…>`. It had no lowering, and with `form` gone
/// from the lowered template the call reached the partial's own method.
#[test]
fn a_block_renders_each_item_with_its_box_checked_by_the_records_ids() {
    check_box_app(BLOCK_FORM).run_test(TEST).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_block_renders_each_item_with_its_box_checked_by_the_records_ids_on_spinel() {
    check_box_app(BLOCK_FORM).run_spin_test(TEST).assert_passes();
}

/// Without a block, each box is followed by its label; `include_hidden:
/// false` drops the hidden companion.
#[test]
fn without_a_block_each_box_is_followed_by_its_label() {
    check_box_app(BLOCKLESS_FORM).run_test(TEST).assert_passes();
}

const TEST: &str = "test/controllers/comment_boxes_controller_test.rb";

const BLOCK_FORM: &str = "  <%= form.collection_check_boxes :comment_ids, Comment.order(:id), :id, :commenter do |box| %>\n    <% next if box.text == \"Skip\" %>\n    <label><%= box.check_box %> <%= box.text %></label>\n  <% end %>\n";
const BLOCKLESS_FORM: &str = "  <%= form.collection_check_boxes :comment_ids, Comment.order(:id), :id, :commenter, include_hidden: false %>\n";

fn check_box_app(markup: &str) -> emit_and_run::Overlay {
    let block = markup == BLOCK_FORM;
    // The block's `next` skips an item; without a block every item renders.
    let boxes = if block { "Comment.count - 1" } else { "Comment.count" };
    let expectations = if block {
        r##"    assert_select "input[type=hidden][name='article[comment_ids][]'][value='']", 1
    assert_includes response.body, %(<label><input type="checkbox" value="#{other.id}" name="article[comment_ids][]" id="article_comment_ids_#{other.id}" /> Ann &amp; Bo</label>)"##
    } else {
        r##"    assert_select "input[type=hidden][name='article[comment_ids][]']", 0
    assert_includes response.body, %(<input type="checkbox" value="#{other.id}" name="article[comment_ids][]" id="article_comment_ids_#{other.id}" /><label for="article_comment_ids_#{other.id}">Ann &amp; Bo</label>)"##
    };
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n  validate :comments_chosen\n\n  def comments_chosen\n    errors.add(:comment_ids, \"are not chosen\") if title == \"Wrong\"\n  end\n",
        )
        .edit("app/views/articles/_form.html.erb", "  <div class=\"inline\">\n", &format!("{markup}\n  <div class=\"inline\">\n"))
        .write(
            TEST,
            &format!(
                r##"require "test_helper"

class CommentBoxesControllerTest < ActionDispatch::IntegrationTest
  test "every comment is a box, the article's own checked" do
    article = articles(:one)
    other = articles(:two).comments.create!(commenter: "Ann & Bo", body: "A comment on the other article.")
    articles(:two).comments.create!(commenter: "Skip", body: "A comment the block skips.")
    get edit_article_url(article)
    assert_response :success
    assert_select "div.field_with_errors", 0
    assert_select "input[type=checkbox][name='article[comment_ids][]']", {boxes}
    assert_select "input[type=checkbox][checked]", article.comments.count
    article.comment_ids.each do |id|
      assert_select "input#article_comment_ids_#{{id}}[type=checkbox][checked][value='#{{id}}']", 1
    end
    assert_select "input#article_comment_ids_#{{other.id}}[checked]", 0
{expectations}
  end

  test "a field with errors wraps each box, not its label or the hidden input" do
    article = articles(:one)
    articles(:two).comments.create!(commenter: "Skip", body: "A comment the block skips.")
    patch article_url(article), params: {{ article: {{ title: "Wrong" }} }}
    assert_response :unprocessable_content
    # Read from the body: the harness's `Dom` takes `>` loosely, so a tag
    # that only follows a wrapper would count as inside it.
    wrapped = %(<div class="field_with_errors"><input type="checkbox")
    assert_equal {boxes}, response.body.split(wrapped).size - 1
    assert_select "input[type=checkbox][name='article[comment_ids][]']", {boxes}
    refute_includes response.body, %(<div class="field_with_errors"><input type="hidden" name="article[comment_ids][]")
    refute_includes response.body, %(<div class="field_with_errors"><label for="article_comment_ids_)
  end
end
"##
            ),
        )
}

/// The forms the lowering declines are refused, not left to a builder
/// call no target defines: a value method worked out at render, a
/// `checked:` asked of each item, attributes for every box, and a block
/// that asks its builder something else.
#[test]
fn a_collection_check_boxes_it_cannot_write_is_refused() {
    let form = "app/views/articles/_form.html.erb";
    let anchor = "  <div class=\"inline\">\n";
    for (markup, refused) in [
        (BLOCK_FORM, false),
        (BLOCKLESS_FORM, false),
        ("  <%= form.collection_check_boxes :comment_ids, Comment.all, :commenter, :commenter %>\n", false),
        ("  <%= form.collection_check_boxes :comment_ids, Comment.all, article.title, :commenter %>\n", true),
        ("  <%= form.collection_check_boxes :comment_ids, Comment.all, :id, :commenter, checked: ->(comment) { comment.id == 1 } %>\n", true),
        ("  <%= form.collection_check_boxes :comment_ids, Comment.all, :id, :commenter, {}, { class: \"box\" } %>\n", true),
        ("  <%= form.collection_check_boxes :comment_ids, Comment.all, :id, :commenter do |box| %>\n    <%= box.label { box.text } %>\n  <% end %>\n", false),
        ("  <%= form.collection_check_boxes :comment_ids, Comment.all, :id, :commenter do |box| %>\n    <%= box.label { article.title } %>\n  <% end %>\n", true),
        ("  <%= form.collection_check_boxes :comment_ids, Comment.all, :id, :commenter do |box| %>\n    <%= box.check_box checked: true %>\n  <% end %>\n", true),
        // An inner block naming its parameter `box` holds another object.
        ("  <%= form.collection_check_boxes :comment_ids, Comment.all, :id, :commenter do |box| %>\n    <%= box.check_box %><% Article.all.each do |box| %><%= box.text %><% end %>\n  <% end %>\n", true),
        ("  <%= form.collection_check_boxes :comment_ids, Comment.all, :id, :commenter do |box| %>\n    <%= box.check_box %><% [Article.all].each do |*box| %><%= box.text %><% end %>\n  <% end %>\n", true),
    ] {
        let errors = emit_and_run::real_blog().edit(form, anchor, &format!("{markup}{anchor}")).check_errors();
        let hits = errors.iter().filter(|e| e.contains("collection_check_boxes")).count();
        assert_eq!(hits, usize::from(refused), "{markup}: {errors:?}");
    }
}
