//! Keywords a lowering takes out of their call: `ActionController::Parameters.new(account: "a")` is its Hash, and a
//! `try`'s arguments are read ahead of its `respond_to?`. Written as they stood, `account: "a"` and `x = name: "a"` do not
//! parse, and nothing reported it. The answers are Rails 8.1.4's.

use super::emit_and_run;

/// The same reads of the keywords and of the braced Hash, whose `except(:role)` and `merge(role: …)` must keep working.
const READS: &str = r#"[
      values[:role],
      values.fetch(:role),
      values.key?(:role),
      values.values_at(:role),
      values.permit(:role).to_h,
      values.except(:role).permit(:role, :name).to_h,
      values.slice(:role).permit(:role, :name).to_h,
      values.merge(role: "admin").permit(:role).to_h,
      values[:account][:plan],
      values.permit(account: [:plan]).to_h,
      values[:list].map { |item| item[:id] },
      values[:list].first[:id]
    ]"#;

const CONTROLLER: &str = r#"class MovedKeywordsController < ApplicationController
  def show
    render plain: [keywords, braced, others, tries(Greeter.new), in_order(Greeter.new), chained(Greeter.new), written(Greeter.new), copied].map(&:inspect).join("\n")
  end

  private

  def keywords
    values = ActionController::Parameters.new(role: "user", name: "n", account: { plan: "b", admin: "1" }, list: [{ id: 1 }])
    READS
  end

  def braced
    values = ActionController::Parameters.new({ role: "user", name: "n", account: { plan: "b", admin: "1" }, list: [{ id: 1 }] })
    READS
  end

  def others
    opts = { name: "o" }
    [
      ActionController::Parameters.new(**opts)[:name],
      Article.new(ActionController::Parameters.new(title: "T").permit(:title)).title
    ]
  end

  def tries(greeter)
    opts = { name: "o" }
    names = ["a", "b"]
    [
      greeter.try(:greet, name: "x".upcase, mark: "!"),
      greeter.try(:greet, **opts.merge(mark: ".")),
      greeter.try(:greet, mark: "m".upcase, **opts),
      greeter.try(:list, *names.map(&:upcase)),
      greeter.try(:list, { name: "x".upcase }),
      greeter.try(:nope, name: "x".upcase)
    ]
  end

  # Each argument is read before the next one changes it.
  def in_order(greeter)
    @count = 0
    count = 0
    names = ["a"]
    [
      greeter.try(:greet, name: @count, mark: (@count += 1)),
      greeter.try(:list, count, (count += 1)),
      greeter.try(:list, (count += 1), count),
      greeter.try(:list, *names, names.push("b").size)
    ]
  end

  def chained(greeter)
    [
      greeter.try(:named, name: " a ".strip).try(:greet, name: " b ".strip),
      greeter.try(:list, "a".upcase).try(:center, "x".size + 8, "-".strip)
    ]
  end

  # A writer and an operator take no bare keywords: `list << k: 1` does not parse.
  def written(greeter)
    opts = { name: "o" }
    list = []
    greeter.try(:opts=, name: "x".upcase)
    keywords = greeter.opts
    greeter.try(:opts=, **opts.merge(mark: "!"))
    list.try(:<<, name: "y".upcase)
    [keywords, greeter.opts, list]
  end

  # `**opts` is a new Hash, and an empty one for nil.
  def copied
    opts = { name: "o" }
    none = nil
    values = ActionController::Parameters.new(**opts)
    values[:mark] = "!"
    empty = ActionController::Parameters.new(**none)
    [values[:name], opts, empty[:name]]
  end
end
"#;

const GREETER: &str = r##"class Greeter
  attr_accessor :opts

  def greet(name:, mark: "?") = "hi #{name}#{mark}"
  def named(name:) = self
  def list(first, second = nil) = "#{first.inspect}/#{second.inspect}"
end
"##;

const TEST: &str = r#"require "test_helper"

class MovedKeywordsControllerTest < ActionDispatch::IntegrationTest
  test "answers as Rails does" do
    get "/moved_keywords"
    reads = ["user", "user", true, ["user"], { "role" => "user" }, { "name" => "n" }, { "role" => "user" }, { "role" => "admin" }, "b", { "account" => { "plan" => "b" } }, [1], 1]
    others = ["o", "T"]
    tries = ["hi X!", "hi o.", "hi oM", '"A"/"B"', '{name: "X"}/nil', nil]
    in_order = ["hi 01", "0/1", "2/2", '"a"/2']
    chained = ["hi b?", '-"A"/nil-']
    written = [{ name: "X" }, { name: "o", mark: "!" }, [{ name: "Y" }]]
    copied = ["o", { name: "o" }, nil]
    assert_equal [reads, reads, others, tries, in_order, chained, written, copied].map(&:inspect).join("\n"), response.body
  end
end
"#;

#[test]
fn keywords_moved_from_a_call_answer_as_rails_does() {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/moved_keywords\", to: \"moved_keywords#show\"\n")
        .write("app/controllers/moved_keywords_controller.rb", &CONTROLLER.replace("READS", READS))
        .write("app/models/greeter.rb", GREETER)
        .write("test/controllers/moved_keywords_controller_test.rb", TEST)
        .run_test("test/controllers/moved_keywords_controller_test.rb")
        .assert_passes();
}

/// `try` with a block is the runtime's own `Object#try`, not the lowered call: the keywords reach the method as
/// keywords, and a Hash in braces stays a Hash.
#[test]
fn a_try_with_a_block_hands_the_keywords_over() {
    emit_and_run::real_blog()
        .write(
            "app/models/caller_of_blocks.rb",
            r#"class CallerOfBlocks
  def pair(a, k: 1) = yield(a, k)
  def all(*args, **opts) = yield(args, opts)
  def hash(given) = yield(given)

  def self.answers
    it = new
    opts = { k: 5 }
    [
      it.try(:pair, 1, k: 2) { |a, k| [a, k] },
      it.try(:pair, 1) { |a, k| [a, k] },
      it.try(:pair, 1, **opts) { |a, k| [a, k] },
      it.try!(:pair, 1, k: 3) { |a, k| [a, k] },
      it.try(:all, 1, { k: 2 }) { |args, given| [args, given] },
      it.try(:hash, { k: 2 }) { |given| given },
      it.try(:hash, k: 2) { |given| given },
      it.try(:missing, k: 2) { |given| given },
      nil.try(:pair, 1, k: 2) { |a, k| [a, k] }
    ]
  end
end
"#,
        )
        .run_ruby(
            r#"
got = CallerOfBlocks.answers
want = [[1, 2], [1, 1], [1, 5], [1, 3], [[1, { k: 2 }], {}], { k: 2 }, { k: 2 }, nil, nil]
raise got.inspect unless got == want
"#,
        )
        .assert_passes();
}
