//! The app `tests/emit_and_run/rack_builder.rs` and its Spinel twin share: a middleware that stacks its own inner
//! middlewares with `Rack::Builder` on each request (#2900).

use super::emit_and_run;

const MIDDLEWARE: &str = r##"class GadgetStack
  LOG = []

  class Tag
    def initialize(app, name = "none")
      LOG << "new #{name}"
      @app = app
      @name = name
    end

    def call(env)
      status, headers, body = @app.call(env)
      [status, headers.merge("x-tags" => "#{headers["x-tags"]}#{@name};"), body]
    end
  end

  attr_reader :app

  def initialize(app)
    @app = app
  end

  def call(env)
    LOG.clear
    path = env["PATH_INFO"]
    status, headers, body =
      if path == "/articles"
        stacked(env)
      elsif path == "/articles/new"
        ordered(env)
      elsif path == "/articles.json"
        reread(env)
      else
        built(env)
      end
    [status, headers.merge("x-log" => LOG.join(",")), body]
  end

  def stacked(env)
    builder = Rack::Builder.new
    builder.use(Tag)
    builder.use(Tag, "b")
    builder.run(app)
    builder.call(env)
  end

  # Each argument is read where it is written, before a class is built.
  def ordered(env)
    stack = ::Rack::Builder.new
    stack.run inner
    stack.use Tag, note("a")
    stack.use Tag, note("b")
    return stack.call(env)
  end

  # `renamed` writes the variable the `use` above it read.
  def reread(env)
    @label = "old"
    stack = Rack::Builder.new
    stack.use Tag, @label
    stack.run renamed
    stack.call(env)
  end

  def renamed
    @label = "new"
    @app
  end

  def built(env)
    stack = Rack::Builder.new
    stack.use Tag, "t"
    stack.run @app
    to_run = stack.to_app
    to_run.call(env)
  end

  def inner
    LOG << "app"
    @app
  end

  def note(value)
    LOG << "arg #{value}"
    value
  end
end
"##;

/// Path, `x-tags` and `x-log`, as rack 3.2's `Rack::Builder` gives them.
pub const CASES: &[(&str, &str, &str)] = &[
    ("/articles", "b;none;", "new b,new none"),
    ("/articles/new", "b;a;", "app,arg a,arg b,new b,new a"),
    ("/articles.json", "old;", "new old"),
    ("/", "t;", "new t"),
];

pub fn app() -> emit_and_run::Overlay {
    const AUTOLOAD: &str = "    config.autoload_lib(ignore: %w[assets tasks])\n";
    emit_and_run::real_blog()
        .write("lib/gadget_stack.rb", MIDDLEWARE)
        .edit("config/application.rb", AUTOLOAD, &format!("{AUTOLOAD}    config.middleware.use GadgetStack\n"))
}
