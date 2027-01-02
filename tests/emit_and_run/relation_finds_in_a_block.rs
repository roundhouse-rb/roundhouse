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
Article.create!(title: "Missing", body: "A body long enough.")
raise "a null record read through a nilable type" unless shelf.stored_null_present?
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

  # The receiver is read in place, so it has the find's effects and is
  # nilable: the nil arm is written for it whatever those effects are.
  def stored_null_present? = Article.find_by(title: "Missing").present?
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
/// reads such a record as present all the same — a record answers
/// `present?` with `true` and `blank?` with `false` by ActiveRecord's own
/// definition, and asks `nil?` for neither — and a record that is not
/// there is absent: so the nil arm stays, and the three answers are
/// Rails' three.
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
/// already use. That one asks the value's class, and then the value for an
/// `empty?` — which is why a model with an `empty?` of the app's own above
/// it is left out of the set, as the case below shows, so that for the
/// models this reaches no method of the app is called at all.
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

/// An EFFECTFUL receiver is where this file answers nothing at all: it
/// cannot be spelled twice, so the predicate on it is left as the call it
/// was, and on this family that call reaches the real method — a `blank?`
/// the model inherits included, which the app's definitions do not name
/// (they hold the class that declares it, here `ApplicationRecord`, not
/// the model). Grounding such a receiver through the runtime predicate
/// would answer `false` where Rails answers the parent's `true`, so the
/// arm for a model that answers `nil?` leaves it where it was.
#[test]
fn an_effectful_receiver_keeps_the_dispatch_it_came_with() {
    const SCRIPT: &str = r##"Article.destroy_all
raise "an inherited blank?" unless Shelf.new.made_blank? == true
raise "the receiver ran twice" unless Article.count == 1
puts "an effectful receiver asks the app"
"##;
    let run = effectful_blog().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("an effectful receiver asks the app"), "{}", run.stdout);
}

fn effectful_blog() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/application_record.rb",
            "  primary_abstract_class\n",
            "  primary_abstract_class\n\n  def blank? = true\n",
        )
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def nil? = false\n",
        )
        .write(
            "app/models/shelf.rb",
            "class Shelf\n  def made_blank? = Article.create!(title: \"Made\", body: \"A body long enough.\").blank?\nend\n",
        )
}

/// And what it keeps is the call: nothing is written for it, which is what
/// lets the app answer. The answer above is the same either way for this
/// app, since ActiveRecord's own `blank?` agrees with the shared
/// predicate — the emitted text is where the two part.
#[test]
fn an_effectful_receiver_is_left_as_the_call_it_was() {
    let (emitted, _errors) = effectful_blog().emit(roundhouse::project::BuildTarget::Ruby);
    let shelf = std::fs::read_to_string(emitted.join("app/models/shelf.rb")).unwrap();
    assert!(shelf.contains(".blank?"), "the call should still be the app's:\n{shelf}");
    assert!(!shelf.contains("ActiveSupport."), "{shelf}");
}

/// A null object usually declares the PREDICATE beside its `nil?`
/// (`def blank? = nil?`), and that one Rails does answer with: a record's
/// `blank?` is `false` and its `present?` is `true` by ActiveRecord's own
/// definition, and a `blank?` the app declares below it overrides that one
/// — while `present?`, which the app did not declare, stays ActiveRecord's
/// `true`. So the two answers come apart, and the grounding has to ask
/// about the predicate it is lowering: `blank?` here is the app's, so the
/// call is left for Ruby to dispatch, and `present?` is grounded, because
/// nothing of the app's answers it.
#[test]
fn a_parent_that_answers_the_predicate_too_keeps_its_answer() {
    const SCRIPT: &str = r##"article = Article.create!(title: "First", body: "A body long enough.")
shelf = Shelf.new(article.id)
raise "a record that is there" if shelf.live_blank? || !shelf.live_present?
raise "the app's own blank?" unless shelf.gone_blank?
raise "ActiveRecord's own present?" unless shelf.gone_present?
puts "a parent's own blank? answers"
"##;
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/application_record.rb",
            "  primary_abstract_class\n",
            "  primary_abstract_class\n\n  def nil? = @gone == true\n\n  def blank? = nil?\n\n  def gone! = @gone = true\n",
        )
        .write(
            "app/models/shelf.rb",
            r##"class Shelf
  def initialize(id) = @id = id

  def one = Article.find(@id)
  def live_blank? = one.blank?
  def live_present? = one.present?

  def gone_blank?
    article = Article.find(@id)
    article.gone!
    article.blank?
  end

  def gone_present?
    article = Article.find(@id)
    article.gone!
    article.present?
  end
end
"##,
        )
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("a parent's own blank? answers"), "{}", run.stdout);
}

/// An `empty?` the app declares above the model is NOT the app answering
/// the predicate: a record's `blank?` is ActiveRecord's `false` whatever
/// `empty?` says, because `ActiveRecord::Core` declares it and a record
/// never reaches `Object#blank?`. So a record that calls itself empty is
/// still present and not blank, and the shared predicate answers that
/// itself — its record arm asks whether the value is a record before it
/// asks for an `empty?`.
#[test]
fn an_empty_of_the_apps_own_above_the_model_is_not_the_records_answer() {
    const SCRIPT: &str = r##"article = Article.create!(title: "First", body: "A body long enough.")
shelf = Shelf.new(article.id)
raise "an empty? of the app's own" if shelf.nothing_blank? || !shelf.nothing_present?
puts "an inherited empty? is the app's answer"
"##;
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/application_record.rb",
            "  primary_abstract_class\n",
            "  primary_abstract_class\n\n  def nil? = @gone == true\n\n  def empty? = @nothing == true\n\n  def nothing! = @nothing = true\n",
        )
        .write(
            "app/models/shelf.rb",
            r##"class Shelf
  def initialize(id) = @id = id

  def nothing_blank?
    article = Article.find(@id)
    article.nothing!
    article.blank?
  end

  def nothing_present?
    article = Article.find(@id)
    article.nothing!
    article.present?
  end
end
"##,
        )
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("an inherited empty? is the app's answer"), "{}", run.stdout);
}

/// The same parent, with the two methods answering APART: `nil?` reads one
/// flag and `blank?` another. A record that calls itself nil is not blank
/// here, so reading the `nil?` would answer the opposite of the app, and
/// grounding through the shared predicate would answer ActiveRecord's
/// `false` where the app says `true`. Only the call itself answers both,
/// so that is what is left standing. `present?` still is not the app's, so
/// it is ActiveRecord's, which the shared predicate also answers.
#[test]
fn a_parent_whose_predicates_answer_apart_is_dispatched_to() {
    const SCRIPT: &str = r##"article = Article.create!(title: "First", body: "A body long enough.")
shelf = Shelf.new(article.id)
raise "a record that is there" if shelf.live_blank? || !shelf.live_present?
raise "a nil? of the app's own is not its blank?" if shelf.gone_blank?
raise "ActiveRecord's own present?" unless shelf.gone_present?
raise "the app's own blank?" unless shelf.hidden_blank?
puts "a parent's blank? answers apart from its nil?"
"##;
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/application_record.rb",
            "  primary_abstract_class\n",
            "  primary_abstract_class\n\n  def nil? = @gone == true\n\n  def blank? = @hidden == true\n\n  def gone! = @gone = true\n\n  def hide! = @hidden = true\n",
        )
        .write(
            "app/models/shelf.rb",
            r##"class Shelf
  def initialize(id) = @id = id

  def one = Article.find(@id)
  def live_blank? = one.blank?
  def live_present? = one.present?

  def gone_blank?
    article = Article.find(@id)
    article.gone!
    article.blank?
  end

  def gone_present?
    article = Article.find(@id)
    article.gone!
    article.present?
  end

  def hidden_blank?
    article = Article.find(@id)
    article.hide!
    article.blank?
  end
end
"##,
        )
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("a parent's blank? answers apart from its nil?"), "{}", run.stdout);
}

const ASSIGNING_SHELF: &str = r##"class Shelf
  def initialize(id) = @id = id

  def pick
    article = Article.find(@id)
    (@selected = article).present?
  end

  def selected = @selected
end
"##;

const ASSIGNING_SCRIPT: &str = r##"article = Article.create!(title: "First", body: "A body long enough.")
shelf = Shelf.new(article.id)
raise "the predicate" unless shelf.pick == true
raise "the write" unless shelf.selected&.id == article.id
puts "the assignment survives the predicate"
"##;

fn assigning_blog(parent: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("app/models/application_record.rb", "  primary_abstract_class\n", parent)
        .write("app/models/shelf.rb", ASSIGNING_SHELF)
}

/// An assignment in the receiver position is a WRITE, and the folds drop
/// the receiver they answer over: `(@selected = article).present?` became a
/// bare `true` and `@selected` was never written, with nothing reported.
/// The handle an assignment receiver gets stands in for re-reading it, so
/// it is no answer here; the assignment stays the receiver and the shared
/// predicate takes it as an argument, which reads it once and keeps the
/// write.
#[test]
fn an_assignment_receiver_of_a_null_objects_record_keeps_its_write() {
    let run = assigning_blog(PARENT_NIL).run_ruby(ASSIGNING_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("the assignment survives the predicate"), "{}", run.stdout);
}

/// And with no `nil?` of the app's own anywhere — the plain app, where
/// every line of the arm above is inert — the same thing happened, because
/// the fold is this file's own and older than any of it.
#[test]
fn an_assignment_receiver_keeps_its_write_in_a_plain_app() {
    let run = assigning_blog("  primary_abstract_class\n").run_ruby(ASSIGNING_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("the assignment survives the predicate"), "{}", run.stdout);
}

/// The same `empty?` beside a `nil?`, which is the shape that shows what
/// the two answers are worth: the record is a null object AND calls itself
/// empty. Rails answers neither question — `blank?` is ActiveRecord's
/// `false` — so a nil test of the app's own `nil?` answers the opposite,
/// and an `empty?` the app declares answers the opposite the other way.
/// Only a route that knows the value is a record answers with Rails.
#[test]
fn a_parent_that_answers_nil_and_empty_is_not_read_through_either() {
    const SCRIPT: &str = r##"article = Article.create!(title: "First", body: "A body long enough.")
shelf = Shelf.new(article.id)
raise "a record that calls itself nil is still a record" if shelf.gone_blank?
raise "ActiveRecord's own present?" unless shelf.gone_present?
puts "a null object's record is present"
"##;
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/application_record.rb",
            "  primary_abstract_class\n",
            "  primary_abstract_class\n\n  def nil? = @gone == true\n\n  def empty? = false\n\n  def gone! = @gone = true\n",
        )
        .write(
            "app/models/shelf.rb",
            r##"class Shelf
  def initialize(id) = @id = id

  def gone_blank?
    article = Article.find_by(id: @id)
    article.gone!
    article.blank?
  end

  def gone_present?
    article = Article.find_by(id: @id)
    article.gone!
    article.present?
  end
end
"##,
        )
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("a null object's record is present"), "{}", run.stdout);
}

/// The write is kept by handing the assignment to the shared predicate,
/// which only works where an assignment is an expression that carries the
/// value it writes. Rust answers `()` for one, so
/// `ActiveSupport::present_pred(self.selected = self.found)` would not
/// compile; there the fold stands, as it did before, and the write it
/// drops is reported instead. The controller is the position that proves
/// it: a plain library class is not emitted to this target at all.
#[test]
fn an_assignment_receiver_is_not_handed_to_the_predicate_in_rust() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/controllers/articles_controller.rb",
            "class ArticlesController < ApplicationController\n",
            "class ArticlesController < ApplicationController\n  def picked\n    @found = Article.find(params.expect(:id))\n    render plain: (@selected = @found).present?.to_s\n  end\n\n",
        )
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"picked/:id\", to: \"articles#picked\"\n",
        )
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let controller =
        std::fs::read_to_string(emitted.join("src/controllers/articles_controller.rs")).unwrap();
    assert!(
        !controller.contains("present_pred(self.selected"),
        "an assignment is not an expression that carries its value here:\n{controller}"
    );
    assert!(controller.contains("fn picked"), "{controller}");
}

/// The assignment receiver again, under an `empty?` of the app's own: the
/// write is kept by handing the assignment to the shared predicate, so
/// that predicate has to answer what ActiveRecord answers, or the write
/// would be bought with a wrong answer.
#[test]
fn an_assignment_receiver_under_an_inherited_empty_still_answers_the_record() {
    let run = assigning_blog("  primary_abstract_class\n\n  def empty? = true\n").run_ruby(ASSIGNING_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("the assignment survives the predicate"), "{}", run.stdout);
}

/// An EFFECTFUL receiver of such a record, where the app answers the
/// predicate nowhere above the model, is still left as the call it was:
/// it cannot be re-read, and the arm that grounds a null object's record
/// asks for a receiver that can be. Rails and the shared predicate agree
/// here — the emitted text is where the two part, and this is main's
/// answer, kept.
#[test]
fn an_effectful_receiver_of_a_nil_only_model_is_left_as_the_call_it_was() {
    let (emitted, _errors) = emit_and_run::real_blog()
        .edit("app/models/application_record.rb", "  primary_abstract_class\n", PARENT_NIL)
        .write(
            "app/models/shelf.rb",
            "class Shelf\n  def made_blank? = Article.create!(title: \"Made\", body: \"A body long enough.\").blank?\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    let shelf = std::fs::read_to_string(emitted.join("app/models/shelf.rb")).unwrap();
    assert!(shelf.contains(".blank?"), "the call should still be the app's:\n{shelf}");
    assert!(!shelf.contains("ActiveSupport."), "{shelf}");
}

/// The MODEL's own `empty?`, which is the half of this the app declares
/// for itself rather than above itself. `ActiveRecord::Core` declares
/// both predicates, so Rails answers from there and never asks a record's
/// `empty?`: a record that says it is empty is still `blank? == false`
/// and `present? == true`, measured on 8.1.4. Reading that `empty?` as
/// the record's blankness is what `own_empty` did, so `article.blank?`
/// answered true for a record that is there, and `find_by`'s nilable one
/// answered `article.nil? || article.empty?`. A record is not a container
/// whatever it answers; only a `blank?` or `present?` it declares is
/// dispatched to.
#[test]
fn a_models_own_empty_is_not_the_records_answer() {
    const SCRIPT: &str = r##"article = Article.create!(title: "First", body: "A body long enough.")
shelf = Shelf.new(article.id)
raise "an empty? of the model's own" if shelf.own_blank? || !shelf.own_present?
raise "a nilable record read through empty?" if shelf.maybe_blank?
raise "the model still answers empty? itself" unless Article.find(article.id).empty?
puts "a model's own empty? is not the record's answer"
"##;
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def empty? = true\n\n",
        )
        .write(
            "app/models/shelf.rb",
            r##"class Shelf
  def initialize(id) = @id = id

  def own_blank?
    article = Article.find(@id)
    article.blank?
  end

  def own_present?
    article = Article.find(@id)
    article.present?
  end

  def maybe_blank?
    article = Article.find_by(id: @id)
    article.blank?
  end
end
"##,
        )
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(
        run.stdout.contains("a model's own empty? is not the record's answer"),
        "{}",
        run.stdout
    );
}
