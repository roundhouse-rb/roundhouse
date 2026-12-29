use super::field_named_at_render_app::{TEST, app};
use roundhouse::project::BuildTarget;

#[test]
fn a_field_named_in_a_loop_is_the_column_it_works_out_to() {
    app().run_test(TEST).assert_passes();
}

/// On Spinel these were left out of the page without a word.
#[test]
fn a_field_no_column_can_be_is_reported() {
    for field in ["form.label \"shelf#{i}_id\"", "form.text_field \"shelf#{i}_id\"", "form.collection_select \"shelf#{i}_id\", @shelves, :id, :name"] {
        let page = format!("<%= form_with(model: @loan) do |form| %><% (1..2).each do |i| %><%= {field} %><% end %><% end %>");
        let (_emitted, errors) = app().write("app/views/loans/new.html.erb", &page).emit(BuildTarget::Spinel);
        assert!(errors.iter().any(|e| e.contains("form builder field")), "{field}: {errors:?}");
    }
}
