//! `Rack::Builder` in a middleware's `#call` (#2900): the straight `use` / `run` / `call` is the constructor chain it
//! builds. `tests/support/rack_builder_app.rs` holds the app and rack's answers, `tests/spinel_toolchain/rack_builder.rs`
//! its Spinel run.

use roundhouse::build_target::BuildTarget;

use super::rack_builder_app::{CASES, app};

#[test]
fn a_middleware_stacks_its_own_with_rack_builder() {
    let mut script = String::from(
        r##"
def check(path, tags, log)
  env = { "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "REMOTE_ADDR" => "127.0.0.1",
          "HTTP_HOST" => "localhost", "rack.input" => StringIO.new("") }
  status, headers, _body = Main.run_rack(env)
  got = [status, headers["x-tags"], headers["x-log"]]
  raise "#{path}: got #{got.inspect}" unless got == [200, tags, log]
end
"##,
    );
    for (path, tags, log) in CASES {
        script.push_str(&format!("check({path:?}, {tags:?}, {log:?})\n"));
    }
    script.push_str("puts \"rack builder passed\"\n");
    let run = app().run_ruby(&script);
    run.assert_passes();
    assert!(run.stdout.contains("rack builder passed"), "{}", run.stdout);
}

#[test]
fn the_spinel_tree_builds_the_chain() {
    let (tree, errors) = app().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let stack = std::fs::read_to_string(tree.join("app/models/gadget_stack.rb")).expect("gadget_stack.rb");
    assert!(stack.contains("GadgetStack::Tag.new(GadgetStack::Tag.new(app, \"b\")).call(env)"), "{stack}");
}

/// Any other use of the builder keeps the constant, which is refused.
#[test]
fn a_builder_used_otherwise_stays_refused() {
    for body in [
        "    b.use(Tag) if env[\"X\"]\n    b.run(@app)\n    b.call(env)\n",
        "    b.use(*[Tag])\n    b.run(@app)\n    b.call(env)\n",
        "    b.use(Tag)\n    b.call(env)\n",
        "    b.use(Tag)\n    b.run(@app)\n    b.call(env)\n    b.call(env)\n",
        "    b.use(Tag)\n    b.run(@app)\n    [1, 2].map { b.call(env) }.last\n",
        "    b.map(\"/x\") { run @app }\n    b.run(@app)\n    b.call(env)\n",
    ] {
        let (_, errors) = app()
            .write("lib/odd_stack.rb", &format!("class OddStack\n  class Tag\n    def initialize(app)\n      @app = app\n    end\n  end\n\n  def call(env)\n    b = Rack::Builder.new\n{body}  end\nend\n"))
            .emit(BuildTarget::Spinel);
        assert!(errors.iter().any(|e| e.contains("Rack::Builder")), "{body}: {errors:#?}");
    }
}
