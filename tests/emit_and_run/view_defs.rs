//! The Ruby half of `support/view_defs_app.rs`.

use super::view_defs_app::{TEST, app, tested};

#[test]
fn a_template_calls_the_methods_it_defines() {
    tested().run_test(TEST).assert_passes();
}

/// What a lambda would answer otherwise than the method keeps the report.
#[test]
fn a_def_that_is_no_lambda_is_reported() {
    for template in [
        // Defined where the branch runs.
        "<% if @names.any? %><% def one = 1 %><% end %><%= one %>\n",
        "<%= content_tag(:p) do %><% def one = 1 %><%= one %><% end %><%= one %>\n",
        "<% [1, 2].each do |n| %><%= n > 1 ? one : 0 %><% def one = 1 %><% end %>\n",
        "<% def each_name\n  yield 1\nend %><% each_name { |n| } %>\n",
        // Before its `def`, Ruby has no such method.
        "<%= one %><% def one = 1 %>\n",
        "<% def two = one + 1 %><% def one = 1 %><%= two %>\n",
        // The method asks for a helper of the name, the lambda would read the local.
        "<% title = 1 %><% def shown = title %><%= shown %>\n",
        "<% def last_of(first = 1, last) = last %><%= last_of(2) %>\n",
        // Markup or text, as it runs.
        "<% def shown(name) = name ? content_tag(:b, name) : \"<none>\" %><%= shown(nil) %>\n",
        "<% def shown(name) = truncate(name) %><%= shown(\"a\") %>\n",
        "<% def shown(name)\n  while name\n    return name\n  end\n  content_tag(:b, 1)\nend %><%= shown(\"<\") %>\n",
        "<% def shown(name)\n  link = link_to(name, \"/\")\n  link\nend %><%= shown(\"a\") %>\n",
        "<% def shown(name) = user_box(name) %><%= shown(\"a\") %>\n",
        "<% def shown(name) = label_tag(name) %><%= shown(\"a\") %>\n",
        "<% def shown(name) = name %><% kept = shown(\"a\") %><%= kept %>\n",
        "<% def shown(name) = name && content_tag(:b, name) %><%= shown(nil) ? 1 : 2 %>\n",
        "<% def shown(name) = name && content_tag(:b, name) %><%= shown(nil) || 2 %>\n",
        // A pattern's local is the method's.
        "<% at = 1 %><% def one(n)\n  n => [at]\n  1\nend %><% one([2]) %><%= at %>\n",
        "<% def one = \"#{__callee__}\" %><%= one %>\n",
        // A default's local is the method's.
        "<% at = 1 %><% def one(n = (at = 2)) = n + 1 %><%= one > 2 %><%= at %>\n",
        "<% def one(n = two) = n > 1 %><%= one %><% def two = 2 > 1 %><%= two %>\n",
        // Names a lambda has not, or that would hide it.
        "<% def one = 1 %><%= send(:one) %>\n",
        "<% def one = 1 %><%= respond_to?(\"one\") %>\n",
        "<% def one = 1 %><%= defined?(one) %>\n",
        "<% def one = 1 %><%= defined?(one.size) %>\n",
        // It answers the name, as the last of its block.
        "<%= [1].map { |n| n; def one = 1 }.join %>\n",
        "<% def one(n) = n > 1 %><%= [1].map(&method(:one)).size %>\n",
        "<% [3] => [rh_one] %><% def one = 1 %><%= one %><%= rh_one %>\n",
        "<% def shown(name) = name && content_tag(:b, name) %><%= shown(nil).nil? %>\n",
        "<% def one\n  [1].map { |rand| rand }\n  rand > 1\nend %><%= one %>\n",
        "<% def one = 1 %><% def two(rh_one) = one %><%= two(nil) %>\n",
        "<% def ok? = 1 %><% def ok_p = 2 %><%= ok? %><%= ok_p %>\n",
    ] {
        let (_tree, errors) = app(template)
            .write("app/helpers/names_helper.rb", "module NamesHelper\n  def user_box(name) = name\n  def label_tag(name) = name\nend\n")
            .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("nested def")), "{template}: {errors:#?}");
    }
}
