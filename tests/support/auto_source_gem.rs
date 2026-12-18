//! An installed plain-Ruby gem the compiler neither models nor ports,
//! shared by the Ruby lane and the Spinel lane: the Spinel tree compiles
//! its source with the app, along with the gem it declares and names,
//! while the ruby family keeps loading the real gem. The Spinel tree
//! carries only the part the app reaches.

use super::emit_and_run;

const GEMS: &str = "vendor/bundle/ruby/3.4.0/gems";

pub fn overlay() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "Gemfile.lock",
            "    debug (1.11.1)\n",
            "    exclaim (0.1)\n    greetings (1.0)\n      exclaim\n    debug (1.11.1)\n",
        )
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  greetings\n")
        .write(".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n")
        .write(&format!("{GEMS}/greetings-1.0/lib/greetings.rb"), "require \"exclaim\"\nrequire \"greetings/formatter\"\nrequire \"greetings/bindings\"\nrequire \"greetings/card\"\n")
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/formatter.rb"),
            "module Greetings\n  class Formatter\n    def self.shout(text)\n      Exclaim.mark(text.upcase)\n    end\n\n    def self.bound(values)\n      Bindings.new(values)\n    end\n  end\nend\n",
        )
        // Per-object methods, as parslet's `Context` defines them: spinel refuses the shape, and
        // only `Formatter.bound`, which the app never calls, reaches it.
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/bindings.rb"),
            "module Greetings\n  class Bindings\n    def initialize(values)\n      values.each do |key, value|\n        singleton_class.send(:define_method, key) { value }\n      end\n    end\n  end\nend\n",
        )
        // Option writers reached only by a name built at run time, as svg-graph's
        // `init_with` reaches `TimeSeries#min_x_value=`.
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/card.rb"),
            "module Greetings\n  class Panel\n    attr_accessor :width\n\n    def initialize(options)\n      options.each { |key, value| send(key.to_s + \"=\", value) }\n    end\n  end\n\n  class Card < Panel\n    protected\n\n    def width=(value)\n      @width = value.to_i * 2\n    end\n  end\nend\n",
        )
        .write(
            &format!("{GEMS}/exclaim-0.1/lib/exclaim.rb"),
            "module Exclaim\n  def self.mark(text)\n    text + \"!\"\n  end\nend\n",
        )
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def shouted_title\n    Greetings::Formatter.shout(title)\n  end\n\n  def card_width\n    Greetings::Card.new({ width: \"7\" }).width\n  end\n\n",
        )
}

pub const ASSERTIONS: &str = r#"got = Article.new(title: "hello", body: "a body that is long enough").shouted_title
raise "got #{got.inspect}" unless got == "HELLO!"
width = Article.new(title: "hello", body: "a body that is long enough").card_width
raise "width #{width.inspect}" unless width == 14
puts "auto source gem OK"
"#;

/// message_bus's `Codec::Base`: a gem method raises a bare constant the gem
/// defines only in another class (`Backends::Base::MustImplement`). From
/// `Codec::Base`, Ruby looks in `Codec::Base`, `Codec`, `Greetings`, Object
/// and the class's ancestors, finds none, and raises NameError, which the
/// emitted program does too. A nested constant no gem defines, read under
/// `defined?` (redis's `::RedisClient::Cluster::InitialSetupError` without
/// redis-clustering), is absent the same way.
pub fn misnamed_overlay() -> emit_and_run::Overlay {
    overlay()
        .edit(
            &format!("{GEMS}/greetings-1.0/lib/greetings.rb"),
            "require \"greetings/card\"\n",
            "require \"greetings/card\"\nrequire \"greetings/backends\"\nrequire \"greetings/codec\"\n",
        )
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/backends.rb"),
            "module Greetings\n  module Backends\n    class Base\n      MustImplement = Class.new(StandardError)\n\n      def deliver\n        raise MustImplement\n      end\n    end\n  end\nend\n",
        )
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/codec.rb"),
            "module Greetings\n  module Codec\n    class Base\n      def encode(text)\n        raise MustImplement\n      end\n    end\n\n    class Plain < Base\n      def encode(text)\n        text.to_s\n      end\n\n      def self.cluster_error?(error)\n        defined?(::Greetings::Cluster::SetupError) && error.is_a?(::Greetings::Cluster::SetupError)\n      end\n    end\n  end\nend\n",
        )
        .edit(
            "app/models/article.rb",
            "  def shouted_title\n",
            "  def encoded_title\n    Greetings::Codec::Plain.new.encode(title)\n  end\n\n  def abstract_encode\n    Greetings::Codec::Base.new.encode(title)\n  rescue NameError => e\n    e.message\n  end\n\n  def cluster_error\n    Greetings::Codec::Plain.cluster_error?(StandardError.new)\n  end\n\n  def abstract_deliver\n    Greetings::Backends::Base.new.deliver\n  rescue StandardError => e\n    e.class.name\n  end\n\n  def shouted_title\n",
        )
}

pub const MISNAMED_ASSERTIONS: &str = r#"a = Article.new(title: "hello", body: "a body that is long enough")
got = [a.encoded_title, a.abstract_encode, a.abstract_deliver, a.cluster_error]
raise got.inspect unless got == ["hello", "uninitialized constant Greetings::Codec::Base::MustImplement", "Greetings::Backends::Base::MustImplement", nil]
puts "misnamed gem constant OK"
"#;

/// A gem's read of `Rules::Check`, a root its class's chain and ancestors do not hold, when the only `Rules` is the
/// last segment of an app module elsewhere (`Widgets::Rules`): Ruby does not look there, so it is the NameError Ruby
/// raises, `uninitialized constant Greetings::Codec::Base::Rules`, not an unsupported constant. simple_form's
/// `SimpleForm::Helpers::Validators` made phony's `Validators::NDC` read this way.
pub fn nested_leaf_overlay() -> emit_and_run::Overlay {
    misnamed_overlay()
        .write("app/models/widgets.rb", "module Widgets\n  module Rules\n    LIMIT = 1\n  end\nend\n")
        .edit(
            &format!("{GEMS}/greetings-1.0/lib/greetings/codec.rb"),
            "      def encode(text)\n        raise MustImplement\n      end\n",
            "      def encode(text)\n        raise MustImplement\n      end\n\n      def check\n        Rules::Check.new\n      end\n",
        )
        .edit(
            "app/models/article.rb",
            "  def shouted_title\n",
            "  def checked\n    Greetings::Codec::Base.new.check\n  rescue NameError => e\n    e.message\n  end\n\n  def widget_limit\n    Widgets::Rules::LIMIT\n  end\n\n  def shouted_title\n",
        )
}

pub const NESTED_LEAF_ASSERTIONS: &str = r#"a = Article.new(title: "hello", body: "a body that is long enough")
got = [a.checked, a.widget_limit]
raise got.inspect unless got == ["uninitialized constant Greetings::Codec::Base::Rules", 1]
puts "nested leaf constant OK"
"#;

/// message_bus's `MessageBus::BACKENDS = {}` and redis-client's
/// `CommandError::ERRORS = { … }` in `class RedisClient`: a constant a gem
/// assigns into another class, at a file's top level and in a class body.
/// Ruby defines it on that class.
pub fn top_level_constant_overlay() -> emit_and_run::Overlay {
    misnamed_overlay()
        .write(&format!("{GEMS}/greetings-1.0/lib/greetings/registry.rb"), "module Greetings; end\nGreetings::REGISTRY = { plain: \"Plain\" }\n\nmodule Greetings\n  class Registry\n    def self.lookup(name)\n      Greetings::REGISTRY[name]\n    end\n\n    def self.kind(code)\n      Codes::KINDS.fetch(code, Unknown).name\n    end\n  end\n\n  class Codes\n  end\n\n  Unknown = Class.new(StandardError)\n  Missing = Class.new(StandardError)\n\n  Codes::KINDS = {\n    \"MISSING\" => Missing,\n  }.freeze\nend\n")
        .edit(&format!("{GEMS}/greetings-1.0/lib/greetings.rb"), "require \"greetings/codec\"\n", "require \"greetings/codec\"\nrequire \"greetings/registry\"\n")
        .edit("app/models/article.rb", "  def shouted_title\n", "  def registered\n    [Greetings::Registry.lookup(:plain), Greetings::Registry.kind(\"MISSING\"), Greetings::Registry.kind(\"OTHER\")]\n  end\n\n  def shouted_title\n")
}

pub const TOP_LEVEL_CONSTANT_ASSERTIONS: &str = r#"a = Article.new(title: "hello", body: "a body that is long enough")
got = a.registered
raise got.inspect unless got == ["Plain", "Greetings::Missing", "Greetings::Unknown"]
puts "top-level constant OK"
"#;

/// redis's `RedisClient::Config.prepend(Redis::LibIdentity)`: a gem file's
/// top-level mixin of its own module into its own class, which Ruby runs as
/// the file loads.
pub fn top_level_prepend_overlay() -> emit_and_run::Overlay {
    misnamed_overlay()
        .write(&format!("{GEMS}/greetings-1.0/lib/greetings/identity.rb"), "module Greetings\n  module Identity\n    def encode(text)\n      super + \"!\"\n    end\n  end\nend\n\nGreetings::Codec::Plain.prepend(Greetings::Identity)\n")
        .edit(&format!("{GEMS}/greetings-1.0/lib/greetings.rb"), "require \"greetings/codec\"\n", "require \"greetings/codec\"\nrequire \"greetings/identity\"\n")
}

pub const TOP_LEVEL_PREPEND_ASSERTIONS: &str = r#"a = Article.new(title: "hello", body: "a body that is long enough")
raise a.encoded_title.inspect unless a.encoded_title == "hello!"
puts "top-level prepend OK"
"#;

/// redis-client's keep-alive options: a load-time branch per platform, the
/// Linux one reading `Socket::SOL_TCP` and `Socket::TCP_KEEPIDLE`, which
/// macOS lacks, after testing `Socket` for them.
pub fn platform_constant_overlay() -> emit_and_run::Overlay {
    misnamed_overlay()
        .write(&format!("{GEMS}/greetings-1.0/lib/greetings/keep_alive.rb"), "require \"socket\"\n\nmodule Greetings\n  class KeepAlive\n    if %i[SOL_TCP TCP_KEEPIDLE].all? { |c| Socket.const_defined? c } # Linux\n      def self.options\n        [Socket::SOL_TCP, Socket::TCP_KEEPIDLE]\n      end\n    elsif Socket.const_defined?(:IPPROTO_TCP) && Socket.const_defined?(:TCP_KEEPINTVL)\n      def self.options\n        [Socket::IPPROTO_TCP, Socket::TCP_KEEPINTVL]\n      end\n    else\n      def self.options\n        []\n      end\n    end\n  end\nend\n")
        .edit(&format!("{GEMS}/greetings-1.0/lib/greetings.rb"), "require \"greetings/codec\"\n", "require \"greetings/codec\"\nrequire \"greetings/keep_alive\"\n")
        .edit("app/models/article.rb", "  def shouted_title\n", "  def keep_alive_options\n    Greetings::KeepAlive.options\n  end\n\n  def shouted_title\n")
}

pub const PLATFORM_CONSTANT_ASSERTIONS: &str = r#"got = Article.new(title: "hello", body: "a body that is long enough").keep_alive_options
raise got.inspect unless got.size == 2 && got.all? { |v| v.is_a?(Integer) }
puts "platform constant OK"
"#;

/// responders' shape: a gem class in a Rails framework's namespace reads `::Absent` rooted, which nothing defines, and
/// its caller rescues the NameError Ruby raises. A relative read there may be the framework's, a rooted one is the top level's.
pub fn rooted_in_framework_overlay() -> emit_and_run::Overlay {
    misnamed_overlay()
        .write(&format!("{GEMS}/greetings-1.0/lib/greetings/responder.rb"), "module ActionController\n  class GreetingsResponder\n    def self.backend\n      ::OptionalGreetingsBackend\n    end\n  end\nend\n")
        .edit(&format!("{GEMS}/greetings-1.0/lib/greetings.rb"), "require \"greetings/codec\"\n", "require \"greetings/codec\"\nrequire \"greetings/responder\"\n")
        .edit("app/models/article.rb", "  def shouted_title\n", "  def responder_backend\n    ActionController::GreetingsResponder.backend\n  rescue NameError => e\n    e.message\n  end\n\n  def shouted_title\n")
}

pub const ROOTED_IN_FRAMEWORK_ASSERTIONS: &str = r#"got = Article.new(title: "hello", body: "a body that is long enough").responder_backend
raise got.inspect unless got == "uninitialized constant OptionalGreetingsBackend"
puts "rooted framework read OK"
"#;

/// net-ssh's `HMAC::Abstract`: a base class whose file requires `openssl`, a standard-library gem the Gemfile pins
/// with its C extension, and subclasses written `module Greetings::Digests; class Plain < Abstract`. The Spinel side
/// supplies OpenSSL, so the base is compiled as it is when `openssl` is left implicit.
pub fn pinned_stdlib_extension_overlay() -> emit_and_run::Overlay {
    overlay()
        .edit("Gemfile.lock", "    greetings (1.0)\n      exclaim\n", "    greetings (1.0)\n      exclaim\n    openssl (3.3.1)\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  openssl (>= 3.3.1)\n")
        .write(&format!("{GEMS}/openssl-3.3.1/lib/openssl.rb"), "require \"openssl.so\"\n")
        .write(&format!("{GEMS}/openssl-3.3.1/ext/openssl/extconf.rb"), "require \"mkmf\"\ncreate_makefile(\"openssl\")\n")
        .edit(&format!("{GEMS}/greetings-1.0/lib/greetings.rb"), "require \"greetings/card\"\n", "require \"greetings/card\"\nrequire \"greetings/digests\"\n")
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/digests.rb"),
            "require \"greetings/digests/plain\"\nrequire \"greetings/digests/short\"\n\nmodule Greetings::Digests\n  MAP = { \"plain\" => Plain, \"short\" => Short }\n\n  def self.length_of(name)\n    MAP.fetch(name).new.mac_length\n  end\nend\n",
        )
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/digests/abstract.rb"),
            "require \"openssl\"\n\nmodule Greetings\n  module Digests\n    class Abstract\n      def self.mac_length(*v)\n        @mac_length = v.first unless v.empty?\n        @mac_length\n      end\n\n      def mac_length\n        self.class.mac_length\n      end\n    end\n  end\nend\n",
        )
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/digests/plain.rb"),
            "require \"greetings/digests/abstract\"\n\nmodule Greetings::Digests\n  class Plain < Abstract\n    mac_length 16\n  end\nend\n",
        )
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/digests/short.rb"),
            "require \"greetings/digests/abstract\"\n\nmodule Greetings::Digests\n  class Short < Abstract\n    mac_length 12\n  end\nend\n",
        )
        .edit("app/models/article.rb", "  def shouted_title\n", "  def digest_length\n    Greetings::Digests.length_of(\"short\")\n  end\n\n  def shouted_title\n")
}

pub const PINNED_STDLIB_EXTENSION_ASSERTIONS: &str = r#"got = Article.new(title: "hello", body: "a body that is long enough").digest_length
raise "got #{got.inspect}" unless got == 12
puts "pinned stdlib extension OK"
"#;

/// net-ssh's layout: a gem nests its classes in a namespace of the runtime's (`Net`) through modules with no
/// body of their own (`module Net; module Widget; module Parts; class Gadget < Base`). Under a runtime-owned
/// outer segment each file opens one compound header (`class Net::Widget::Parts::Gadget`), which looks every
/// outer constant up, so `Net::Widget::Parts`, which no file declares, must be declared before it.
pub fn runtime_namespace_overlay() -> emit_and_run::Overlay {
    overlay()
        .edit(&format!("{GEMS}/greetings-1.0/lib/greetings.rb"), "require \"greetings/card\"\n", "require \"greetings/card\"\nrequire \"net/widget\"\n")
        .write(
            &format!("{GEMS}/greetings-1.0/lib/net/widget.rb"),
            "require \"net/widget/parts/gadget\"\n\nmodule Net\n  module Widget\n    def self.gadget_size\n      Parts::Gadget.new.size\n    end\n  end\nend\n",
        )
        .write(
            &format!("{GEMS}/greetings-1.0/lib/net/widget/parts/base.rb"),
            "module Net\n  module Widget\n    module Parts\n      class Base\n        def size\n          0\n        end\n      end\n    end\n  end\nend\n",
        )
        .write(
            &format!("{GEMS}/greetings-1.0/lib/net/widget/parts/gadget.rb"),
            "require \"net/widget/parts/base\"\n\nmodule Net\n  module Widget\n    module Parts\n      class Gadget < Base\n        def size\n          16\n        end\n      end\n    end\n  end\nend\n",
        )
        .edit("app/models/article.rb", "  def shouted_title\n", "  def gadget_size\n    Net::Widget.gadget_size\n  end\n\n  def shouted_title\n")
}

pub const RUNTIME_NAMESPACE_ASSERTIONS: &str = r#"got = Article.new(title: "hello", body: "a body that is long enough").gadget_size
raise "got #{got.inspect}" unless got == 16
puts "runtime namespace OK"
"#;

/// The same layout with a CLASS owning the namespace (`class Net::Widget`): its nested classes are written into its
/// file, inside its class body, where the nesting itself opens `Parts`.
pub fn runtime_class_namespace_overlay() -> emit_and_run::Overlay {
    runtime_namespace_overlay().edit(
        &format!("{GEMS}/greetings-1.0/lib/net/widget.rb"),
        "module Net\n  module Widget\n",
        "module Net\n  class Widget\n",
    )
    .edit(&format!("{GEMS}/greetings-1.0/lib/net/widget/parts/base.rb"), "module Net\n  module Widget\n", "module Net\n  class Widget\n")
    .edit(&format!("{GEMS}/greetings-1.0/lib/net/widget/parts/gadget.rb"), "module Net\n  module Widget\n", "module Net\n  class Widget\n")
}
