//! The Ruby half of `support/format_js_app.rs`.

use super::format_js_app::{TEST, app};

#[test]
fn format_js_renders_the_template_and_refuses_a_cross_origin_get() {
    app().run_test(TEST).assert_passes();
}

/// A strict target has no request to tell an XMLHttpRequest from another site's `<script>`, so the arm is reported.
#[test]
fn format_js_is_reported_where_no_runtime_checks_the_origin() {
    let (_, errors) = app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("format.js")), "{errors:#?}");
}

/// `format.any(:js)` registers the same JavaScript arm, so it is reported the same way.
#[test]
fn format_any_js_is_reported_where_no_runtime_checks_the_origin() {
    let (_, errors) = super::emit_and_run::real_blog()
        .edit(
            "app/controllers/articles_controller.rb",
            "  def show\n  end\n",
            "  def show\n    respond_to do |format|\n      format.html\n      format.any(:js) { render plain: \"alert(1)\" }\n    end\n  end\n",
        )
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("format.js")), "{errors:#?}");
}
