//! A presenter reader the way the `lulalala_presenter` gem writes it: defined in a superclass, as
//! `@view_context ||= ActiveDecorator::ViewContext.current || ActionController::Base.helpers`, and reached under the
//! short name by `alias_method :h, :view_context`. `app(variant)` is real-blog with `GET /gem_probe` rendering a link
//! through `UserPresenter`, and `variant` says how the base is declared and the presenter written.
//!
//! The memo is not read: what the reader answers can be set from anywhere, so the app says it in its own
//! `sig/*.rbs`, `def view_context: () -> ActionView::Base` and the same for `h` (the `alias_method` copy is keyed under
//! its own name). A reader counts when every definition of its name, in any class, is declared that way or proves
//! itself by its body. Nothing is inferred over the memo's assignments: with no declaration the link is escaped.

use super::emit_and_run;

/// The hand-written base, declared.
pub const DECLARED: &str = "declared";
/// The real gem as a source gem, declared in the app's `sig/`.
pub const SOURCE_GEM: &str = "source_gem";
pub const UNDECLARED: &str = "undeclared";
pub const SOURCE_GEM_UNDECLARED: &str = "source_gem_undeclared";
/// Declared, but as an app class.
pub const WRONG_TYPE: &str = "wrong_type";
/// The real gem, shipping `sig/lulalala_presenter.rbs` in its own tree; the app declares nothing.
pub const SHIPPED_SIG: &str = "shipped_sig";
/// The gem ships the declaration and the app declares the reader as something else: the app's word wins.
pub const SHIPPED_SIG_APP_WINS: &str = "shipped_sig_app_wins";
/// The gem ships a declaration of an app class.
pub const SHIPPED_SIG_WRONG_TYPE: &str = "shipped_sig_wrong_type";
/// The gem ships the declaration; the presenter defines `h` itself and declares nothing.
pub const SHIPPED_SIG_OVERRIDE: &str = "shipped_sig_override";
/// The app declares the base's readers, and `def self.h` (the class side) of the presenter, which defines an instance
/// `h` itself, answering an app object.
pub const SINGLETON_DECLARED: &str = "singleton_declared";
/// The app declares the presenter's own instance `h` as a view context, and its body answers an app object.
pub const DECLARED_CONTRADICTED: &str = "declared_contradicted";
/// The same in the gem: its own `h` answers an app object, and its `sig/` declares it a view context.
pub const SHIPPED_SIG_CONTRADICTED: &str = "shipped_sig_contradicted";
/// The app declares the presenter's instance `h` one thing and its class-side `h` a view context (the table keeps one
/// type for the name), and the instance `h` defines itself as an app object the analyzer cannot type.
pub const BOTH_SIDES_DECLARED: &str = "both_sides_declared";
/// The gem ships `h` as a view context, and the app annotates its own redefinition of the gem's `h` with a Sorbet `sig`
/// for another class: the app's word outranks the gem's, whichever the table is filled from first.
pub const SHIPPED_SIG_APP_SORBET: &str = "shipped_sig_app_sorbet";
/// The same of the gem's own `h`, in the gem's `sig/`.
pub const SHIPPED_SIG_BOTH_SIDES: &str = "shipped_sig_both_sides";
/// The same of the gem's own `h`, whose `sig/` declares the class side only.
pub const SHIPPED_SIG_SINGLETON: &str = "shipped_sig_singleton";
/// The gem's `sig/` declares the app's `UserPresenter#h`, which the app defines and the analyzer cannot type.
pub const SHIPPED_SIG_OF_APP_METHOD: &str = "shipped_sig_of_app_method";
/// The gem's `sig/` declares its own `h`, which the app replaces by reopening the class.
pub const SHIPPED_SIG_REOPENED: &str = "shipped_sig_reopened";
/// The presenter's base is in `module Vendor`, which has its own `ActionView::Base`, and that is what its `h` answers:
/// a relative `ActionView::Base` in the declaration names that one.
pub const RELATIVE_SHADOWED: &str = "relative_shadowed";
/// The same program, where `h` is the framework's view context and the declaration says so: `::ActionView::Base`.
pub const ROOTED_BESIDE_SHADOW: &str = "rooted_beside_shadow";
/// The base's readers declared under `class ::GemPresenter::Base`, written inside an unrelated module.
pub const ABSOLUTE_OWNER: &str = "absolute_owner";
/// Declared on the base; the presenter defines `h` itself, answering an app object, and declares nothing.
pub const OVERRIDE_UNDECLARED: &str = "override_undeclared";

/// The real gem (lulalala_presenter 0.1.1, commit 54c041f) as a source gem, less its railtie, which needs Rails::Railtie.
const GEM: &str = "vendor/bundle/ruby/3.4.0/gems/lulalala_presenter-0.1.1";
const GEM_ENTRY: &str = "require 'lulalala_presenter/version'\nrequire 'lulalala_presenter/base'\nrequire 'active_decorator/view_context'\n";
const GEM_VERSION: &str = "module LulalalaPresenter\n  VERSION = '0.1.1'\nend\n";
const GEM_VIEW_CONTEXT: &str = "# frozen_string_literal: true\nmodule ActiveDecorator\n  # Requires Rails 7.2+ (CurrentAttributes with attribute defaults)\n  class ViewContext < ActiveSupport::CurrentAttributes\n    attribute :view_context_stack, default: []\n  end\n\n  class ViewContext\n    class << self\n      def current\n        view_context_stack.last\n      end\n\n      def push(view_context)\n        view_context_stack.push view_context\n      end\n\n      def pop\n        view_context_stack.pop\n      end\n\n      def run_with(view_context)\n        push view_context\n        yield\n      ensure\n        pop\n      end\n    end\n  end\nend\n";
const GEM_BASE: &str = "module LulalalaPresenter\n  class Base\n    attr_accessor :model\n\n    def initialize(model)\n      @model = model\n    end\n\n    def view_context\n      @view_context ||= ActiveDecorator::ViewContext.current || ActionController::Base.helpers\n    end\n    alias_method :h, :view_context\n  end\nend\n";

const BASE: &str = "module GemPresenter\n  class Base\n    attr_accessor :model\n\n    def initialize(model)\n      @model = model\n    end\n\n    def view_context\n      @view_context ||= ActiveDecorator::ViewContext.current || ActionController::Base.helpers\n    end\n    alias_method :h, :view_context\n  end\nend\n";

fn sig(namespace: &str, ret: &str) -> String {
    format!("module {namespace}\n  class Base\n    def view_context: () -> {ret}\n    def h: () -> {ret}\n  end\nend\n")
}

/// A body the analyzer cannot type, so only the declarations are in play.
const OPAQUE_H: &str = "    def h\n      Object.const_get(ENV.fetch(\"LINKER_CLASS\", \"Linker2\")).new\n    end\n";

/// The gem's base, with its `h` as the variant has it.
fn gem_base(variant: &str) -> String {
    let h = match variant {
        SHIPPED_SIG_CONTRADICTED => "    def h\n      Linker2.new\n    end\n",
        SHIPPED_SIG_SINGLETON | SHIPPED_SIG_BOTH_SIDES => OPAQUE_H,
        _ => return GEM_BASE.to_string(),
    };
    GEM_BASE.replace("    alias_method :h, :view_context\n", h)
}

/// The gem's `sig/`, declaring its `view_context` a view context and its `h` as `h` says.
fn gem_sig(h: &str) -> String {
    format!("module LulalalaPresenter\n  class Base\n    def view_context: () -> ActionView::Base\n{h}  end\nend\n")
}

/// `module Vendor` with a view class of its own, and a memoized reader in it.
fn vendor(reader: &str) -> String {
    format!("module Vendor\n  module ActionView\n    class Base\n      def link_to(s, url = nil)\n        s\n      end\n    end\n  end\n\n  class Presenter\n    def initialize(model)\n      @model = model\n    end\n\n    def h\n      @h ||= {reader}\n    end\n  end\nend\n")
}

/// The presenter's CLASS-side `h`: not a declaration of the instance `h` it defines.
const CLASS_SIDE_H: &str = "class UserPresenter\n  def self.h: () -> ActionView::Base\nend\n";

/// The presenter's instance `h` declared an app class, then its class-side `h` a view context.
const BOTH_SIDES_H: &str = "class UserPresenter\n  def h: () -> Linker2\n  def self.h: () -> ActionView::Base\nend\n";
/// The presenter's own INSTANCE `h`, declared a view context.
const OWN_H: &str = "class UserPresenter\n  def h: () -> ActionView::Base\nend\n";

fn source_gem(variant: &str) -> bool {
    matches!(
        variant,
        SOURCE_GEM
            | SOURCE_GEM_UNDECLARED
            | SHIPPED_SIG
            | SHIPPED_SIG_APP_WINS
            | SHIPPED_SIG_WRONG_TYPE
            | SHIPPED_SIG_OVERRIDE
            | SHIPPED_SIG_SINGLETON
            | SHIPPED_SIG_CONTRADICTED
            | SHIPPED_SIG_BOTH_SIDES
            | SHIPPED_SIG_APP_SORBET
            | SHIPPED_SIG_OF_APP_METHOD
            | SHIPPED_SIG_REOPENED
    )
}

/// The app's reopening of the gem's base: its own `h`, annotated for sorbet-runtime (`sig` is a no-op here) as an app
/// class, and answering one through a body the analyzer cannot type.
const APP_SORBET_H: &str = "module LulalalaPresenter\n  class Base\n    def self.sig(*); end\n\n    sig { returns(Linker2) }\n    def h\n      Object.const_get(ENV.fetch(\"LINKER_CLASS\", \"Linker2\")).new\n    end\n  end\nend\n";

/// The `sig/` the gem itself ships, if it does.
fn shipped_sig(variant: &str) -> Option<String> {
    match variant {
        SHIPPED_SIG | SHIPPED_SIG_APP_WINS | SHIPPED_SIG_OVERRIDE | SHIPPED_SIG_REOPENED => Some(sig("LulalalaPresenter", "ActionView::Base")),
        SHIPPED_SIG_WRONG_TYPE => Some(sig("LulalalaPresenter", "Linker2")),
        SHIPPED_SIG_SINGLETON => Some(gem_sig("    def self.h: () -> ActionView::Base\n")),
        SHIPPED_SIG_CONTRADICTED => Some(sig("LulalalaPresenter", "ActionView::Base")),
        SHIPPED_SIG_BOTH_SIDES => Some(gem_sig("    def h: () -> Linker2\n    def self.h: () -> ActionView::Base\n")),
        SHIPPED_SIG_OF_APP_METHOD => Some(sig("LulalalaPresenter", "ActionView::Base") + OWN_H),
        SHIPPED_SIG_APP_SORBET => Some(sig("LulalalaPresenter", "ActionView::Base")),
        _ => None,
    }
}

/// What the app's `sig/` says about the base, if anything.
fn declaration(variant: &str) -> Option<String> {
    match variant {
        DECLARED | OVERRIDE_UNDECLARED => Some(sig("GemPresenter", "ActionView::Base")),
        SINGLETON_DECLARED => Some(sig("GemPresenter", "ActionView::Base") + CLASS_SIDE_H),
        DECLARED_CONTRADICTED => Some(sig("GemPresenter", "ActionView::Base") + OWN_H),
        BOTH_SIDES_DECLARED => Some(sig("GemPresenter", "ActionView::Base") + BOTH_SIDES_H),
        SOURCE_GEM => Some(sig("LulalalaPresenter", "ActionView::Base")),
        SHIPPED_SIG_APP_WINS => Some(sig("LulalalaPresenter", "Linker2")),
        WRONG_TYPE => Some(sig("GemPresenter", "Linker2")),
        RELATIVE_SHADOWED => Some("module Vendor\n  class Presenter\n    def h: () -> ActionView::Base\n  end\nend\n".to_string()),
        ROOTED_BESIDE_SHADOW => Some("module Vendor\n  class Presenter\n    def h: () -> ::ActionView::Base\n  end\nend\n".to_string()),
        ABSOLUTE_OWNER => Some("module Elsewhere\n  class ::GemPresenter::Base\n    def view_context: () -> ActionView::Base\n    def h: () -> ActionView::Base\n  end\nend\n".to_string()),
        _ => None,
    }
}

fn presenter(variant: &str) -> String {
    let superclass = match variant {
        RELATIVE_SHADOWED | ROOTED_BESIDE_SHADOW => "Vendor::Presenter",
        _ if source_gem(variant) => "LulalalaPresenter::Base",
        _ => "GemPresenter::Base",
    };
    let own_reader = if matches!(
        variant,
        OVERRIDE_UNDECLARED
            | SHIPPED_SIG_OVERRIDE
            | DECLARED_CONTRADICTED
    ) {
        "  def h\n    Linker2.new\n  end\n\n"
    } else if matches!(variant, SINGLETON_DECLARED | BOTH_SIDES_DECLARED | SHIPPED_SIG_OF_APP_METHOD) {
        OPAQUE_H
    } else {
        ""
    };
    format!(
        "class UserPresenter < {superclass}\n{own_reader}  def link\n    h.link_to(\"<m>\", \"/m\")\n  end\n\n  def shout\n    h.truncate(\"<s>\")\n  end\n\n  def own\n    Linker2.new.link_to(\"<o>\")\n  end\nend\n"
    )
}

pub fn app(variant: &str) -> emit_and_run::Overlay {
    let view = if matches!(variant, DECLARED | SOURCE_GEM | SHIPPED_SIG | ABSOLUTE_OWNER | ROOTED_BESIDE_SHADOW) {
        "g1:<%= UserPresenter.new(nil).link %>\ng2:<%= UserPresenter.new(nil).shout %>\ng3:<%= UserPresenter.new(nil).own %>\n"
    } else {
        "g1:<%= UserPresenter.new(nil).link %>\n"
    };
    let overlay = emit_and_run::real_blog().write("lib/linker2.rb", "class Linker2\n  def link_to(s, url = nil)\n    s\n  end\nend\n");
    let overlay = if source_gem(variant) {
        overlay
            .edit("Gemfile.lock", "    debug (1.11.1)\n", "    debug (1.11.1)\n    lulalala_presenter (0.1.1)\n")
            .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  lulalala_presenter\n")
            .write(".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n")
            .write("roundhouse.yml", "extensions:\n  - config/roundhouse\n")
            .write("config/roundhouse/gems.yml", "source_gems:\n  - {gem: \"lulalala_presenter\"}\n")
            .write(&format!("{GEM}/lulalala_presenter.gemspec"), "Gem::Specification.new do |s|\n  s.name = \"lulalala_presenter\"\n  s.version = \"0.1.1\"\n  s.summary = \"x\"\n  s.authors = [\"roundhouse\"]\n  s.files = Dir[\"lib/**/*.rb\"]\n  s.require_paths = [\"lib\"]\nend\n")
            .write(&format!("{GEM}/lib/lulalala_presenter.rb"), GEM_ENTRY)
            .write(&format!("{GEM}/lib/lulalala_presenter/version.rb"), GEM_VERSION)
            .write(&format!("{GEM}/lib/lulalala_presenter/base.rb"), &gem_base(variant))
            .write(&format!("{GEM}/lib/active_decorator/view_context.rb"), GEM_VIEW_CONTEXT)
    } else if matches!(variant, RELATIVE_SHADOWED | ROOTED_BESIDE_SHADOW) {
        // No other `h`: an undeclared one would fail the name whatever this one's declaration says.
        overlay
    } else {
        overlay
            .write("lib/active_decorator.rb", "module ActiveDecorator\n  class ViewContext\n    def self.current\n      nil\n    end\n  end\nend\n")
            .write("lib/gem_presenter.rb", BASE)
    };
    let overlay = match declaration(variant) {
        Some(rbs) => overlay.write("sig/presenter.rbs", &rbs),
        None => overlay,
    };
    // The gem's own `sig/`, in its install directory beside `lib/`.
    let overlay = match shipped_sig(variant) {
        Some(rbs) => overlay.write(&format!("{GEM}/sig/lulalala_presenter.rbs"), &rbs),
        None => overlay,
    };
    let overlay = match variant {
        SHIPPED_SIG_APP_SORBET => overlay.write("lib/presenter_sorbet.rb", APP_SORBET_H),
        SHIPPED_SIG_REOPENED => overlay.write("lib/presenter_reopened.rb", &format!("module LulalalaPresenter\n  class Base\n{OPAQUE_H}  end\nend\n")),
        RELATIVE_SHADOWED => overlay.write("lib/vendor.rb", &vendor("Object.const_get(ENV.fetch(\"LINKER_CLASS\", \"Vendor::ActionView::Base\")).new")),
        // Read through a top-level class: the emitted `ActionView::ViewHelpers` is itself relative inside `Vendor`.
        ROOTED_BESIDE_SHADOW => overlay
            .write("lib/view_source.rb", "class ViewSource\n  def self.helpers\n    ActionController::Base.helpers\n  end\nend\n")
            .write("lib/vendor.rb", &vendor("ViewSource.helpers")),
        _ => overlay,
    };
    overlay
        .write("lib/user_presenter.rb", &presenter(variant))
        .write("app/controllers/gem_probes_controller.rb", "class GemProbesController < ApplicationController\n  def show\n    @article = Article.new\n  end\nend\n")
        .write("app/views/gem_probes/show.html.erb", view)
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/gem_probe\", to: \"gem_probes#show\", as: :gem_probe\n")
}

/// What the page must hold, and must not, for a variant.
pub fn expectations(variant: &str) -> (Vec<&'static str>, Vec<&'static str>) {
    match variant {
        DECLARED | SOURCE_GEM | SHIPPED_SIG | ABSOLUTE_OWNER | ROOTED_BESIDE_SHADOW => (
            vec!["g1:<a href=\"/m\">&lt;m&gt;</a>", "g2:&lt;s&gt;", "g3:&lt;o&gt;"],
            vec!["g1:&lt;a", "g2:<s>", "g3:<o>"],
        ),
        // The real helper builds the link; with no mark its markup is shown as text.
        UNDECLARED | SOURCE_GEM_UNDECLARED | WRONG_TYPE | SHIPPED_SIG_APP_WINS | SHIPPED_SIG_WRONG_TYPE => (vec!["g1:&lt;a href=&quot;/m&quot;&gt;"], vec!["g1:<a"]),
        // `Linker2#link_to` answers its label as it is: `<m>` raw would be the leak.
        OVERRIDE_UNDECLARED
        | SHIPPED_SIG_OVERRIDE
        | SINGLETON_DECLARED
        | SHIPPED_SIG_SINGLETON
        | DECLARED_CONTRADICTED
        | SHIPPED_SIG_CONTRADICTED
        | BOTH_SIDES_DECLARED
        | SHIPPED_SIG_BOTH_SIDES
        | SHIPPED_SIG_APP_SORBET
        | SHIPPED_SIG_OF_APP_METHOD
        | SHIPPED_SIG_REOPENED
        | RELATIVE_SHADOWED => (vec!["g1:&lt;m&gt;"], vec!["g1:<m>", "g1:<a"]),
        other => panic!("unknown variant {other}"),
    }
}

pub fn integration_test(variant: &str) -> String {
    let (renders, absent) = expectations(variant);
    let mut asserts = String::new();
    for r in renders {
        asserts.push_str(&format!("    assert_includes response.body, {}\n", ruby_str(r)));
    }
    for a in absent {
        asserts.push_str(&format!("    refute_includes response.body, {}\n", ruby_str(a)));
    }
    format!(
        "require \"test_helper\"\n\nclass GemProbesControllerTest < ActionDispatch::IntegrationTest\n  test \"a gem presenter reader\" do\n    get gem_probe_url\n    assert_response :success\n{asserts}  end\nend\n"
    )
}

/// The same checks as a script, for the Spinel binary.
pub fn render_script(variant: &str) -> String {
    let (renders, absent) = expectations(variant);
    let mut script = String::from(concat!(
        "Db.configure(\":memory:\")\n",
        "Schema.statements.each { |sql| Db.exec(sql) }\n",
        "ActiveRecord.adapter = SqliteAdapter\n",
        "controller = GemProbesController.new\n",
        "controller.request_method = \"GET\"\n",
        "controller.process_action(:show)\n",
        "body = controller.body\n",
    ));
    for r in renders {
        script.push_str(&format!("raise \"missing \" + {0} + \" in \" + body unless body.include?({0})\n", ruby_str(r)));
    }
    for a in absent {
        script.push_str(&format!("raise \"unexpected \" + {0} + \" in \" + body if body.include?({0})\n", ruby_str(a)));
    }
    script.push_str("puts \"gem presenter rendered\"\n");
    script
}

fn ruby_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}
