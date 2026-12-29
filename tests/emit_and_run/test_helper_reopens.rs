use super::emit_and_run;

/// Methods `test/test_helper.rb` defines by reopening Rails' own test
/// bases, as the Rails guides suggest ("Add more helper methods to be
/// used by all tests here"): `class ActiveSupport::TestCase` gives every
/// test case its methods, `class ActionDispatch::IntegrationTest` every
/// integration test. They were dropped with the reopen, so a test that
/// called one (auction-rails' `sign_in_as`, `capture_sql`) raised.
///
/// A model test gains the `TestCase` methods; an integration test gains
/// both, the nearer base's first, and a private helper reached only
/// through another. A second opening of the same base adds methods and
/// redefines one (the later `def` wins); a helper the app-wide `setup`
/// alone calls is copied too; a helper's optional keyword binds as a
/// keyword; a base the helper defines keeps its own definition over
/// the farther reopened one; and a module the test includes reaches the
/// reopened methods it calls, its own definitions winning; a helper only
/// a parameter's default calls is copied too, as is a constant an opening
/// of its own defines; and a module an app-defined base includes answers
/// ahead of the reopened base.
#[test]
fn methods_reopened_onto_rails_test_bases_reach_their_tests() {
    // The emit writes every test file under `test/models/`.
    reopened_app()
        .run_tests(&[
            "test/models/article_count_test.rb",
            "test/models/article_pages_test.rb",
            "test/models/article_base_test.rb",
            "test/models/local_helper_test.rb",
            "test/models/override_base_test.rb",
        ])
        .assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn methods_reopened_onto_rails_test_bases_reach_their_tests_on_spinel() {
    reopened_app().run_spin_test(INTEGRATION_TEST).assert_passes();
}

const MODEL_TEST: &str = "test/models/article_count_test.rb";
const INTEGRATION_TEST: &str = "test/integration/article_pages_test.rb";
const BASE_TEST: &str = "test/models/article_base_test.rb";

fn reopened_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "test/test_helper.rb",
            "    # Add more helper methods to be used by all tests here...\n",
            "    setup { remember_total }\n\n    def article_total\n      Article.count\n    end\n\n    def titled(title)\n      Article.where(title: title).count + 100\n    end\n\n    def remember_total\n      @remembered = Article.count\n    end\n\n    def shifted(by: 1)\n      Article.count + by\n    end\n",
        )
        .edit(
            "test/test_helper.rb",
            "  end\nend\n",
            "  end\nend\n\nclass ActionDispatch::IntegrationTest\n  def visit_article(article)\n    get article_url(article)\n    assert_response :success\n    heading_count\n  end\n\n  def article_total\n    Article.count + 1000\n  end\n\n  private\n    def heading_count\n      response.body.include?(\"<h1\") ? 1 : 0\n    end\nend\n\nclass ActiveSupport::TestCase\n  def titled(title)\n    Article.where(title: title).count\n  end\n\n  def doubled_total\n    article_total * 2\n  end\nend\n\nclass ArticleCase < ActiveSupport::TestCase\n  def article_total\n    7\n  end\nend\n",
        )
        .write(
            MODEL_TEST,
            "require \"test_helper\"\n\nclass ArticleCountTest < ActiveSupport::TestCase\n  test \"a reopened TestCase method is the test's own\" do\n    assert_equal Article.count, article_total\n    assert_equal 1, titled(articles(:one).title)\n    assert_equal Article.count * 2, doubled_total\n    assert_equal Article.count, @remembered\n    assert_equal Article.count + 1, shifted\n    assert_equal Article.count + 5, shifted(by: 5)\n  end\nend\n",
        )
        // A module every test case includes, its constant named in a
        // spliced helper's parameter default.
        .edit("test/test_helper.rb", "require \"rails/test_help\"\n", "require \"rails/test_help\"\nrequire_relative \"test_helpers/defaults_helper\"\n")
        .edit("test/test_helper.rb", "    fixtures :all\n", "    fixtures :all\n\n    include DefaultsHelper\n")
        .write(
            "test/test_helpers/defaults_helper.rb",
            "module DefaultsHelper\n  SEVEN = 7\n\n  def seven_or(value = DefaultsHelper::SEVEN)\n    value\n  end\nend\n",
        )
        .write(
            "test/test_helpers/local_helper.rb",
            "module LocalHelper\n  def wrapper\n    titled_one + 1\n  end\n\n  def article_total\n    42\n  end\nend\n",
        )
        .edit(
            "test/test_helper.rb",
            "  def doubled_total\n",
            "  def titled_one\n    1\n  end\n\n  def with_default(value = default_seven)\n    value\n  end\n\n  def default_seven\n    7\n  end\n\n  def nine(value = REOPENED_DEFAULT)\n    value\n  end\n\n  def doubled_total\n",
        )
        // An opening of a constant alone, which a reopened helper's default names.
        .edit("test/test_helper.rb", "class ArticleCase < ActiveSupport::TestCase\n", "class ActiveSupport::TestCase\n  REOPENED_DEFAULT = 9\nend\n\nclass OverrideCase < ActiveSupport::TestCase\n  include TotalOverride\n\n  def wrapper\n    doubled_total + 1\n  end\nend\n\nclass ArticleCase < ActiveSupport::TestCase\n")
        // A module an app-defined base includes, defining a name a reopened base defines too.
        .write("app/models/concerns/total_override.rb", "module TotalOverride\n  def doubled_total\n    99\n  end\nend\n")
        .write(
            "test/models/override_base_test.rb",
            "require \"test_helper\"\n\nclass OverrideBaseTest < OverrideCase\n  test \"a base's included module answers ahead of the reopened base\" do\n    assert_equal 100, wrapper\n    assert_equal 99, doubled_total\n  end\nend\n",
        )
        .write(
            "test/models/local_helper_test.rb",
            "require \"test_helper\"\nrequire_relative \"../test_helpers/local_helper\"\n\nclass LocalHelperTest < ActiveSupport::TestCase\n  include LocalHelper\n\n  test \"an included module reaches reopened methods and wins over them\" do\n    assert_equal 2, wrapper\n    assert_equal 7, with_default\n    assert_equal 7, seven_or\n    assert_equal 9, nine\n    assert_equal 3, seven_or(3)\n    assert_equal 42, article_total\n  end\nend\n",
        )
        .write(
            BASE_TEST,
            "require \"test_helper\"\n\nclass ArticleBaseTest < ArticleCase\n  test \"the helper's own base keeps its definition\" do\n    assert_equal 7, article_total\n    assert_equal 14, doubled_total\n  end\nend\n",
        )
        .write(
            INTEGRATION_TEST,
            "require \"test_helper\"\n\nclass ArticlePagesTest < ActionDispatch::IntegrationTest\n  test \"an integration test has both bases' methods, the nearer first\" do\n    assert_equal 1, visit_article(articles(:one))\n    assert_equal Article.count + 1000, article_total\n    assert_equal 1, titled(articles(:one).title)\n  end\nend\n",
        )
}

/// A nearer reopened method whose `super` reaches a farther reopened
/// base's definition chains to the farther definition via a private copy,
/// matching Ruby's superclass dispatch across reopened Rails test bases.
#[test]
fn a_super_into_a_farther_reopened_base_is_refused() {
    let app = || {
        emit_and_run::real_blog()
            .edit(
                "test/test_helper.rb",
                "    # Add more helper methods to be used by all tests here...\n",
                "    def value\n      1\n    end\n",
            )
            .edit(
                "test/test_helper.rb",
                "  end\nend\n",
                "  end\nend\n\nclass ActionDispatch::IntegrationTest\n  def value\n    super + 1\n  end\nend\n",
            )
            .write(
                INTEGRATION_TEST,
                "require \"test_helper\"\n\nclass ArticlePagesTest < ActionDispatch::IntegrationTest\n  test \"a reopened integration helper chains super into TestCase\" do\n    assert_equal 2, value\n  end\nend\n",
            )
    };
    let errors = app().check_errors();
    assert_eq!(errors.iter().filter(|e| e.contains("calls `super` into")).count(), 0, "{errors:?}");
    app().run_tests(&["test/models/article_pages_test.rb"]).assert_passes();
}

/// The refusal follows what the splice keeps: a `super` in a parameter's
/// default is refused too, while a `super` method a later opening of its
/// base redefines is never copied, so it is not.
#[test]
fn the_super_refusal_follows_the_kept_definition() {
    let app = |nearer: &str| {
        emit_and_run::real_blog()
            .edit(
                "test/test_helper.rb",
                "    # Add more helper methods to be used by all tests here...\n",
                "    def value(x = 0)\n      1\n    end\n",
            )
            .edit("test/test_helper.rb", "  end\nend\n", &format!("  end\nend\n\n{nearer}"))
            .check_errors()
    };
    let refused = |errors: &[String]| errors.iter().filter(|e| e.contains("calls `super` into")).count();
    let in_default = app("class ActionDispatch::IntegrationTest\n  def value(x = super())\n    x + 1\n  end\nend\n");
    assert_eq!(refused(&in_default), 1, "{in_default:?}");
    let redefined = app(
        "class ActionDispatch::IntegrationTest\n  def value(x = 0)\n    super + 1\n  end\nend\n\nclass ActionDispatch::IntegrationTest\n  def value(x = 0)\n    7\n  end\nend\n",
    );
    assert_eq!(refused(&redefined), 0, "{redefined:?}");
}

/// A module `test_helper.rb` defines and a reopened base includes, as turbo-rails' own tests do to call
/// `ApplicationController.render`: its methods and the names it delegates are the tests' own, and the base's `def` of a name
/// wins over the module's.
#[test]
fn a_module_a_reopened_base_includes_reaches_its_tests() {
    emit_and_run::real_blog()
        .edit(
            "test/test_helper.rb",
            "  end\nend\n",
            r##"  end
end

module RenderingHelpers
  delegate :render, to: ApplicationController

  def shouted(text)
    text.upcase
  end

  def named
    "module"
  end
end

class ActionDispatch::IntegrationTest
  include RenderingHelpers

  def named
    "base"
  end
end

module OnlyDelegates
  delegate :count, to: Article
end

class ActionCable::Channel::TestCase
  include RenderingHelpers
  include OnlyDelegates
end
"##,
        )
        .write(
            "test/integration/rendering_helpers_test.rb",
            r##"require "test_helper"

class RenderingHelpersTest < ActionDispatch::IntegrationTest
  test "the module's methods are the test's" do
    assert_equal "HI", shouted("hi")
    assert_equal "base", named
    assert_equal "plain text", render(plain: "plain text")
    assert_includes render(partial: "articles/article", locals: { article: articles(:one) }), articles(:one).title
  end
end
"##,
        )
        .write(
            "test/channels/rendering_channel_test.rb",
            r##"require "test_helper"

class RenderingChannelTest < ActionCable::Channel::TestCase
  test "a channel's test has them too" do
    assert_equal "module", named
    assert_equal "plain text", render(plain: "plain text")
    assert_equal Article.count, count
  end
end
"##,
        )
        .run_tests(&["test/models/rendering_helpers_test.rb", "test/channels/rendering_channel_test.rb"])
        .assert_passes();
}
