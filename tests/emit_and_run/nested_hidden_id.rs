use super::nested_hidden_id_app::{SCRIPT, app};

#[test]
fn a_nested_record_s_hidden_id_is_added_as_rails_does() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("hidden id passed"), "{}", run.stdout);
}

/// Where a mark in the page could not say what was shown or written: text taken from the cache, and a `begin` that is left. And
/// where a builder inside takes the name, whose record would stand in for this one's.
#[test]
fn a_page_whose_marks_would_not_run_stays_reported() {
    let write = "<% if b.object.title == \"a\" %><%= b.hidden_field :id %><% end %>";
    for body in [
        format!("<% cache b.object do %>x<% end %>{write}"),
        format!("{write}<%= b.fields_for :shelf do |b| %><%= b.text_field :name %><% end %>"),
        format!("<% begin %>{write}<% rescue ArgumentError %>r<% end %>"),
    ] {
        let page = format!("<%= form_with(model: shelf, url: \"/s\") do |f| %><%= f.fields_for :books do |b| %>{body}<% end %><% end %>");
        let (_emitted, errors) = app().write("app/views/shelves/_alone.html.erb", &page).emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("fields_for nested attributes")), "{body}: {errors:?}");
    }
}
