use super::emit_and_run;

/// `form.collection_select` as Rails' `Tags::CollectionSelect` renders
/// it: a `select` named for the field, the options
/// `options_from_collection_for_select` writes over the collection
/// (value and text read by name), the record's value selected, and the
/// `options` / `html_options` hashes a `select` takes (`include_blank:`,
/// a class). It had no lowering, and with `form` gone from the lowered
/// template the call reached the partial's own method and raised.
#[test]
fn a_collection_select_renders_the_collection_with_the_records_value_selected() {
    collection_select_app().run_test(TEST).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_collection_select_renders_the_collection_with_the_records_value_selected_on_spinel() {
    collection_select_app().run_spin_test(TEST).assert_passes();
}

/// `selected:` is the selection in place of the record's value, and the
/// prompt follows it: Rails' `options.fetch(:selected) { value }` decides
/// both, so `selected: nil` shows the prompt and selects nothing though the
/// record has a title.
#[test]
fn an_explicit_selection_decides_the_options_and_the_prompt() {
    emit_and_run::real_blog()
        .edit(
            "app/views/articles/_form.html.erb",
            "  <div class=\"inline\">\n",
            "  <%= form.collection_select :title, Article.order(:id), :title, :title, { selected: nil, prompt: \"Pick one\" } %>\n\n  <div class=\"inline\">\n",
        )
        .write(
            TEST,
            r##"require "test_helper"

class PickedTitlesControllerTest < ActionDispatch::IntegrationTest
  test "selected: nil shows the prompt and selects nothing" do
    get edit_article_url(articles(:one))
    assert_response :success
    assert_select "select#article_title option", Article.count + 1
    assert_select "select#article_title option:first-child[value='']", "Pick one"
    assert_select "select#article_title option[selected]", 0
  end
end
"##,
        )
        .run_test(TEST)
        .assert_passes();
}

const TEST: &str = "test/controllers/picked_titles_controller_test.rb";

fn collection_select_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/views/articles/_form.html.erb",
            "  <div class=\"inline\">\n",
            "  <%= form.collection_select :title, Article.order(:id), :title, :title, { include_blank: true }, { class: \"pick\" } %>\n\n  <div class=\"inline\">\n",
        )
        .write(
            TEST,
            r##"require "test_helper"

class PickedTitlesControllerTest < ActionDispatch::IntegrationTest
  test "every article is an option, the edited one's title selected" do
    Article.create!(title: "Ann & Bo", body: "A body long enough to be valid.")
    article = articles(:one)
    get edit_article_url(article)
    assert_response :success
    assert_select "select.pick[name='article[title]']#article_title"
    assert_select "select#article_title option", Article.count + 1
    assert_select "select#article_title option:first-child[value='']", 1
    assert_select "select#article_title option[selected]", 1
    assert_select "select#article_title option[selected][value=?]", article.title
    # Escaped as Rails escapes an option's value and text. Read from the
    # body: the harness's `Dom` compares an attribute selector with the
    # value as written, not decoded as Nokogiri does.
    assert_includes response.body, %(value="Ann &amp; Bo">Ann &amp; Bo</option>)
  end
end
"##,
        )
}

/// A value or text method named at render has no lowering: each option
/// reads it by name. It is refused, not left to a runtime call that no
/// target defines.
#[test]
fn a_collection_select_it_cannot_write_is_refused() {
    let form = "app/views/articles/_form.html.erb";
    let anchor = "  <div class=\"inline\">\n";
    for (call, refused) in [
        ("form.collection_select :title, Article.all, :title, :title", false),
        ("form.collection_select :title, Article.all, \"title\", :title", false),
        ("form.collection_select :title, Article.all, :title, :title, { selected: nil, prompt: true }, { class: \"pick\" }", false),
        ("form.collection_select :title, Article.all, :title, (article.persisted? ? :title : :body)", true),
        // `disabled:` among the options disables options, not the select.
        ("form.collection_select :title, Article.all, :title, :title, { disabled: [\"A\"] }", true),
        // A multiple select's selection compares as a collection.
        ("form.collection_select :title, Article.all, :title, :title, {}, { multiple: true }", true),
        // Which hash is options and which attributes is positional.
        ("form.collection_select :title, Article.all, :title, :title, local_assigns.fetch(:pick_options, {})", true),
        // A String-keyed attribute the lowering would drop.
        ("form.collection_select :title, Article.all, :title, :title, {}, { \"class\" => \"pick\" }", true),
        // A blank option decided at render.
        ("form.collection_select :title, Article.all, :title, :title, { include_blank: article.persisted? }", true),
        ("form.collection_select :title, Article.all, :title, :title, { include_blank: \"None\" }", false),
    ] {
        let errors = emit_and_run::real_blog().edit(form, anchor, &format!("  <%= {call} %>\n{anchor}")).check_errors();
        let hits = errors.iter().filter(|e| e.contains("collection_select")).count();
        assert_eq!(hits, usize::from(refused), "{call}: {errors:?}");
    }
}
