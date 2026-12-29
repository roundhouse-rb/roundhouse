use super::formless_collection_select_app::{TEST, app};

#[test]
fn a_collection_select_outside_a_form_reads_the_pages_record() {
    app().run_test(TEST).assert_passes();
}

#[test]
fn an_object_named_with_brackets_stays_reported() {
    let page = "<%= collection_select \"search[]\", :shelf_id, shelves, :id, :name %>";
    let (_emitted, errors) = app().write("app/views/shelves/_fields.html.erb", page).emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("collection_select")), "{errors:?}");
}
