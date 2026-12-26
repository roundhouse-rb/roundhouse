//! #2661: `render_to_string(html: …)` answers its string where it is read as text or handed to `render html:`. The
//! expected bodies are Action Pack 8.1.4's own.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/gadgets/text\" => \"gadgets#text\"\n  get \"/gadgets/markup\" => \"gadgets#markup\"\n  get \"/gadgets/direct\" => \"gadgets#direct\"\n  get \"/gadgets/unset\" => \"gadgets#unset\"\n  get \"/gadgets/partial\" => \"gadgets#partial\"\n  get \"/gadgets/nested\" => \"gadgets#nested\"\n  get \"/gadgets/values\" => \"gadgets#values\"\n",
        )
        .write("app/views/gadgets/_badge.html.erb", "<i><%= \"<badge>\" %></i>")
        .write(
            "app/controllers/gadgets_controller.rb",
            r##"class GadgetsController < ApplicationController
  def text
    escaped = render_to_string(html: "a<b")
    marked = render_to_string(html: "<i>m</i>".html_safe, layout: false)
    render plain: "#{escaped}|#{marked}|#{render_to_string(html: "n<#{1 + 1}")}", status: 201
  end

  def markup
    held = render_to_string(html: "a<b")
    render html: held
  end

  def direct
    render html: render_to_string(html: "c<")
  end

  def unset
    held = nil
    held = render_to_string(html: "a<b") if action_name == "other"
    render html: held
  end

  def partial
    held = render_to_string(partial: "gadgets/badge")
    render html: held
  end

  def nested
    render html: render_to_string(plain: "<p>")
  end

  def values
    held = render_to_string(html: "<")
    render json: { one: held, list: [held], inner: render_to_string(json: [1]) }
  end
end
"##,
        )
}

/// Each action, its status and its body.
pub const ANSWERS: &str = r##"[
  [:text, 201, "a&lt;b|<i>m</i>|n&lt;2"],
  [:markup, 200, "a&lt;b"],
  [:direct, 200, "c&lt;"],
  [:unset, 200, ""],
  [:partial, 200, "<i>&lt;badge&gt;</i>"],
  [:nested, 200, "&lt;p&gt;"],
  [:values, 200, "{\"one\":\"&lt;\",\"list\":[\"&lt;\"],\"inner\":\"[1]\"}"],
]"##;
