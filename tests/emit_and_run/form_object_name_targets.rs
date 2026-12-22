//! A url-only `form_with`'s `f.object_name` binds Rails' FormBuilder at request time, which only the Ruby family's
//! runtime carries. The strict targets keep refusing it (they emitted `new FormBuilder(...)` with no such class); the
//! Ruby family emits it.

use super::emit_and_run;
use roundhouse::project::BuildTarget;

fn app() -> emit_and_run::Overlay {
    let show = std::fs::read_to_string("fixtures/real-blog/app/views/articles/show.html.erb").unwrap();
    let show = format!("{show}\n<%= form_with(url: \"/b\") do |f| %><span id=\"on\"><%= f.object_name %></span><% end %>\n");
    emit_and_run::real_blog().write("app/views/articles/show.html.erb", &show)
}

#[test]
fn a_url_only_forms_object_name_is_refused_off_the_ruby_family() {
    let errors = app().check_errors();
    assert!(errors.iter().any(|e| e.contains("`form.object_name`")), "{errors:#?}");
}

#[test]
fn a_url_only_forms_object_name_emits_on_the_ruby_family() {
    let (_tree, errors) = app().emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
}
