//! #1706: form builder calls the Roda conversion writes as HTML, and what Rails 8.1.4 renders for each
//! (`roda_form_fields_rails.txt`): for a new record, one with values, one with none, and one its validations refused.

use super::emit_and_run;

pub const FIELDS: &[&str] = &[
    r#"form.label :title"#,
    r#"form.label :author_id"#,
    r#"form.label :title, "T & <b>", class: "x""#,
    r#"form.label(:body, for: "zz", data: { a_b: 1, on: true })"#,
    r#"form.text_field :title"#,
    r#"form.text_field :title, class: ["base two", {"ok": article.errors[:title].none?, "bad": article.errors[:title].any?}]"#,
    r#"form.text_field :title, maxlength: 20, placeholder: "a \"q\" <", required: true, disabled: false, autofocus: nil"#,
    r#"form.text_field "title", id: nil, name: "n", value: "v", size: 3"#,
    r#"form.number_field :views"#,
    r#"form.number_field :views, in: 1..10, step: 0.5"#,
    r#"form.number_field :views, within: 1...10, class: "n", min: 3"#,
    r#"form.number_field :rating, step: :any"#,
    r#"form.email_field :title, multiple: true"#,
    r#"form.password_field :title"#,
    r#"form.password_field :title, class: "p", value: "x""#,
    r#"form.telephone_field :title"#,
    r#"form.phone_field :title"#,
    r#"form.url_field :title"#,
    r#"form.search_field :title, aria: { label: "s", hidden: false }"#,
    r#"form.color_field :color, class: "c""#,
    r##"form.color_field :color, value: "#112233""##,
    r#"form.range_field :views, in: 0..5"#,
    r#"form.hidden_field :title"#,
    r#"form.hidden_field :author_id, value: 7, class: "h""#,
    r#"form.text_area :body"#,
    r#"form.textarea :body, rows: 4, class: ["w"], size: "40x5""#,
    r#"form.text_area :body, value: "<&""#,
    r#"form.check_box :active"#,
    r#"form.checkbox :active, { class: "k", disabled: true }, "yes", "no""#,
    r#"form.check_box :title, {}, "Hello World", nil"#,
    r#"form.check_box :views, { id: "vv", include_hidden: false }, 3"#,
    r#"form.check_box :active, checked: true"#,
    r#"form.radio_button :title, "Hello World""#,
    r#"form.radio_button :views, 3, class: "r""#,
    r#"form.radio_button :active, true"#,
    r#"form.radio_button :title, "a.b (c)", checked: true"#,
    r#"form.select :title, ["Hello World", "b"]"#,
    r#"form.select :views, [["Zero", 0], ["Three", 3]], { include_blank: true }, class: "s""#,
    r#"form.select :title, { "A&B" => "a", "H" => "Hello World" }, { prompt: "Pick" }"#,
    r#"form.select :title, ["a"], { include_blank: "None" }, required: true"#,
    r#"form.select :title, ["a"], {}, required: true"#,
    r#"form.select :active, [["Y", true], ["N", false]]"#,
    r#"form.submit"#,
    r#"form.submit "Go <", class: "b""#,
    r#"form.submit class: "b", data: { turbo: false }, id: "s""#,
    r#"form.email_field :title, multiple: "false", disabled: "false""#,
    r#"form.text_field :title, class: ["x", false, nil, "false"], lang: false"#,
    r#"form.text_area :body, value: false"#,
];

pub const RAILS: &str = include_str!("roda_form_fields_rails.txt");

/// The records each state renders, as Ruby both sides read, and the reader of a page's fields.
pub const STATES: &str = r##"
FULL = { title: "Hello World", body: "long enough <b> & \"q\" 'x'", views: 3, rating: 1.5, active: false, color: "#AABBCC", author_id: 7 }
NONE = { title: nil, body: nil, views: nil, rating: nil, active: nil, color: nil, author_id: nil }
REFUSED = { "title" => "", "body" => "short", "views" => "4", "rating" => "2.5", "active" => "0", "color" => "red", "author_id" => "9" }

def show(state, html)
  fields = html.scan(/<!--(\d+)-->(.*?)<!--\/\1-->/m)
  raise "no field in #{html}" if fields.empty?
  fields.each { |at, field| puts "== #{state} #{at}", field }
end
"##;

/// Every field inside its line's other markup, over a form of `article`.
pub fn fields_erb() -> String {
    FIELDS.iter().enumerate().map(|(at, call)| format!("  <p><!--{at}--><%= {call} %><!--/{at}--> at {at}</p>\n")).collect()
}

pub fn app() -> emit_and_run::Overlay {
    let columns = "    t.integer \"views\", default: 0\n    t.float \"rating\"\n    t.boolean \"active\", default: true\n    t.string \"color\"\n    t.integer \"author_id\"\n";
    emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"title\"\n", &format!("    t.string \"title\"\n{columns}"))
        .edit(
            "app/controllers/articles_controller.rb",
            "params.expect(article: [ :title, :body ])",
            "params.expect(article: [ :title, :body, :views, :rating, :active, :color, :author_id ])",
        )
        .write(
            "app/views/articles/_form.html.erb",
            &format!("<%= form_with(model: article, class: \"contents\") do |form| %>\n{}<% end %>\n", fields_erb()),
        )
}
