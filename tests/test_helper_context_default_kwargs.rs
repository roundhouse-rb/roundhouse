//! Test helpers whose keyword parameter carries a Hash-typed default
//! (context-bound like `headers: @headers`, or context-free like `headers: {}`)
//! must not have call-site keyword arguments rewritten into a positional Hash
//! literal by `normalize_trailing_kwargs`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn test_helper_hash_keyword_defaults_preserve_keyword_dispatch() {
    emit_and_run::real_blog()
        .write(
            "test/models/helper_hash_kwargs_test.rb",
            r#"require "test_helper"

class HelperHashKwargsTest < ActiveSupport::TestCase
  setup do
    @headers = { "Authorization" => "Bearer tok" }
  end

  def prepare(name, headers: @headers)
    [name, headers["Authorization"]]
  end

  def upload(name, headers: @headers)
    prepare(name, headers: headers)
  end

  def prepare_literal(name, headers: {})
    [name, headers["Authorization"]]
  end

  test "context-bound and literal Hash keyword defaults work when forwarded" do
    assert_equal ["a.png", "Bearer tok"], upload("a.png")
    assert_equal ["b.png", "Bearer alt"], upload("b.png", headers: { "Authorization" => "Bearer alt" })
    assert_equal ["c.png", "Bearer tok"], prepare_literal("c.png", headers: @headers)
  end
end
"#,
        )
        .run_test("test/models/helper_hash_kwargs_test.rb")
        .assert_passes();
}
