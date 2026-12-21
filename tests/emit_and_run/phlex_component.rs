//! A Phlex component in the blog is lowered at ingest (`ingest::phlex`):
//! `check` reports nothing and the emitted Ruby renders what Phlex 2.4.1
//! renders for it, with no phlex gem in the emitted tree.

use super::emit_and_run;

const COMPONENTS: &str = r##"class PostCard < Phlex::HTML
  def initialize(title:, tags:)
    @title = title
    @tags = tags
  end

  def view_template
    article(class: ["card", @tags]) do
      h2 { @title }
      div(class: "body") { yield }
    end
  end
end

class PostList < Phlex::HTML
  def view_template
    ul do
      ["One", "<Two>"].each do |title|
        li { render PostCard.new(title: title, tags: [:new_post]) { "by me" } }
      end
    end
  end
end
"##;

#[test]
fn a_phlex_component_renders_in_the_blog() {
    let run = emit_and_run::real_blog().write("app/components/post_list.rb", COMPONENTS).run_ruby(
        r##"
html = PostList.new.call
expected = %(<ul><li><article class="card new-post"><h2>One</h2><div class="body">by me</div></article></li>) +
  %(<li><article class="card new-post"><h2>&lt;Two&gt;</h2><div class="body">by me</div></article></li></ul>)
raise "rendered #{html}" unless html == expected
puts "phlex component passed"
"##,
    );
    run.assert_passes();
    assert!(run.stdout.contains("phlex component passed"));
}

/// A component under a long chain of app base classes, whose template is
/// picked by a class-body `if` as the class loads, renders in the blog as
/// it does with Phlex.
#[test]
fn a_component_through_a_long_chain_with_a_branch_renders_in_the_blog() {
    let mut source = String::from("class ChainBase0 < Phlex::HTML\nend\n");
    for i in 1..=70 {
        source.push_str(&format!("class ChainBase{i} < ChainBase{}\nend\n", i - 1));
    }
    source.push_str(
        "class Chained < ChainBase70\n  if ENV[\"PHLEX_TEMPLATE\"] == \"plain\"\n    def view_template\n      plain \"plain\"\n    end\n  else\n    def view_template\n      p(class: \"branch\") { \"else\" }\n    end\n  end\nend\n",
    );
    // Set for the process, so the shell's environment does not pick the branch.
    let run = emit_and_run::real_blog().write("app/components/chained.rb", &source).run_ruby_env(
        r##"
html = Chained.new.call
raise "rendered #{html}" unless html == %(<p class="branch">else</p>)
puts "chained component passed"
"##,
        &[("PHLEX_TEMPLATE", "branch")],
    );
    run.assert_passes();
    assert!(run.stdout.contains("chained component passed"));
}
