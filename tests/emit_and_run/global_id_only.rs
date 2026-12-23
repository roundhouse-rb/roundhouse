use super::emit_and_run;

/// `only:` says which models a gid may name; the gid says which one to read. Rails' answers for the same calls.
#[test]
fn only_restricts_the_model_and_does_not_choose_it() {
    let script = r##"article = Article.create!(title: "t", body: "a body long enough")
gid = GlobalID.uri("Article", article.id)
sgid = article.signed_for_test
locate = ->(only) { GlobalID::Locator.locate(gid, only: only) }
signed = ->(only) { GlobalID::Locator.locate_signed(sgid, only: only, for: "attachable") }
[locate, signed].each_with_index do |find, i|
  raise "#{i} the class" unless find.call(Article) == article
  raise "#{i} an abstract parent" unless find.call(ApplicationRecord) == article
  raise "#{i} a list" unless find.call([Comment, Article]) == article
  raise "#{i} another class" unless find.call(Comment).nil?
  raise "#{i} a list without it" unless find.call([Comment]).nil?
end

GlobalID::Locator.use(GlobalID.app) { |g| "custom #{g.model_id}" }
raise "custom locate" unless GlobalID::Locator.locate(gid) == "custom #{article.id}"
raise "custom registry" if GlobalID::Locator.find_locator(GlobalID.app).nil?
GlobalID::Locator.locators.delete(GlobalID.app.to_s.downcase)
raise "removed locator still answers" unless GlobalID::Locator.locate(gid) == article
puts "global id only passed"
"##;
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n\n  def signed_for_test\n    to_sgid(expires_in: nil, for: ActionText::Attachable::LOCATOR_NAME).to_s\n  end\n",
        )
        .run_ruby(script);
    run.assert_passes();
    assert!(run.stdout.contains("global id only passed"), "{}", run.stdout);
}
