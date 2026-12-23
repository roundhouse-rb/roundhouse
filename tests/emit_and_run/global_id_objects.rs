//! `GlobalID` and `SignedGlobalID` over records on the emitted CRuby tree
//! (runtime/global_id_cruby.rb). The gem's own tests, which
//! tests/upstream/globalid runs, use classes that are not models.

use super::emit_and_run;

#[test]
fn records_mint_and_locate_through_global_id_objects() {
    let run = emit_and_run::real_blog().run_ruby(
        r##"one = Article.create!(title: "one", body: "a body long enough")
two = Article.create!(title: "two", body: "a body long enough")
comment = one.comments.create!(commenter: "c", body: "a comment")
missing = "gid://#{GlobalID.app}/Article/#{two.id + 100}"
locator = GlobalID::Locator

raise "mint" unless one.to_gid.to_param == one.to_gid_param && one.to_gid.to_s == GlobalID.uri("Article", one.id)
raise "model id" unless one.to_gid.model_id == one.id.to_s
raise "no key" unless (Article.new.to_gid rescue $!).is_a?(URI::GID::MissingModelIdError)
raise "find" unless one.to_gid.find == one && GlobalID.find(one.to_gid_param) == one

gids = [two.to_gid, comment.to_gid, one.to_gid_param]
raise "order" unless locator.locate_many(gids) == [two, comment, one]
raise "only" unless locator.locate_many(gids, only: Article) == [two, one]
raise "missing" unless (locator.locate_many([two.to_gid, missing]) rescue $!).is_a?(ActiveRecord::RecordNotFound)
raise "ignored" unless locator.locate_many([two.to_gid, missing], ignore_missing: true) == [two]
raise "fetch" unless locator.fetch(one.to_gid) == one
raise "fetch missing" unless (locator.fetch(missing) rescue $!).is_a?(GlobalID::Locator::RecordNotFound)

sgid = one.to_sgid(for: :share)
raise "signed" unless locator.locate_signed(sgid.to_s, for: :share) == one
raise "purpose" unless locator.locate_signed(sgid.to_s).nil? && locator.locate_signed(sgid.to_s, for: :other).nil?
raise "default purpose" unless locator.locate_signed(one.to_sgid.to_s) == one
raise "token" unless one.to_sgid(for: :share, expires_in: nil).to_s == GlobalID.signed("Article", one.id, :share)
raise "default expiry: #{sgid.expires_at.inspect}" unless (sgid.expires_at.to_i - Time.now.to_i).between?(27 * 86_400, 32 * 86_400)
expired = one.to_sgid(expires_at: Time.utc(2001)).to_s
raise "expired" unless locator.locate_signed(expired).nil?
raise "many signed" unless locator.locate_many_signed([two.to_sgid, "junk", one.to_sgid.to_s]) == [two, one]
puts "global id objects passed"
"##,
    );
    run.assert_passes();
    assert!(run.stdout.contains("global id objects passed"), "{}", run.stdout);
}
