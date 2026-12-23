//! `Nokogiri::HTML.parse` and `.fragment` are catalogued, as `Nokogiri::HTML5`'s are: a class that calls them
//! is not reported as calling a method nothing knows. Campfire's `OpengraphEmbed` does, from a `lib/` file that
//! includes `ActiveModel::Model`, which is checked as a model's is.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const EMBED: &str = r#"class ActionText::Attachment::OpengraphEmbed
  include ActiveModel::Model

  attr_accessor :href, :description

  class << self
    def from_content(content)
      fragment = Nokogiri::HTML.fragment(content)
      link = fragment.at_css("a")
      document = Nokogiri::HTML.parse(content)
      new(href: link&.[]("href"), description: document.at_css("p")&.text)
    end
  end
end
"#;

#[test]
fn a_form_that_parses_html_with_nokogiri_html_has_no_errors() {
    let errors = emit_and_run::empty_app().write("lib/rails_ext/opengraph_embed.rb", EMBED).check_errors();
    assert!(errors.is_empty(), "{errors:?}");
}
