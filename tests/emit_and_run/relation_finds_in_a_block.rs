//! `relation.find { … }` is Enumerable's and answers nil when no record
//! matches, unlike `find(id)`. It is typed as the latter, and
//! `long_one.present?` was folded to true. And a parameter that one typed
//! caller fills with nil, or with a record, is not that for the callers the
//! analyzer cannot type: its `present?` was folded to false, or to true,
//! for all of them. A null object, whose `nil?` says true, is present, as
//! is a record of a model that answers `nil?` itself.
//! The script runs unchanged in the generated blog on Rails 8.1
//! (`bin/rails runner`).

use super::emit_and_run;

const SHELF: &str = r##"class Shelf
  def initialize(articles) = @articles = articles

  def long_one = Article.where(id: @articles).find { |article| article.body.length > 5000 }
  def first_titled = Article.where(id: @articles).order(:id).find { it.title == "Second" }
  def long_or(fallback) = Article.where(id: @articles).find(fallback) { |article| article.body.length > 5000 }
  def anything_long? = long_one.present? || long_or(nil).present?
  def anything_titled? = first_titled.present?
  def none_long? = long_one.blank?
end
"##;

const GREETER: &str = r##"class Greeter
  def hello(name)
    return "hello, whoever you are" unless name.present?
    "hello, #{name}"
  end

  def to_anyone = hello(nil)
  def to(name) = hello(name)

  def about(article) = article.present? ? "about #{article.title}" : "about nothing"
  def about_first = about(Article.order(:id).first!)
  def about_any(article) = about(article)

  def known?(reader) = reader.present?
  def guest_known? = known?(Guest.new)
end

class Nobody
  def nil? = true
end
class Guest < Nobody
end
"##;

const SCRIPT: &str = r##"Article.destroy_all
first = Article.create!(title: "First", body: "A body long enough.")
second = Article.create!(title: "Second", body: "A body long enough.")
shelf = Shelf.new([first.id, second.id])
raise "found what is not there" unless shelf.long_one.nil? && shelf.long_or(nil).nil?
raise "present? of nothing found" if shelf.anything_long? || !shelf.none_long?
raise "did not find" unless shelf.first_titled.id == second.id && shelf.anything_titled?
greeter = Greeter.new
raise "no name" unless greeter.to_anyone == "hello, whoever you are" && greeter.to(nil) == greeter.to_anyone
raise "a name" unless greeter.to("Ann") == "hello, Ann"
raise "a record" unless greeter.about_first == "about First" && greeter.about_any(second) == "about Second"
raise "a null object" unless greeter.guest_known?
raise "no record" unless greeter.about_any(nil) == "about nothing"
puts "found in a block"
"##;

#[test]
fn a_find_with_a_block_answers_nil_when_nothing_matches() {
    let run = emit_and_run::real_blog()
        .write("app/models/shelf.rb", SHELF)
        .write("app/models/greeter.rb", GREETER)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("found in a block"), "{}", run.stdout);
}

/// In Rust a parameter is declared as the record, which has no `is_none`:
/// there `present?` stays what the type says, in the app's tests too.
#[test]
fn a_typed_parameter_is_not_asked_for_nil_in_rust() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "test/models/article_test.rb",
            "class ArticleTest < ActiveSupport::TestCase\n",
            "class ArticleTest < ActiveSupport::TestCase\n  test \"all there\" do\n    Article.all.each { |article| assert article.present? }\n  end\n\n",
        )
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = std::fs::read_to_string(emitted.join("src/tests/article.rs")).unwrap();
    assert!(test.contains("fn test_all_there") && !test.contains("article.is_none()"), "{test}");
}

/// A model that answers `nil?` itself stands in for "no record", and
/// Rails' `blank?` never asks it: such a record is present. A record the
/// app did not find is absent all the same, which is what the script alone
/// cannot show: a predicate in it is not lowered, so the `Shelf` asks them
/// from a body that is.
#[test]
fn a_model_that_answers_nil_itself_is_present() {
    const SCRIPT: &str = r##"raise "a null record" unless Article.missing.present? && !Article.missing.blank? && Article.missing.presence
raise "a record" unless Article.create!(title: "First", body: "A body long enough.").present?
shelf = Shelf.new
raise "a lowered null record" unless shelf.null_present? && !shelf.null_blank? && shelf.null_presence
raise "nothing found" if shelf.nothing_present? || !shelf.nothing_blank?
puts "a null record is present"
"##;
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def self.missing = new(title: \"Missing\")\n  def nil? = title == \"Missing\"\n",
        )
        .write(
            "app/models/shelf.rb",
            r##"class Shelf
  def null_one = Article.missing
  def null_present? = null_one.present?
  def null_blank? = null_one.blank?
  def null_presence = null_one.presence

  def nothing = Article.all.find { |article| article.title == "Nowhere" }
  def nothing_present? = nothing.present?
  def nothing_blank? = nothing.blank?
end
"##,
        )
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("a null record is present"), "{}", run.stdout);
}

/// The `nil?` of a concern is the including model's too, and it sits in a
/// class of its own: a record found in a block is still present, a record
/// read through a nilable type (`find_by`) with it, and one the block did
/// not find is still absent.
#[test]
fn a_concerns_nil_leaves_a_record_present() {
    const SCRIPT: &str = r##"Article.create!(title: "Missing", body: "A body long enough.")
raise "a null record" unless Shelf.new.present_answer && !Shelf.new.blank_answer
raise "a null record read as nilable" unless Shelf.new.by_title_present?
raise "nothing found" if Shelf.new.nowhere_present? || !Shelf.new.nowhere_blank?
puts "a concern's null record is present"
"##;
    let run = emit_and_run::real_blog()
        .write(
            "app/models/concerns/nullable.rb",
            "module Nullable\n  extend ActiveSupport::Concern\n\n  def nil? = title == \"Missing\"\nend\n",
        )
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  include Nullable\n",
        )
        .write(
            "app/models/shelf.rb",
            "class Shelf\n  def missing = Article.all.find { |a| a.title == \"Missing\" }\n  def present_answer = missing.present?\n  def blank_answer = missing.blank?\n\n  def by_title = Article.find_by(title: \"Missing\")\n  def by_title_present? = by_title.present?\n\n  def nowhere = Article.all.find { |a| a.title == \"Nowhere\" }\n  def nowhere_present? = nowhere.present?\n  def nowhere_blank? = nowhere.blank?\nend\n",
        )
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("a concern's null record is present"), "{}", run.stdout);
}

/// The `nil?` an abstract parent of the app declares answers for its
/// models too, since Ruby resolves the call through the ancestors. Rails
/// reads such a record as present all the same (`blank?` asks `!self`,
/// never `nil?`), and a record that is not there is absent: so the nil arm
/// stays, asked by identity, and the three answers are Rails' three.
#[test]
fn a_parents_nil_leaves_a_record_present() {
    const SCRIPT: &str = r##"article = Article.create!(title: "First", body: "A body long enough.")
shelf = Shelf.new(article.id)
raise "a record" unless shelf.present_answer && !shelf.blank_answer
raise "a null record" unless shelf.gone_present? && !shelf.gone_blank?
raise "nothing found" if shelf.missing_present? || !shelf.missing_blank?
puts "a parent's null record is present"
"##;
    let run = emit_and_run::real_blog()
        .edit("app/models/application_record.rb", "  primary_abstract_class\n", PARENT_NIL)
        .write("app/models/shelf.rb", PARENT_SHELF)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("a parent's null record is present"), "{}", run.stdout);
}

const PARENT_NIL: &str =
    "  primary_abstract_class\n\n  def nil? = @gone == true\n\n  def gone! = @gone = true\n";

const PARENT_SHELF: &str = r##"class Shelf
  def initialize(id) = @id = id

  def one = Article.find(@id)
  def present_answer = one.present?
  def blank_answer = one.blank?

  def gone_present?
    article = Article.find(@id)
    article.gone!
    article.present?
  end

  def gone_blank?
    article = Article.find(@id)
    article.gone!
    article.blank?
  end

  def missing = Article.where(id: @id).find { |article| article.title == "Missing" }
  def missing_present? = missing.present?
  def missing_blank? = missing.blank?
end
"##;

/// The app is asked nothing. A model that answers `nil?` can declare an
/// `equal?` or an `is_a?` as readily, so the predicate on its records is
/// grounded through the shared runtime one, which the untyped receivers
/// already use and which asks the value's class, not the value: Rails'
/// `blank?` is `respond_to?(:empty?) ? !!empty? : false` and reaches
/// neither method.
#[test]
fn a_null_objects_record_is_grounded_through_the_runtime_predicate() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit("app/models/application_record.rb", "  primary_abstract_class\n", PARENT_NIL)
        .write("app/models/shelf.rb", PARENT_SHELF)
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:?}");
    let shelf = std::fs::read_to_string(emitted.join("app/models/shelf.rb")).unwrap();
    assert!(shelf.contains("ActiveSupport.present?("), "the predicate should be the runtime's:\n{shelf}");
    assert!(shelf.contains("ActiveSupport.blank?("), "{shelf}");
    assert!(!shelf.contains(".nil?"), "the app's own nil? must not be asked:\n{shelf}");
    assert!(!shelf.contains(".equal?("), "{shelf}");
}
