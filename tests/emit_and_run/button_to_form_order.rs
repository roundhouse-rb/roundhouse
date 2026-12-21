//! `button_to`'s form is written as ActionView 8.1 writes it: `class`, `method`, `action` (no token: the test
//! environment turns forgery protection off, as Rails' does). The lowering writes the form's attributes in the order it
//! evaluates them, so a computed
//! `form_class:` keeps the url ahead of it, as Ruby evaluates the call: a class that changes what the url reads must
//! not reach the url. The GET button has no token, so its url is evaluated once.
//!
//! Both views also render under real ActionView ([`both_views_render_as_rails_renders_them`]): the same forms, but
//! the two whose class and url both run code, which each side writes whole in its own order.
use super::emit_and_run;

#[path = "../support/prerequisite.rs"]
mod prerequisite;

const TEST: &str = "test/controllers/form_orders_controller_test.rb";

const VIEW: &str = r##"<%= button_to "Go", "/b", form_class: "f" %>
<%= button_to "G", "/g", method: :get, form_class: "k" %>
<% k = "cd" %><%= button_to "L", "/l", form_class: k %>
<% n = 1 %><%= button_to "Next", "/b?n=#{n}", method: :get, form_class: (n += 1).to_s %>
<% m = 1 %><%= button_to "P", "/p?m=#{m}", form_class: (m += 10).to_s %>
"##;

/// What Rails and the emitted [`VIEW`] both write.
const WRITES: &[&str] = &[
    r#"<form class="f" method="post" action="/b"><button type="submit">Go</button></form>"#,
    r#"<form class="k" method="get" action="/g"><button type="submit">G</button></form>"#,
    r#"<form class="cd" method="post" action="/l"><button type="submit">L</button></form>"#,
    r#"action="/b?n=1""#,
    r#"class="2""#,
    r#"action="/p?m=1""#,
    r#"class="11""#,
];

/// The url as Ruby evaluates it, before the class changes what it reads.
const NOT_WRITTEN: &[&str] = &[r#"action="/b?n=2""#, r#"action="/p?m=11""#];

/// The two forms whose computed class follows a computed url, whole: Rails writes `class` first, the emitted form
/// `action` first.
const RAILS_ORDER: &[&str] = &[
    r#"<form class="2" method="get" action="/b?n=1"><button type="submit">Next</button></form>"#,
    r#"<form class="11" method="post" action="/p?m=1"><button type="submit">P</button></form>"#,
];
const EMITTED_ORDER: &[&str] = &[
    r#"<form action="/b?n=1" method="get" class="2"><button type="submit">Next</button></form>"#,
    r#"<form action="/p?m=1" method="post" class="11"><button type="submit">P</button></form>"#,
];

/// The integration test that GETs `path` and finds each of `writes` in the body, and none of `not_written`.
fn controller_test(class: &str, path: &str, writes: &[&str], not_written: &[&str]) -> String {
    let mut test = format!(
        "require \"test_helper\"\n\nclass {class} < ActionDispatch::IntegrationTest\n  test \"the view writes Rails' button_to forms\" do\n    get {path:?}\n    assert_response :success\n"
    );
    for s in writes {
        test += &format!("    assert_includes response.body, {s:?}\n");
    }
    for s in not_written {
        test += &format!("    refute_includes response.body, {s:?}\n");
    }
    test + "  end\nend\n"
}

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/form_orders\", to: \"form_orders#index\"\n")
        .write("app/controllers/form_orders_controller.rb", "class FormOrdersController < ApplicationController\n  def index\n  end\nend\n")
        .write("app/views/form_orders/index.html.erb", VIEW)
        .write(TEST, &controller_test("FormOrdersControllerTest", "/form_orders", &[WRITES, EMITTED_ORDER].concat(), NOT_WRITTEN))
}

#[test]
fn button_to_writes_rails_form_and_its_url_as_ruby_evaluates_it() {
    app().run_test(TEST).assert_passes();
}

const COMPUTED_TEST: &str = "test/controllers/computed_buttons_controller_test.rb";

/// A label and a url computed as Strings, which the inline form declines (both run code, and its markup writes the
/// url first): the runtime `button_to_raw` writes them, POST and GET, as ActionView 8.1 does, the label evaluated
/// before the url and escaped once (a safe `h(x)` part kept as it is), the options kept, a helper in them lowered as
/// anywhere else in the view and its value escaped once, at the form's class, a button attribute and a `data:` value,
/// as Rails escapes an html-safe value. The view module defines neither `button_to` nor `truncate`, so a call left
/// bare raised NoMethodError.
const COMPUTED_VIEW: &str = r##"<% a = "x" %><%= button_to("Go" + a, "/b?n=" + a.length.to_s) %>
<%= button_to("Go" + a, "/g?n=" + a.length.to_s, method: :get) %>
<% n = 1 %><%= button_to("N" + (n += 1).to_s, "/n?n=" + n.to_s) %>
<% lt = "<" %><%= button_to(h(lt) + "&", "/e?x=" + lt.length.to_s, form_class: "f") %>
<%= button_to("Go" + a, articles_path + "?n=1") %>
<%= button_to("Go" + a, "/c" + a, form_class: truncate("<&bcdef", length: 5)) %>
<%= button_to(h(truncate("<&bcdef", length: 5)), "/h" + a) %>
<%= button_to("Go" + a, "/t" + a, title: truncate("a&<bcdef", length: 6), name: h("<&"), data: { x: truncate("<&bcdef", length: 5) }) %>
"##;

const COMPUTED_WRITES: &[&str] = &[
    r#"<form class="button_to" method="post" action="/b?n=1"><button type="submit">Gox</button></form>"#,
    r#"<form class="button_to" method="get" action="/g?n=1"><button type="submit">Gox</button></form>"#,
    r#"<form class="button_to" method="post" action="/n?n=2"><button type="submit">N2</button></form>"#,
    r#"<form class="f" method="post" action="/e?x=1"><button type="submit">&lt;&amp;</button></form>"#,
    r#"<form class="button_to" method="post" action="/articles?n=1"><button type="submit">Gox</button></form>"#,
    r#"<form class="&lt;&amp;..." method="post" action="/cx"><button type="submit">Gox</button></form>"#,
    r#"<form class="button_to" method="post" action="/hx"><button type="submit">&lt;&amp;...</button></form>"#,
    // The button's own attributes by their parts: Rails writes them before `type` (S15 is that order).
    r#"title="a&amp;&lt;...""#,
    r#"name="&lt;&amp;""#,
    r#"data-x="&lt;&amp;...""#,
];

fn computed_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/computed_buttons\", to: \"computed_buttons#index\"\n")
        .write("app/controllers/computed_buttons_controller.rb", "class ComputedButtonsController < ApplicationController\n  def index\n  end\nend\n")
        .write("app/views/computed_buttons/index.html.erb", COMPUTED_VIEW)
        .write(COMPUTED_TEST, &controller_test("ComputedButtonsControllerTest", "/computed_buttons", COMPUTED_WRITES, &[]))
}

#[test]
fn a_computed_label_and_url_go_to_the_runtime_button_to() {
    computed_app().run_test(COMPUTED_TEST).assert_passes();
}

/// [`VIEW`] and [`COMPUTED_VIEW`] as ActionView renders them in the test environment: forgery protection off, and
/// `button_to` writing a `<button>` (`load_defaults` 7.0 on), `articles_path` the route's path.
#[test]
fn both_views_render_as_rails_renders_them() {
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/rails_oracle.rb");
    let script = format!(
        r##"require {helper:?}
unless RailsOracle.available?("actionview", "actionpack")
  warn "skipping button_to oracle: #{{RailsOracle.label}} needs actionview and actionpack"
  exit 77
end
RailsOracle.activate("actionview", "actionpack")
require "action_view"
require "action_controller"
ActionView::Helpers::UrlHelper.button_to_generates_button_tag = true
view = ActionView::Base.with_empty_template_cache.new(ActionView::LookupContext.new([]), {{}}, nil)
view.define_singleton_method(:protect_against_forgery?) {{ false }}
view.define_singleton_method(:articles_path) {{ "/articles" }}
print view.render(inline: ENV.fetch("RH_VIEW")), view.render(inline: ENV.fetch("RH_COMPUTED_VIEW"))
"##
    );
    let output = std::process::Command::new("ruby")
        .args(["-e", &script])
        .env("RH_VIEW", VIEW)
        .env("RH_COMPUTED_VIEW", COMPUTED_VIEW)
        .output()
        .expect("Rails oracle");
    if output.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&output.stderr).trim());
        return;
    }
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let html = String::from_utf8_lossy(&output.stdout);
    for s in WRITES.iter().chain(RAILS_ORDER).chain(COMPUTED_WRITES) {
        assert!(html.contains(s), "Rails does not write {s}:\n{html}");
    }
    for s in NOT_WRITTEN.iter().chain(EMITTED_ORDER) {
        assert!(!html.contains(s), "Rails writes {s}:\n{html}");
    }
}
