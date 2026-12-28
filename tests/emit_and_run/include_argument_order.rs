//! `include A, B` looks in A first: Ruby takes B, then A. The passes that look a method up in a class's modules
//! read the same order. Expected values are Ruby's.

use super::emit_and_run;
use emit_and_run::real_blog;

/// An `alias_method` a concern's `included do` makes copies the method the class answers with there.
#[test]
fn an_alias_in_an_included_block_copies_the_first_argument_s_method() {
    real_blog()
        .write("app/models/concerns/tag_a.rb", "module TagA\n  def tag = \"a\"\nend\n")
        .write("app/models/concerns/tag_b.rb", "module TagB\n  def tag = \"b\"\nend\n")
        .write("app/models/concerns/tag_kept.rb", "module TagKept\n  extend ActiveSupport::Concern\n\n  included do\n    alias_method :kept_tag, :tag\n  end\nend\n")
        .write("app/services/tagged.rb", "class Tagged\n  include TagA, TagB\n  include TagKept\nend\n")
        .run_ruby("got = [Tagged.new.tag, Tagged.new.kept_tag]\nraise got.inspect unless got == %w[a a]\n")
        .assert_passes();
}
