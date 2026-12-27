//! A class's own `run_callbacks` is called by its name, though the runtime has a chain for the event.

#[test]
fn an_app_s_own_run_callbacks_is_what_another_receiver_answers() {
    let run = super::emit_and_run::real_blog()
        .write("app/models/plain.rb", "class Plain\n  def run_callbacks(event)\n    [event, yield]\n  end\nend\n")
        .write("app/models/plain_caller.rb", "class PlainCaller\n  def self.call = Plain.new.run_callbacks(:save) { 7 }\nend\n")
        .run_ruby("p PlainCaller.call\n");
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), "[:save, 7]");
}

/// Its own, its parent's and a concern's, each asked with and without `self`.
#[test]
fn a_model_s_own_run_callbacks_is_what_self_answers() {
    let chain = "  define_model_callbacks :publish\n  before_publish { throw :abort }\n";
    let calls = "  def named = self.run_callbacks(:publish) { 1 }\n  def bare = run_callbacks(:publish) { 1 }\n";
    let own = "  def run_callbacks(event)\n    [event, yield]\n  end\n";
    let run = super::emit_and_run::real_blog()
        .write("app/models/own_article.rb", &format!("class OwnArticle < ApplicationRecord\n  self.table_name = \"articles\"\n  extend ActiveModel::Callbacks\n{chain}{calls}{own}end\n"))
        .write("app/models/child_article.rb", "class ChildArticle < OwnArticle\n  def from_child = self.run_callbacks(:publish) { 2 }\nend\n")
        .write("app/models/concerns/running.rb", &format!("module Running\n  extend ActiveSupport::Concern\n\n{own}end\n"))
        .write("app/models/mixed_article.rb", &format!("class MixedArticle < ApplicationRecord\n  self.table_name = \"articles\"\n  extend ActiveModel::Callbacks\n  include Running\n{chain}{calls}end\n"))
        .run_ruby("p OwnArticle.new.named, OwnArticle.new.bare, ChildArticle.new.from_child, MixedArticle.new.named, MixedArticle.new.bare\n");
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), "[:publish, 1]\n[:publish, 1]\n[:publish, 2]\n[:publish, 1]\n[:publish, 1]");
}
