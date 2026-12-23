//! A bare call whose name an app helper also has is the method the class's
//! own ancestors answer, in Ruby's order: the modules it includes, the last
//! one first, ahead of its parent.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "app/helpers/application_helper.rb",
            "module ApplicationHelper\n  def icon\n    \"helper icon\"\n  end\n\n  def label\n    \"helper label\"\n  end\nend\n",
        )
        .write("app/models/concerns/rounded.rb", "module Rounded\n  def icon\n    \"rounded icon\"\n  end\nend\n")
        .write("app/models/concerns/squared.rb", "module Squared\n  def icon\n    \"squared icon\"\n  end\nend\n")
        .write("app/models/base_button.rb", "class BaseButton\n  def icon\n    \"base icon\"\n  end\n\n  def label\n    \"base label\"\n  end\nend\n")
        .write("app/models/plain_button.rb", "class PlainButton < BaseButton\n  def text\n    \"#{icon}, #{label}\"\n  end\nend\n")
        .write(
            "app/models/shaped_button.rb",
            "class ShapedButton < BaseButton\n  include Rounded\n  include Squared\n\n  def text\n    \"#{icon}, #{label}\"\n  end\nend\n",
        )
}

#[test]
fn a_name_an_ancestor_and_a_helper_both_have_is_the_ancestors() {
    let errors = app().check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
    app()
        .run_ruby(
            "got = [PlainButton.new.text, ShapedButton.new.text]\nraise got.inspect unless got == [\"base icon, base label\", \"squared icon, base label\"]\nputs \"ancestor names passed\"\n",
        )
        .assert_passes();
}
