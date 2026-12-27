//! Of two modules a controller reaches that define the same method, the
//! spliced one is the one Ruby's ancestors find first (#2137).
//!
//! Each `include` puts the module's ancestors directly above the class.
//! When that walk meets a module already there, it continues below it
//! instead of moving it. So among separate statements the later one comes
//! first, while `include A, B` keeps `A` ahead of `B`.
//!
//! A module that extends `ActiveSupport::Concern` defers its own includes
//! of other concerns: they are included into the class first, and then the
//! concern itself. That changes the answer when two concerns share a
//! dependency.
//!
//! The answers are Ruby 4.0.7's, with ActiveSupport 8.1.4.1, for the same
//! modules and includes outside Rails.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::project::BuildTarget;

const CONCERNS: &[(&str, &str)] = &[
    ("first_label", "module FirstLabel\n  extend ActiveSupport::Concern\n\n  def label\n    \"first\"\n  end\nend\n"),
    ("second_label", "module SecondLabel\n  extend ActiveSupport::Concern\n\n  def label\n    \"second\"\n  end\nend\n"),
    ("third_label", "module ThirdLabel\n  extend ActiveSupport::Concern\n\n  def label\n    \"third\"\n  end\nend\n"),
    ("both_labels", "module BothLabels\n  extend ActiveSupport::Concern\n  include FirstLabel\n  include SecondLabel\nend\n"),
    // Plain modules: A, B, and AB including both.
    ("plain_a", "module PlainA\n  def label\n    \"plain a\"\n  end\nend\n"),
    ("plain_b", "module PlainB\n  def label\n    \"plain b\"\n  end\nend\n"),
    ("plain_ab", "module PlainAb\n  include PlainA\n  include PlainB\n\n  def plain_ab\n    \"plain ab\"\n  end\nend\n"),
    // The same three as concerns.
    ("concern_a", "module ConcernA\n  extend ActiveSupport::Concern\n\n  def label\n    \"concern a\"\n  end\nend\n"),
    ("concern_b", "module ConcernB\n  extend ActiveSupport::Concern\n\n  def label\n    \"concern b\"\n  end\nend\n"),
    ("concern_ab", "module ConcernAb\n  extend ActiveSupport::Concern\n  include ConcernA\n  include ConcernB\nend\n"),
    // A concern including a concern and a plain module.
    ("mixed_plain", "module MixedPlain\n  def label\n    \"mixed plain\"\n  end\nend\n"),
    ("mixed_concern", "module MixedConcern\n  extend ActiveSupport::Concern\n\n  def label\n    \"mixed concern\"\n  end\nend\n"),
    ("mixed_both", "module MixedBoth\n  extend ActiveSupport::Concern\n  include MixedConcern\n  include MixedPlain\nend\n"),
    // X includes C, B, A: its ancestors are [X, A, B, C]. B defines no
    // `label`, only a method of its own.
    ("cursor_a", "module CursorA\n  def label\n    \"cursor a\"\n  end\nend\n"),
    ("cursor_b", "module CursorB\n  def other_label\n    \"cursor b\"\n  end\nend\n"),
    ("cursor_c", "module CursorC\n  def label\n    \"cursor c\"\n  end\nend\n"),
    ("cursor_x", "module CursorX\n  include CursorC\n  include CursorB\n  include CursorA\n\n  def cursor_x\n    \"cursor x\"\n  end\nend\n"),
    // A module the superclass includes, and another.
    ("super_m", "module SuperM\n  def label\n    \"super m\"\n  end\nend\n"),
    ("super_n", "module SuperN\n  def label\n    \"super n\"\n  end\nend\n"),
    // A def written in `included do` is the includer's own.
    ("hook_def", "module HookDef\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"hook\"\n    end\n  end\nend\n"),
    ("plain_def", "module PlainDef\n  extend ActiveSupport::Concern\n\n  def label\n    \"plain\"\n  end\nend\n"),
    // `included do` delegates run in hook order: the last defines it.
    ("delegate_one", "module DelegateOne\n  extend ActiveSupport::Concern\n\n  included do\n    delegate :label, to: :source_one\n  end\nend\n"),
    ("delegate_two", "module DelegateTwo\n  extend ActiveSupport::Concern\n\n  included do\n    delegate :label, to: :source_two\n  end\nend\n"),
    // `self.extend ActiveSupport::Concern` is the same concern.
    ("self_a", "module SelfA\n  self.extend ActiveSupport::Concern\n\n  def label\n    \"self a\"\n  end\nend\n"),
    ("self_b", "module SelfB\n  self.extend ActiveSupport::Concern\n\n  def label\n    \"self b\"\n  end\nend\n"),
    ("self_ab", "module SelfAb\n  self.extend ActiveSupport::Concern\n  include SelfA\n  include SelfB\nend\n"),
    // `prepend` puts its module below the class, ahead of it.
    // Includes ConcernA and ConcernB before it extends ActiveSupport::Concern,
    // so Ruby includes both into LateConcern itself.
    ("late_concern", "module LateConcern\n  include ConcernA\n  include ConcernB\n  extend ActiveSupport::Concern\n\n  def late\n    \"late\"\n  end\nend\n"),
    // A plain module: HookDef's hook runs on it and defines `label` there.
    ("hook_plain_wrapper", "module HookPlainWrapper\n  include HookDef\n  include PlainDef\n\n  def hook_plain_wrapper\n    \"wrapper\"\n  end\nend\n"),
    // Includes ConcernA and ConcernB, then a loop's string extends
    // ActiveSupport::Concern: Ruby runs the includes first.
    ("loop_extend_host", "module LoopExtendHost\n  include ConcernA\n  include ConcernB\n  %w[x].each { |m| class_eval \"extend ::ActiveSupport::Concern\" }\n\n  def loop_extend_host\n    \"loop extend host\"\n  end\nend\n"),
    // The loop's string names a module nested in the host.
    ("loop_host", "module LoopHost\n  module GeneratedLeaf\n    def label\n      \"generated leaf\"\n    end\n  end\n\n  %w[unused].each { |m| class_eval \"include GeneratedLeaf\" }\n\n  def loop_host\n    \"loop host\"\n  end\nend\n"),
    ("prepend_a", "module PrependA\n  def label\n    \"prepended\"\n  end\nend\n"),
    ("prepend_b", "module PrependB\n  def label\n    \"included\"\n  end\nend\n"),
    // A hook that includes a module.
    ("hook_a", "module HookA\n  def label\n    \"hook a\"\n  end\nend\n"),
    ("hook_b", "module HookB\n  def label\n    \"hook b\"\n  end\nend\n"),
    ("hook_wrapper", "module HookWrapper\n  extend ActiveSupport::Concern\n\n  included do\n    include HookA\n  end\nend\n"),
    // A class-side def in `included do` beside an instance def of the same name.
    ("class_hook", "module ClassHook\n  extend ActiveSupport::Concern\n\n  included do\n    def self.label\n      \"class hook\"\n    end\n  end\n\n  def label\n    \"class hook instance\"\n  end\nend\n"),
    // A plain module including HookDef: the hook runs on it, not on its includer.
    ("hook_def_wrapper", "module HookDefWrapper\n  include HookDef\n\n  def wrapper_label\n    \"wrapper\"\n  end\nend\n"),
    // One statement of a concern including two hook-defining concerns.
    ("hook_one", "module HookOne\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"hook one\"\n    end\n  end\nend\n"),
    ("hook_two", "module HookTwo\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"hook two\"\n    end\n  end\nend\n"),
    ("hook_bundle", "module HookBundle\n  extend ActiveSupport::Concern\n  include HookOne, HookTwo\nend\n"),
    // A plain module including DelegateOne: the hook's forwarder is the module's.
    ("delegate_wrapper", "module DelegateWrapper\n  include DelegateOne\n\n  def wrapper_name\n    \"wrapper\"\n  end\nend\n"),
    // A loop's string includes LoopLabelB, then an ordinary `include LoopLabelC`.
    ("loop_label_b", "module LoopLabelB\n  def label\n    \"loop b\"\n  end\nend\n"),
    ("loop_label_c", "module LoopLabelC\n  def label\n    \"loop c\"\n  end\nend\n"),
    ("loop_then_include", "module LoopThenInclude\n  %w[LoopLabelB].each { |m| class_eval \"include #{m}\" }\n  include LoopLabelC\n\n  def host\n    \"host\"\n  end\nend\n"),
];

/// (controller, its include lines, Ruby's `label`).
const CASES: &[(&str, &str, &str)] = &[
    // [Separate, SecondLabel, FirstLabel]
    ("separate", "  include FirstLabel\n  include SecondLabel\n", "second"),
    // [Concern, BothLabels, SecondLabel, FirstLabel]
    ("concern", "  include BothLabels\n", "second"),
    // [MultiArg, FirstLabel, SecondLabel]
    ("multi_arg", "  include FirstLabel, SecondLabel\n", "first"),
    // [Again, BothLabels, SecondLabel, FirstLabel, ThirdLabel]: the last
    // `include FirstLabel` finds it already there and moves nothing.
    ("again", "  include ThirdLabel\n  include BothLabels\n  include FirstLabel\n", "second"),
    // [PlainDiamond, PlainAb, PlainB, PlainA]
    ("plain_diamond", "  include PlainB\n  include PlainAb\n", "plain b"),
    // [ConcernDiamond, ConcernAb, ConcernA, ConcernB]
    ("concern_diamond", "  include ConcernB\n  include ConcernAb\n", "concern a"),
    // [Mixed, MixedBoth, MixedConcern, MixedPlain]
    ("mixed", "  include MixedPlain\n  include MixedBoth\n", "mixed concern"),
    // [Cursor, CursorX, CursorB, CursorA, CursorC]: CursorX's walk meets
    // CursorA below CursorB and CursorB above it; CursorC goes below
    // CursorA, not back up between them.
    ("cursor", "  include CursorA\n  include CursorB\n  include CursorX\n", "cursor a"),
    // [SelfDiamond, SelfAb, SelfA, SelfB], as with `extend`.
    ("self_diamond", "  include SelfB\n  include SelfAb\n", "self a"),
    // [PrependA, Prepended, PrependB]
    ("prepended", "  prepend PrependA\n  include PrependB\n", "prepended"),
    // [HookInclude, HookB, HookA, HookWrapper]: the hook put HookA there,
    // so the last `include HookA` moves nothing.
    ("hook_include", "  include HookWrapper\n  include HookB\n  include HookA\n", "hook b"),
    // [ClassHookDef, PlainDef, ClassHook]: the hook's `def self.label` is
    // class-side, so ClassHook's instance `label` is an ancestor's.
    ("class_hook_def", "  include ClassHook\n  include PlainDef\n", "plain"),
    // [WrappedHook, PlainDef, HookDefWrapper, HookDef]: HookDef's hook
    // defined `label` on HookDefWrapper, below PlainDef.
    ("wrapped_hook", "  include HookDefWrapper\n  include PlainDef\n", "plain"),
    // [BundledHook, HookBundle, HookOne, HookTwo]: `include HookOne, HookTwo`
    // records HookTwo first, so HookOne's hook runs last and its `label` stands.
    ("bundled_hook", "  include HookBundle\n", "hook one"),
    // [RewrappedHook, PlainDef, HookDefWrapper, HookDef]: HookDefWrapper put
    // HookDef in the chain, so the controller's own `include HookDef` runs no hook.
    ("rewrapped_hook", "  include HookDefWrapper\n  include HookDef\n  include PlainDef\n", "plain"),
    // [LateConcern, ConcernB, ConcernA]: LateConcern wasn't a concern yet
    // when it included the two, so they are its ancestors, not deferred.
    ("late_concern", "  include ConcernB\n  include LateConcern\n", "concern b"),
    // [PrependA, PrependOverHook, HookDef]: the prepended module is ahead
    // of the `label` HookDef's hook defines on the controller.
    ("prepend_over_hook", "  prepend PrependA\n  include HookDef\n", "prepended"),
    // [HookPlainWrapper, PlainDef, HookDef]: HookDef's `label` is on
    // HookPlainWrapper, above PlainDef.
    ("hook_plain_wrapper", "  include HookPlainWrapper\n", "hook"),
    // [LoopNested, LoopHost, LoopHost::GeneratedLeaf]
    ("loop_nested", "  include LoopHost\n", "generated leaf"),
    // [LoopExtend, LoopExtendHost, ConcernB, ConcernA]: LoopExtendHost
    // wasn't a concern yet when it included the two.
    ("loop_extend", "  include ConcernB\n  include LoopExtendHost\n", "concern b"),
];

/// Cases that need more than a bare controller: (controller, its source,
/// Ruby's `label`).
const SPECIAL: &[(&str, &str, &str)] = &[
    // [SuperNm, SuperN, SuperParent, SuperM]: SuperM is the superclass's
    // already, so the child's `include SuperM` adds nothing.
    ("super_nm", "class SuperNmController < SuperParentController\n  include SuperN\n  include SuperM\n\n  def show\n    render json: { label: label }\n  end\nend\n", "super n"),
    // [SuperMn, SuperN, SuperParent, SuperM]
    ("super_mn", "class SuperMnController < SuperParentController\n  include SuperM\n  include SuperN\n\n  def show\n    render json: { label: label }\n  end\nend\n", "super n"),
    // HookDef's `included do` defines `label` on the controller itself.
    ("hoisted", "class HoistedController < ApplicationController\n  include HookDef\n  include PlainDef\n\n  def show\n    render json: { label: label }\n  end\nend\n", "hook"),
    // HookDef's hook defines `label` on this parent.
    ("hook_parent", "class HookParentController < ApplicationController\n  include HookDef\n\n  def show\n    render json: { label: label }\n  end\nend\n", "hook"),
    // [InheritedHook, PlainDef, HookParent, HookDef]: the parent has HookDef,
    // so the child's `include HookDef` runs no hook, and PlainDef is found first.
    ("inherited_hook", "class InheritedHookController < HookParentController\n  include PlainDef\n  include HookDef\n\n  def show\n    render json: { label: label }\n  end\nend\n", "plain"),
    // DelegateOne's hook delegates `label` on this parent.
    ("delegate_parent", "class DelegateParentController < ApplicationController\n  include DelegateOne\n\n  def show\n    render json: { label: label }\n  end\n\n  private\n\n  def source_one\n    LabelSource.new(\"source one\")\n  end\n\n  def source_two\n    LabelSource.new(\"source two\")\n  end\nend\n", "source one"),
    // The parent has DelegateOne, so the child's `include DelegateOne` runs
    // no hook: the child's own forwarder is DelegateTwo's.
    ("inherited_delegate", "class InheritedDelegateController < DelegateParentController\n  include DelegateTwo\n  include DelegateOne\n\n  def show\n    render json: { label: label }\n  end\nend\n", "source two"),
    // [WrappedDelegate, DelegateWrapper, DelegateOne]: DelegateOne's hook
    // ran on DelegateWrapper, whose forwarder answers `label`.
    ("wrapped_delegate", "class WrappedDelegateController < ApplicationController\n  include DelegateWrapper\n\n  def show\n    render json: { label: label }\n  end\n\n  private\n\n  def source_one\n    LabelSource.new(\"source one\")\n  end\nend\n", "source one"),
    // [RewrappedDelegate, DelegateTwo, DelegateWrapper, DelegateOne]: the
    // controller's own forwarder, from DelegateTwo's hook, comes first.
    ("rewrapped_delegate", "class RewrappedDelegateController < ApplicationController\n  include DelegateWrapper\n  include DelegateTwo\n\n  def show\n    render json: { label: label }\n  end\n\n  private\n\n  def source_one\n    LabelSource.new(\"source one\")\n  end\n\n  def source_two\n    LabelSource.new(\"source two\")\n  end\nend\n", "source two"),
    // [SuperM, PrependInherited, SuperN, SuperParent, SuperM]: the superclass's
    // SuperM doesn't keep `prepend SuperM` from putting it ahead of the class.
    ("prepend_inherited", "class PrependInheritedController < SuperParentController\n  prepend SuperM\n  include SuperN\n\n  def show\n    render json: { label: label }\n  end\nend\n", "super m"),
    // [ReorderedInherited, SuperPairParent, SuperN, SuperM]: the child's
    // includes of both add nothing, so the superclass's order stands.
    ("reordered_inherited", "class ReorderedInheritedController < SuperPairParentController\n  include SuperN\n  include SuperM\n\n  def show\n    render json: { label: label }\n  end\nend\n", "super n"),
    // [LoopInclude, LoopThenInclude, LoopLabelC, LoopLabelB]: the loop runs
    // where it stands, so the later `include LoopLabelC` is nearer.
    ("loop_include", "class LoopIncludeController < ApplicationController\n  include LoopThenInclude\n\n  def show\n    render json: { label: label }\n  end\nend\n", "loop c"),
    // [LibParentChild, SuperN, SuperLibParent, SuperM]: the superclass is a
    // class in lib/, not a controller, and its SuperM still makes the
    // child's `include SuperM` add nothing.
    ("lib_parent_child", "class LibParentChildController < SuperLibParent\n  include SuperN\n  include SuperM\n\n  def show\n    render json: { label: label }\n  end\nend\n", "super n"),
    // [DeepChain, Deep0, Deep1, …, Deep65]: a chain of 66 modules, each
    // including the next; only the last defines `label`.
    ("deep_chain", "class DeepChainController < ApplicationController\n  include Deep0\n\n  def show\n    render json: { label: label }\n  end\nend\n", "deep 65"),
    // [LibDelegateChild, DelegateLibParent, DelegateOne]: the lib/ superclass
    // has DelegateOne, so the child's include runs no hook; the forwarder
    // DelegateOne's hook defined on the superclass answers.
    ("lib_delegate_child", "class LibDelegateChildController < DelegateLibParent\n  include DelegateOne\n\n  def show\n    render json: { label: label }\n  end\n\n  private\n\n  def source_one\n    LabelSource.new(\"source one\")\n  end\nend\n", "source one"),
    // DelegateTwo's hook runs last, so its `delegate` defines `label`.
    ("delegated", "class DelegatedController < ApplicationController\n  include DelegateOne\n  include DelegateTwo\n\n  def show\n    render json: { label: label }\n  end\n\n  private\n\n  def source_one\n    LabelSource.new(\"source one\")\n  end\n\n  def source_two\n    LabelSource.new(\"source two\")\n  end\nend\n", "source two"),
];

fn camel(snake: &str) -> String {
    snake.split('_').map(|w| w[..1].to_uppercase() + &w[1..]).collect()
}

fn app() -> emit_and_run::Overlay {
    let mut app = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n");
    for (file, source) in CONCERNS {
        app = app.write(&format!("app/controllers/concerns/{file}.rb"), source);
    }
    app = app
        .write("app/controllers/super_parent_controller.rb", "class SuperParentController < ApplicationController\n  include SuperM\nend\n")
        .write("app/controllers/super_pair_parent_controller.rb", "class SuperPairParentController < ApplicationController\n  include SuperM\n  include SuperN\nend\n")
        .write("lib/super_lib_parent.rb", "class SuperLibParent < ApplicationController\n  include SuperM\nend\n")
        .write("lib/delegate_lib_parent.rb", "class DelegateLibParent < ApplicationController\n  include DelegateOne\nend\n")
        .write("app/models/label_source.rb", "class LabelSource\n  def initialize(label)\n    @label = label\n  end\n\n  attr_reader :label\nend\n");
    // Deep0 includes Deep1, … Deep64 includes Deep65; each has a method of
    // its own, so each is kept.
    for i in 0..66 {
        let body = if i < 65 {
            format!("  include Deep{}\n\n  def deep{i}\n    \"deep {i}\"\n  end\n", i + 1)
        } else {
            "  def label\n    \"deep 65\"\n  end\n".to_string()
        };
        app = app.write(&format!("app/controllers/concerns/deep{i}.rb"), &format!("module Deep{i}\n{body}end\n"));
    }
    let mut routes = String::from("Rails.application.routes.draw do\n");
    for (name, source, _) in SPECIAL {
        app = app.write(&format!("app/controllers/{name}_controller.rb"), source);
        routes.push_str(&format!("  get \"/{name}\" => \"{name}#show\"\n"));
    }
    for (name, includes, _) in CASES {
        app = app.write(
            &format!("app/controllers/{name}_controller.rb"),
            &format!(
                "class {}Controller < ApplicationController\n{includes}\n  def show\n    render json: {{ label: label }}\n  end\nend\n",
                camel(name)
            ),
        );
        routes.push_str(&format!("  get \"/{name}\" => \"{name}#show\"\n"));
    }
    routes.push_str("end\n");
    app.write("config/routes.rb", &routes)
}

#[test]
fn the_spliced_method_is_the_one_rubys_ancestors_find_first() {
    let mut script = String::from(
        r##"def probe(path)
  status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
  text = +""
  body.each { |part| text << part }
  [status, text]
end
got = {}
want = {}
"##,
    );
    for (name, _, label) in CASES.iter().chain(SPECIAL) {
        script.push_str(&format!("got[{name:?}] = begin\n  probe(\"/{name}\")\nrescue StandardError => e\n  [e.class.name, e.message[0, 80]]\nend\nwant[{name:?}] = [200, %({{\"label\":{label:?}}})]\n"));
    }
    script.push_str("wrong = got.reject { |k, v| v == want[k] }\nraise \"wrong: #{wrong.inspect}\" unless wrong.empty?\nputs \"include order passed\"\n");
    let run = app().run_ruby(&script);
    run.assert_passes();
    assert!(run.stdout.contains("include order passed"), "{}", run.stdout);
}

/// The app of one controller that includes `include_lines` and renders
/// `method`, with the concerns in `files`. Its private `source_one` and
/// `source_two` answer what a delegated `label` reads.
fn single_app(files: &[(&str, &str)], include_lines: &str, method: &str) -> emit_and_run::Overlay {
    let mut app = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/models/label_source.rb", "class LabelSource\n  def initialize(label)\n    @label = label\n  end\n\n  attr_reader :label\nend\n");
    for (file, source) in files {
        app = app.write(&format!("app/controllers/concerns/{file}.rb"), source);
    }
    app.write(
        "app/controllers/single_controller.rb",
        &format!(
            "class SingleController < ApplicationController\n{include_lines}\n  def show\n    render json: {{ label: {method} }}\n  end\n\n  private\n\n  def source_one\n    LabelSource.new(\"source one\")\n  end\n\n  def source_two\n    LabelSource.new(\"source two\")\n  end\nend\n"
        ),
    )
    .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/single\" => \"single#show\"\nend\n")
}

/// The controller as `target` emits it, from the app `single_app` makes.
fn emitted_controller(files: &[(&str, &str)], include_lines: &str, target: BuildTarget) -> String {
    let (emitted, errors) = single_app(files, include_lines, "label").emit(target);
    assert!(errors.is_empty(), "{errors:#?}");
    let path = emitted.join("app/controllers/single_controller.rb");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Whether the controller `target` emits, rendering `self.class.label`,
/// carries a spliced `def self.label`. A build that refuses the call
/// because the class has no `label` carries none; any other error fails.
fn splices_class_label(files: &[(&str, &str)], include_lines: &str, target: BuildTarget) -> bool {
    let (emitted, errors) = single_app(files, include_lines, "self.class.label").emit(target);
    if !errors.is_empty() {
        assert!(errors.iter().all(|e| format!("{e:?}").contains("no known method `label`")), "{errors:#?}");
        return false;
    }
    let path = emitted.join("app/controllers/single_controller.rb");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())).contains("def self.label")
}

/// The modules each `include` of the ingested controller names, as the
/// splice and the analyzer read them: after a hook's includes are carried
/// onto the controller's own `include`.
fn ingested_include_lines(files: &[(&str, &str)], include_lines: &str) -> Vec<Vec<String>> {
    use roundhouse::dialect::ControllerBodyItem;
    use roundhouse::expr::ExprNode;
    let mut tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = std::collections::HashMap::new();
    tree.insert("app/controllers/application_controller.rb".into(), b"class ApplicationController < ActionController::API\nend\n".to_vec());
    for (file, source) in files {
        tree.insert(format!("app/controllers/concerns/{file}.rb").into(), source.as_bytes().to_vec());
    }
    tree.insert(
        "app/controllers/single_controller.rb".into(),
        format!("class SingleController < ApplicationController\n{include_lines}\n  def show\n    head :ok\n  end\nend\n").into_bytes(),
    );
    let app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
    let controller = app.controllers.iter().find(|c| c.name.0.as_str() == "SingleController").expect("SingleController");
    controller
        .body
        .iter()
        .filter_map(|item| match item {
            ControllerBodyItem::Unknown { expr, .. } => match &*expr.node {
                ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "include" => Some(
                    args.iter()
                        .map(|arg| match &*arg.node {
                            ExprNode::Const { path } => path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"),
                            other => format!("{other:?}"),
                        })
                        .collect(),
                ),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// The body of `def label` in the controller `target` emits, its lines
/// trimmed.
fn spliced_label(files: &[(&str, &str)], include_lines: &str, target: BuildTarget) -> String {
    let controller = emitted_controller(files, include_lines, target);
    let at = controller.find("  def label\n").unwrap_or_else(|| panic!("no spliced label:\n{controller}"));
    let body = &controller[at + "  def label\n".len()..];
    let end = body.find("\n  end\n").unwrap_or_else(|| panic!("label unterminated:\n{controller}"));
    body[..end].trim().to_string()
}

/// One controller reading `method` through the modules in `files`, against
/// Ruby's answer for the same modules.
fn single_case(files: &[(&str, &str)], include_lines: &str, method: &str, want: &str) {
    let app = single_app(files, include_lines, method);
    let script = format!(
        r##"status, _headers, body = begin
  Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/single", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
rescue StandardError => e
  [e.class.name, {{}}, [e.message[0, 100]]]
end
text = +""
body.each {{ |part| text << part }}
got = [status, text]
want = [200, %({{"label":{want:?}}})]
raise "got #{{got.inspect}}, want #{{want.inspect}}" unless got == want
puts "single case passed"
"##
    );
    let run = app.run_ruby(&script);
    run.assert_passes();
    assert!(run.stdout.contains("single case passed"), "{}", run.stdout);
}

/// A plain module whose body only includes others is still an ancestor:
/// `[Single, PlainOnlyAb, PlainOnlyB, PlainOnlyA]` (#2278).
/// `send(:include, …)` was passed over with nothing said.
#[test]
fn a_controller_includes_what_it_sends_include() {
    let label = |text: &str| format!("  def label\n    \"{text}\"\n  end\n");
    let (first, second) = (format!("module SentFirst\n{}end\n", label("first")), format!("module SentSecond\n{}end\n", label("second")));
    let files = [("sent_first", first.as_str()), ("sent_second", second.as_str())];
    single_case(&files, "  include SentFirst\n  send(:include, SentSecond)\n", "label", "second");
    single_case(&files, "  send :include, SentFirst, SentSecond\n", "label", "first");
}

#[test]
fn a_plain_module_of_includes_only_passes_its_ancestors_on() {
    single_case(
        &[
            ("plain_only_a", "module PlainOnlyA\n  def plain_a_only\n    \"plain a\"\n  end\nend\n"),
            ("plain_only_b", "module PlainOnlyB\n  def label\n    \"plain b\"\n  end\nend\n"),
            ("plain_only_ab", "module PlainOnlyAb\n  include PlainOnlyA\n  include PlainOnlyB\nend\n"),
        ],
        "  include PlainOnlyAb\n",
        "plain_a_only",
        "plain a",
    );
}

/// `self.include` in a concern of includes only is the same include:
/// `[Single, SelfWrapper, HookDef]`, and HookDef's hook defines `label` (#2278).
#[test]
fn a_concern_of_self_includes_only_passes_its_hook_on() {
    single_case(
        &[
            ("hook_def", "module HookDef\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"hook\"\n    end\n  end\nend\n"),
            ("self_wrapper", "module SelfWrapper\n  self.extend ActiveSupport::Concern\n  self.include HookDef\nend\n"),
        ],
        "  include SelfWrapper\n",
        "label",
        "hook",
    );
}

/// `self.included do` is the same hook: its `label` is defined on the
/// controller, ahead of the later PlainDef's (#2278).
#[test]
fn a_self_included_hook_defines_on_the_includer() {
    single_case(
        &[
            ("hook_self", "module HookSelf\n  extend ActiveSupport::Concern\n\n  self.included do\n    def label\n      \"hook\"\n    end\n  end\nend\n"),
            ("plain_def", "module PlainDef\n  extend ActiveSupport::Concern\n\n  def label\n    \"plain\"\n  end\nend\n"),
        ],
        "  include HookSelf\n  include PlainDef\n",
        "label",
        "hook",
    );
}

const HOOK_DEF: (&str, &str) = ("hook_def", "module HookDef\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"hook\"\n    end\n  end\nend\n");
const PLAIN_DEF: (&str, &str) = ("plain_def", "module PlainDef\n  extend ActiveSupport::Concern\n\n  def label\n    \"plain\"\n  end\nend\n");

/// `include B, C, HookWrapper` includes HookWrapper first, and its hook
/// includes B right above it. The explicit B then finds B there and moves
/// nothing, and C goes above them: `[Single, C, B, HookWrapper]` (#2278).
#[test]
fn a_hook_include_goes_in_before_the_explicit_arguments_left_of_it() {
    let files = [
        ("b", "module B\n  def label\n    \"b\"\n  end\nend\n"),
        ("c", "module C\n  def label\n    \"c\"\n  end\nend\n"),
        ("hook_wrapper", "module HookWrapper\n  extend ActiveSupport::Concern\n\n  included do\n    include B\n  end\nend\n"),
    ];
    let lines = "  include B, C, HookWrapper\n";
    // The explicit B stays beside the one the hook carries: dropping either
    // would put B back ahead of C.
    assert_eq!(ingested_include_lines(&files, lines), [["B", "C", "B", "HookWrapper"]]);
    assert_eq!(spliced_label(&files, lines, BuildTarget::Spinel), "\"c\"");
    single_case(&files, lines, "label", "c");
}

/// The hook's `label` is defined on the controller when it is included. A
/// later opening's `label` is the module's own, below the controller, so the
/// hook's answers (#2278).
#[test]
fn a_hook_def_stands_over_a_later_ordinary_def_of_its_name() {
    let files = [(
        "hook_reopen",
        "module HookReopen\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"hook\"\n    end\n  end\nend\n\nmodule HookReopen\n  def label\n    \"ordinary\"\n  end\nend\n",
    )];
    let lines = "  include HookReopen\n";
    assert_eq!(spliced_label(&files, lines, BuildTarget::Spinel), "\"hook\"");
    single_case(&files, lines, "label", "hook");
}

/// Each plain wrapper runs its concern's hook on itself, so each holds its
/// own forwarder. W3 is the nearest ancestor, and its forwarder reads
/// `source_two` (#2278).
#[test]
fn a_hook_forwarder_stands_on_each_plain_wrapper_it_ran_on() {
    let files = [
        ("delegate_one", "module DelegateOne\n  extend ActiveSupport::Concern\n\n  included { delegate :label, to: :source_one }\nend\n"),
        ("delegate_two", "module DelegateTwo\n  extend ActiveSupport::Concern\n\n  included { delegate :label, to: :source_two }\nend\n"),
        ("w1", "module W1\n  include DelegateOne\nend\n"),
        ("w2", "module W2\n  include DelegateTwo\nend\n"),
        ("w3", "module W3\n  include DelegateTwo\nend\n"),
    ];
    let lines = "  include W2\n  include W1\n  include W3\n";
    assert_eq!(spliced_label(&files, lines, BuildTarget::Spinel), "self.source_two.label");
    single_case(&files, lines, "label", "source two");
}

/// A plain wrapper takes a concern's deferred dependencies itself: HookDef's
/// hook runs on Wrapper, so its `label` is Wrapper's, ahead of PlainDef's
/// below (#2278).
#[test]
fn a_deferred_hook_runs_on_the_plain_wrapper() {
    let files = [
        HOOK_DEF,
        PLAIN_DEF,
        ("hook_bundle", "module HookBundle\n  extend ActiveSupport::Concern\n\n  include HookDef\nend\n"),
        ("wrapper", "module Wrapper\n  include HookBundle\n  include PlainDef\nend\n"),
    ];
    let lines = "  include Wrapper\n";
    assert_eq!(spliced_label(&files, lines, BuildTarget::Spinel), "\"hook\"");
    single_case(&files, lines, "label", "hook");
}

/// HookReopen's hook defines `label` on the includer, and a later opening's
/// ordinary `label` is the module's own, below it.
const HOOK_REOPEN: (&str, &str) = (
    "hook_reopen",
    "module HookReopen\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"hook\"\n    end\n  end\nend\n\nmodule HookReopen\n  def label\n    \"ordinary\"\n  end\nend\n",
);

/// `single_app`'s controller, under `HookLibParent`: a class in lib/ that
/// includes HookReopen.
fn lib_parent_app(child_lines: &str) -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write(&format!("app/controllers/concerns/{}.rb", HOOK_REOPEN.0), HOOK_REOPEN.1)
        .write("lib/hook_lib_parent.rb", "class HookLibParent < ApplicationController\n  include HookReopen\nend\n")
        .write(
            "app/controllers/single_controller.rb",
            &format!("class SingleController < HookLibParent\n{child_lines}\n  def show\n    render json: {{ label: label }}\n  end\nend\n"),
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/single\" => \"single#show\"\nend\n")
}

/// The hook ran on the lib/ superclass, so `label` is HookLibParent's own:
/// `[SingleController, HookLibParent, HookReopen]`. The child's repeated
/// include runs no hook and adds nothing (#2278).
#[test]
fn a_hook_def_that_ran_on_a_lib_superclass_stands_over_the_modules_own() {
    for child_lines in ["  include HookReopen\n", ""] {
        let (emitted, errors) = lib_parent_app(child_lines).emit(BuildTarget::Spinel);
        assert!(errors.is_empty(), "{errors:#?}");
        // The lib/ class holds the hook's `label` once, as its own.
        let parent = std::fs::read_to_string(emitted.join("app/models/hook_lib_parent.rb")).unwrap();
        let lines: Vec<&str> = parent.lines().filter(|l| !l.starts_with("#<SPINEL_SOURCE>")).map(str::trim).collect();
        let defs: Vec<usize> = (0..lines.len()).filter(|&i| lines[i] == "def label").collect();
        assert!(matches!(defs.as_slice(), [at] if lines[at + 1] == "\"hook\""), "{parent}");
        let controller = std::fs::read_to_string(emitted.join("app/controllers/single_controller.rb")).unwrap();
        if let Some(at) = controller.find("  def label\n") {
            assert_eq!(controller[at..].lines().nth(1).map(str::trim), Some("\"hook\""), "{child_lines:?}:\n{controller}");
        }
        let run = lib_parent_app(child_lines).run_ruby(
            r##"status, _headers, body = begin
  Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/single", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
rescue StandardError => e
  [e.class.name, {}, [e.message[0, 100]]]
end
text = +""
body.each { |part| text << part }
got = [status, text]
want = [200, %({"label":"hook"})]
raise "got #{got.inspect}, want #{want.inspect}" unless got == want
puts "lib parent case passed"
"##,
        );
        run.assert_passes();
        assert!(run.stdout.contains("lib parent case passed"), "{child_lines:?}: {}", run.stdout);
    }
}

/// SingleController under `parent`, a class from `libs`, with `concerns`;
/// against Ruby's answer for `label`, as JSON. The Spinel emit has no errors.
fn lib_case(concerns: &[(&str, &str)], libs: &[(&str, &str)], parent: &str, want: &str) {
    let app = || {
        let mut app = emit_and_run::empty_app()
            .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n");
        for (file, source) in concerns {
            app = app.write(&format!("app/controllers/concerns/{file}.rb"), source);
        }
        for (file, source) in libs {
            app = app.write(&format!("lib/{file}.rb"), source);
        }
        app.write(
            "app/controllers/single_controller.rb",
            &format!("class SingleController < {parent}\n  def show\n    render json: {{ label: label }}\n  end\nend\n"),
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/single\" => \"single#show\"\nend\n")
    };
    let (_, errors) = app().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let run = app().run_ruby(&format!(
        r##"status, _headers, body = begin
  Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/single", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
rescue StandardError => e
  [e.class.name, {{}}, [e.message[0, 100]]]
end
text = +""
body.each {{ |part| text << part }}
got = [status, text]
want = [200, %({{"label":{want}}})]
raise "got #{{got.inspect}}, want #{{want.inspect}}" unless got == want
puts "lib case passed"
"##
    ));
    run.assert_passes();
    assert!(run.stdout.contains("lib case passed"), "{}", run.stdout);
}

/// BaseParent's hook ran and its own `label` replaced the hook's. The
/// subclass's repeated include adds nothing and runs no hook, so BaseParent's
/// `label` answers (#2278).
#[test]
fn a_lib_class_takes_no_hook_def_for_a_module_its_superclass_has() {
    lib_case(
        &[HOOK_REOPEN],
        &[
            ("base_parent", "class BaseParent < ApplicationController\n  include HookReopen\n\n  def label\n    \"base\"\n  end\nend\n"),
            ("derived_parent", "class DerivedParent < BaseParent\n  include HookReopen\nend\n"),
        ],
        "DerivedParent",
        "\"base\"",
    );
}

/// HookOnly's hook runs after HookReopen's, so its `label` stands: the
/// module lookup finds it already, ahead of HookReopen (#2278).
#[test]
fn a_lib_class_leaves_a_name_two_hooks_define_to_the_modules() {
    lib_case(
        &[HOOK_REOPEN, ("hook_only", "module HookOnly\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"b hook\"\n    end\n  end\nend\n")],
        &[("pair_parent", "class PairParent < ApplicationController\n  include HookReopen\n  include HookOnly\nend\n")],
        "PairParent",
        "\"b hook\"",
    );
}

/// TwiceParent's first opening ran the hook and then replaced its `label`;
/// the second opening's include runs no hook (#2278).
#[test]
fn a_lib_class_takes_no_hook_def_on_a_repeated_include_of_its_own() {
    lib_case(
        &[HOOK_REOPEN],
        &[
            ("twice_parent", "class TwiceParent < ApplicationController\n  include HookReopen\n\n  def label\n    \"base\"\n  end\nend\n"),
            ("twice_parent_again", "class TwiceParent < ApplicationController\n  include HookReopen\nend\n"),
        ],
        "TwiceParent",
        "\"base\"",
    );
}

/// The block's `attr_reader :label` comes after its `def label` and replaces
/// it on the includer: `label` reads the unset `@label` (#2278).
#[test]
fn a_hook_def_stays_below_a_later_reader_of_its_block() {
    lib_case(
        &[(
            "hook_reader",
            "module HookReader\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"hook\"\n    end\n    attr_reader :label\n  end\nend\n\nmodule HookReader\n  def label\n    \"ordinary\"\n  end\nend\n",
        )],
        &[("reader_parent", "class ReaderParent < ApplicationController\n  include HookReader\nend\n")],
        "ReaderParent",
        "null",
    );
}

/// HookReopen with `hook2` and `ordinary2`: a second concern whose hook
/// `label` a later opening's ordinary `label` shadows.
const HOOK_REOPEN2: (&str, &str) = (
    "hook_reopen2",
    "module HookReopen2\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"hook2\"\n    end\n  end\nend\n\nmodule HookReopen2\n  def label\n    \"ordinary2\"\n  end\nend\n",
);

/// The body line of each `def label` the Spinel emit gives the lib/ class
/// in `file`.
fn lib_label_bodies(concerns: &[(&str, &str)], libs: &[(&str, &str)], file: &str) -> Vec<String> {
    let mut app = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n");
    for (name, source) in concerns {
        app = app.write(&format!("app/controllers/concerns/{name}.rb"), source);
    }
    for (name, source) in libs {
        app = app.write(&format!("lib/{name}.rb"), source);
    }
    let (emitted, errors) = app.emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let class = std::fs::read_to_string(emitted.join(format!("app/models/{file}.rb"))).unwrap();
    let lines: Vec<&str> = class.lines().filter(|l| !l.starts_with("#<SPINEL_SOURCE>")).map(str::trim).collect();
    (0..lines.len()).filter(|&i| lines[i] == "def label").map(|i| lines[i + 1].to_string()).collect()
}

/// Both hooks define `label` on the class, in the order the includes run,
/// so the last one's stands over both modules' own (#2278). Within one
/// `include A, B`, B is included first, so A's hook runs last.
#[test]
fn a_lib_class_takes_the_last_hooks_def_of_two() {
    for (includes, want) in [
        ("  include HookReopen\n  include HookReopen2\n", "\"hook2\""),
        ("  include HookReopen2\n  include HookReopen\n", "\"hook\""),
        ("  include HookReopen, HookReopen2\n", "\"hook\""),
    ] {
        let libs = [("two_hook_parent", format!("class TwoHookParent < ApplicationController\n{includes}end\n"))];
        let libs: Vec<(&str, &str)> = libs.iter().map(|(f, s)| (*f, s.as_str())).collect();
        assert_eq!(lib_label_bodies(&[HOOK_REOPEN, HOOK_REOPEN2], &libs, "two_hook_parent"), [want], "{includes:?}");
        lib_case(&[HOOK_REOPEN, HOOK_REOPEN2], &libs, "TwoHookParent", want);
    }
}

/// The block's `def label` comes after its `attr_reader :label` and replaces
/// the reader on the includer, whether or not a later opening's ordinary
/// `label` shadows it on the module (#2278).
#[test]
fn a_hook_def_below_its_reader_stands() {
    let hook = "module HookReaderFirst\n  extend ActiveSupport::Concern\n\n  included do\n    attr_reader :label\n    def label\n      \"hook\"\n    end\n  end\nend\n";
    let reopened = format!("{hook}\nmodule HookReaderFirst\n  def label\n    \"ordinary\"\n  end\nend\n");
    for source in [reopened.as_str(), hook] {
        let concern = ("hook_reader_first", source);
        let libs = [("reader_first_parent", "class ReaderFirstParent < ApplicationController\n  include HookReaderFirst\nend\n")];
        assert_eq!(lib_label_bodies(&[concern], &libs, "reader_first_parent"), ["\"hook\""], "{source}");
        lib_case(&[concern], &libs, "ReaderFirstParent", "\"hook\"");
    }
}


/// LastHookOnly's hook defines `label` on the class, and no reopening
/// shadows it on the module.
const LAST_HOOK_ONLY: (&str, &str) = (
    "last_hook_only",
    "module LastHookOnly\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"last\"\n    end\n  end\nend\n",
);

/// A repeated `include` of a module the class has adds nothing and runs no
/// hook again, so LastHookOnly's hook ran last (#2278).
#[test]
fn a_repeated_include_runs_its_hook_once() {
    let libs = [("repeat_parent", "class RepeatParent < ApplicationController\n  include HookReopen2\n  include LastHookOnly\n  include HookReopen2\nend\n")];
    assert!(!lib_label_bodies(&[HOOK_REOPEN2, LAST_HOOK_ONLY], &libs, "repeat_parent").contains(&"\"hook2\"".to_string()));
    lib_case(&[HOOK_REOPEN2, LAST_HOOK_ONLY], &libs, "RepeatParent", "\"last\"");
}

/// The block's second `attr_reader :label` comes after its `def label` and
/// replaces it on the includer, whether or not a reopening shadows the def
/// on the module (#2278).
#[test]
fn a_reader_below_the_hook_def_stands_over_it() {
    let hook = "module ReaderTwice\n  extend ActiveSupport::Concern\n\n  included do\n    attr_reader :label\n    def label\n      \"hook\"\n    end\n    attr_reader :label\n  end\nend\n";
    let reopened = format!("{hook}\nmodule ReaderTwice\n  def label\n    \"ordinary\"\n  end\nend\n");
    for source in [hook, reopened.as_str()] {
        let concern = ("reader_twice", source);
        let libs = [("reader_twice_parent", "class ReaderTwiceParent < ApplicationController\n  include ReaderTwice\nend\n")];
        assert_eq!(lib_label_bodies(&[concern], &libs, "reader_twice_parent"), ["@label"], "{source}");
        lib_case(&[concern], &libs, "ReaderTwiceParent", "null");
    }
}

/// A hook def below its reader that calls `super`, with no reopening: the
/// module keeps the hoisted copy of the same def, which a copy on the class
/// would reach through `super` and run twice. It isn't copied, and the reader
/// it replaces isn't on the class either (#2278). With a reopening, `super`
/// reaches the module's ordinary def, as in Ruby.
#[test]
fn a_hook_def_calling_super_is_copied_only_over_a_reopening() {
    let hook = "module HookSuper\n  extend ActiveSupport::Concern\n\n  included do\n    attr_reader :label\n    def label\n      \"hook:#{super}\"\n    end\n  end\nend\n";
    let libs = [
        ("super_base", "class SuperBase < ApplicationController\n  def label\n    \"base\"\n  end\nend\n"),
        ("super_hook_parent", "class SuperHookParent < SuperBase\n  include HookSuper\nend\n"),
    ];
    assert!(lib_label_bodies(&[("hook_super", hook)], &libs, "super_hook_parent").is_empty());
    lib_case(&[("hook_super", hook)], &libs, "SuperHookParent", "\"hook:base\"");
    let reopened = format!("{hook}\nmodule HookSuper\n  def label\n    \"ordinary\"\n  end\nend\n");
    lib_case(&[("hook_super", reopened.as_str())], &libs, "SuperHookParent", "\"hook:ordinary\"");
}

const READER_DEF_A: (&str, &str) = (
    "reader_def_a",
    "module ReaderDefA\n  extend ActiveSupport::Concern\n\n  included do\n    attr_reader :label\n    def label\n      \"hook\"\n    end\n  end\nend\n",
);
const READER_ONLY_B: (&str, &str) = ("reader_only_b", "module ReaderOnlyB\n  extend ActiveSupport::Concern\n\n  included do\n    attr_reader :label\n  end\nend\n");

/// A later hook's reader replaces an earlier hook's def on the includer, as
/// the def replaced its own block's reader (#2278).
#[test]
fn a_later_hooks_reader_stands_over_an_earlier_hooks_def() {
    for (includes, body, want) in [
        ("  include ReaderDefA\n  include ReaderOnlyB\n", "@label", "null"),
        ("  include ReaderOnlyB\n  include ReaderDefA\n", "\"hook\"", "\"hook\""),
    ] {
        let libs = [("reader_pair_parent", format!("class ReaderPairParent < ApplicationController\n{includes}end\n"))];
        let libs: Vec<(&str, &str)> = libs.iter().map(|(f, s)| (*f, s.as_str())).collect();
        assert_eq!(lib_label_bodies(&[READER_DEF_A, READER_ONLY_B], &libs, "reader_pair_parent"), [body], "{includes:?}");
        lib_case(&[READER_DEF_A, READER_ONLY_B], &libs, "ReaderPairParent", want);
    }
}

/// ShadowX: a hook `label` ("x hook") that a reopening's ordinary `label`
/// shadows on the module.
fn shadow(x: &str) -> (String, String) {
    let name = format!("Shadow{x}");
    (
        format!("shadow_{}", x.to_lowercase()),
        format!("module {name}\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"{l} hook\"\n    end\n  end\nend\n\nmodule {name}\n  def label\n    \"{l} ordinary\"\n  end\nend\n", l = x.to_lowercase()),
    )
}

/// The later opening's ShadowC runs its hook last, so its def stands, the
/// only one on the class: an earlier opening's copy is not the class's own
/// (#2278).
#[test]
fn a_later_openings_hook_replaces_an_earlier_openings_copy() {
    let shadows: Vec<(String, String)> = ["A", "B", "C"].iter().map(|x| shadow(x)).collect();
    let concerns: Vec<(&str, &str)> = shadows.iter().map(|(f, s)| (f.as_str(), s.as_str())).collect();
    let libs = [
        ("shadow_parent", "class ShadowParent < ApplicationController\n  include ShadowA\n  include ShadowB\nend\n"),
        ("shadow_parent_again", "class ShadowParent < ApplicationController\n  include ShadowC\nend\n"),
    ];
    let mut app = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n");
    for (name, source) in &concerns {
        app = app.write(&format!("app/controllers/concerns/{name}.rb"), source);
    }
    for (name, source) in &libs {
        app = app.write(&format!("lib/{name}.rb"), source);
    }
    let (emitted, errors) = app.emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let mut bodies = Vec::new();
    for file in ["shadow_parent", "shadow_parent_again"] {
        let Ok(class) = std::fs::read_to_string(emitted.join(format!("app/models/{file}.rb"))) else { continue };
        let lines: Vec<&str> = class.lines().filter(|l| !l.starts_with("#<SPINEL_SOURCE>")).map(str::trim).collect();
        bodies.extend((0..lines.len()).filter(|&i| lines[i] == "def label").map(|i| lines[i + 1].to_string()));
    }
    assert_eq!(bodies, ["\"c hook\""]);
    lib_case(&concerns, &libs, "ShadowParent", "\"c hook\"");
}

const PREP_M: (&str, &str) = ("prep_m", "module PrepM\n  extend ActiveSupport::Concern\n\n  def label\n    \"m\"\n  end\nend\n");
const PREP_N: (&str, &str) = ("prep_n", "module PrepN\n  extend ActiveSupport::Concern\n\n  def label\n    \"n\"\n  end\nend\n");
const PLAIN_M: (&str, &str) = ("plain_m", "module PlainM\n  def label\n    \"plain m\"\n  end\nend\n");

/// SingleController under PrepParentController (`parent`), with `child_lines`
/// and `concerns`: Ruby's `label` through the Ruby emit, and the body of the
/// `label` the Spinel emit splices into SingleController.
fn parent_case(concerns: &[(&str, &str)], parent: &str, child_lines: &str, want: &str) -> String {
    let app = || {
        let mut app = emit_and_run::empty_app()
            .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
            .write("app/controllers/prep_parent_controller.rb", &format!("class PrepParentController < ApplicationController\n{parent}end\n"));
        for (file, source) in concerns {
            app = app.write(&format!("app/controllers/concerns/{file}.rb"), source);
        }
        app.write(
            "app/controllers/single_controller.rb",
            &format!("class SingleController < PrepParentController\n{child_lines}\n  def show\n    render json: {{ label: label }}\n  end\nend\n"),
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/single\" => \"single#show\"\nend\n")
    };
    let run = app().run_ruby(&format!(
        r##"status, _headers, body = begin
  Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/single", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
rescue StandardError => e
  [e.class.name, {{}}, [e.message[0, 100]]]
end
text = +""
body.each {{ |part| text << part }}
got = [status, text]
want = [200, %({{"label":{want:?}}})]
raise "got #{{got.inspect}}, want #{{want.inspect}}" unless got == want
puts "parent case passed"
"##
    ));
    run.assert_passes();
    assert!(run.stdout.contains("parent case passed"), "{}", run.stdout);
    let (emitted, errors) = app().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let controller = std::fs::read_to_string(emitted.join("app/controllers/single_controller.rb")).unwrap();
    let at = controller.find("  def label\n").unwrap_or_else(|| panic!("no spliced label:\n{controller}"));
    let body = &controller[at + "  def label\n".len()..];
    body[..body.find("\n  end\n").unwrap()].trim().to_string()
}

/// The superclass's `prepend PrepM` puts PrepM ahead of it, its `include
/// PrepN` below: `[Single, PrepM, PrepParent, PrepN]`. The child's includes
/// of both add nothing (#2278).
#[test]
fn a_superclass_prepend_stays_ahead_of_its_includes() {
    let label = parent_case(&[PREP_M, PREP_N], "  prepend PrepM\n  include PrepN\n", "  include PrepN\n  include PrepM\n", "m");
    assert_eq!(label, "\"m\"");
}

/// ActiveSupport::Concern's `prepend_features` does nothing when the class
/// has the concern through its superclass: `[Single, PrepN, PrepParent,
/// PrepM]`. A plain module is prepended again: `[PlainM, Single, PrepN,
/// PrepParent, PlainM]` (#2278).
#[test]
fn a_concern_the_superclass_has_is_not_prepended_again() {
    let label = parent_case(&[PREP_M, PREP_N], "  include PrepM\n", "  prepend PrepM\n  include PrepN\n", "n");
    assert_eq!(label, "\"n\"");
    let label = parent_case(&[PLAIN_M, PREP_N], "  include PlainM\n", "  prepend PlainM\n  include PrepN\n", "plain m");
    assert_eq!(label, "\"plain m\"");
    // HookM's hook ran on the superclass and defined `label` there, below
    // the child's PrepN: `[Single, PrepN, PrepParent, HookM]`.
    let hook_m = ("hook_m", "module HookM\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"hook\"\n    end\n  end\nend\n");
    let label = parent_case(&[hook_m, PREP_N], "  include HookM\n", "  prepend HookM\n  include PrepN\n", "n");
    assert_eq!(label, "\"n\"");
}

/// A prepend runs the concern's `prepended do`, not its `included do`, so
/// HookDef defines no `label`, and DelegateOne delegates none:
/// `[HookDef, Single, PlainDef]` (#2278).
#[test]
fn a_prepend_runs_no_included_hook() {
    let lines = "  prepend HookDef\n  include PlainDef\n";
    assert_eq!(spliced_label(&[HOOK_DEF, PLAIN_DEF], lines, BuildTarget::Spinel), "\"plain\"");
    single_case(&[HOOK_DEF, PLAIN_DEF], lines, "label", "plain");
    let delegate_one = ("delegate_one", "module DelegateOne\n  extend ActiveSupport::Concern\n\n  included do\n    delegate :label, to: :source_one\n  end\nend\n");
    let lines = "  prepend DelegateOne\n  include PlainDef\n";
    single_case(&[delegate_one, PLAIN_DEF], lines, "label", "plain");
}

/// ShadowR's hook def is shadowed by its module's own `label`, but a hook
/// that runs later declares `attr_reader :label`: that reader replaces the
/// def on the includer, so Ruby gives nil. Run the other way round, the def
/// replaces the reader (#2278).
#[test]
fn a_later_hooks_reader_stands_over_a_shadowed_hook_def() {
    let shadow_r = ("shadow_r", "module ShadowR\n  extend ActiveSupport::Concern\n\n  included do\n    attr_reader :label\n    def label\n      \"hook\"\n    end\n  end\nend\n\nmodule ShadowR\n  def label\n    \"ordinary\"\n  end\nend\n");
    for (includes, body, want) in [
        ("  include ShadowR\n  include ReaderOnlyB\n", "@label", "null"),
        ("  include ReaderOnlyB\n  include ShadowR\n", "\"hook\"", "\"hook\""),
    ] {
        let libs = [("shadow_reader_parent", format!("class ShadowReaderParent < ApplicationController\n{includes}end\n"))];
        let libs: Vec<(&str, &str)> = libs.iter().map(|(f, s)| (*f, s.as_str())).collect();
        assert_eq!(lib_label_bodies(&[shadow_r, READER_ONLY_B], &libs, "shadow_reader_parent"), [body], "{includes:?}");
        lib_case(&[shadow_r, READER_ONLY_B], &libs, "ShadowReaderParent", want);
    }
}

/// The later opening's LastHookOnly runs its hook after the earlier
/// opening's ShadowB, so it wins although it needs no copy: ShadowB's copy
/// on the earlier opening goes (#2278).
#[test]
fn a_later_openings_unshadowed_hook_retires_an_earlier_copy() {
    let shadows: Vec<(String, String)> = ["A", "B"].iter().map(|x| shadow(x)).collect();
    let mut concerns: Vec<(&str, &str)> = shadows.iter().map(|(f, s)| (f.as_str(), s.as_str())).collect();
    concerns.push(LAST_HOOK_ONLY);
    let libs = [
        ("retire_parent", "class RetireParent < ApplicationController\n  include ShadowA\n  include ShadowB\nend\n"),
        ("retire_parent_again", "class RetireParent < ApplicationController\n  include LastHookOnly\nend\n"),
    ];
    let mut app = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n");
    for (name, source) in &concerns {
        app = app.write(&format!("app/controllers/concerns/{name}.rb"), source);
    }
    for (name, source) in &libs {
        app = app.write(&format!("lib/{name}.rb"), source);
    }
    let (emitted, errors) = app.emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let mut bodies = Vec::new();
    for (file, _) in &libs {
        let Ok(class) = std::fs::read_to_string(emitted.join(format!("app/models/{file}.rb"))) else { continue };
        let lines: Vec<&str> = class.lines().filter(|l| !l.starts_with("#<SPINEL_SOURCE>")).map(str::trim).collect();
        bodies.extend((0..lines.len()).filter(|&i| lines[i] == "def label").map(|i| lines[i + 1].to_string()));
    }
    assert!(!bodies.contains(&"\"b hook\"".to_string()), "{bodies:?}");
    lib_case(&concerns, &libs, "RetireParent", "\"last\"");
}

/// A prepend runs the concern's `prepended do`, not its `included do`, so
/// no filter its `included do` declares is registered: `@ran` stays unset
/// (#2278).
#[test]
fn a_prepend_registers_no_included_filter() {
    let filter = ("hook_filter", "module HookFilter\n  extend ActiveSupport::Concern\n\n  included do\n    before_action :from_hook\n  end\n\n  def from_hook\n    @ran = \"ran\"\n  end\nend\n");
    single_case(&[filter], "  prepend HookFilter\n", "(@ran || \"none\")", "none");
    let around = ("hook_around", "module HookAround\n  extend ActiveSupport::Concern\n\n  included do\n    around_action :wrap\n  end\n\n  def wrap\n    @ran = \"around\"\n    yield\n  end\nend\n");
    single_case(&[around], "  prepend HookAround\n", "(@ran || \"none\")", "none");
    // Nothing observes an `after_action` in the response: the emitted
    // controller registers none.
    let after = ("hook_after", "module HookAfter\n  extend ActiveSupport::Concern\n\n  included do\n    after_action :after_hook\n  end\n\n  def after_hook\n    nil\n  end\nend\n");
    let (emitted, errors) = single_app(&[after], "  prepend HookAfter\n", "(@ran || \"none\")").emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let controller = std::fs::read_to_string(emitted.join("app/controllers/single_controller.rb")).unwrap();
    assert!(!controller.contains("self.after_hook"), "{controller}");
}

const LOOP_HOOK_HOST: (&str, &str) = (
    "loop_hook_host",
    "module LoopHookHost\n  extend ActiveSupport::Concern\n  %w[x].each { |m| class_eval \"included do\\n  def label\\n    \\\"hooked\\\"\\n  end\\nend\\n\" }\nend\n",
);

/// A `class_eval` loop's string runs in the concern's body, so its
/// `included do` is the concern's hook: its def is the includer's (#2278).
#[test]
fn a_class_eval_loops_included_hook_defines_on_the_includer() {
    single_case(&[LOOP_HOOK_HOST], "  include LoopHookHost\n", "label", "hooked");
    assert!(emitted_controller(&[LOOP_HOOK_HOST], "  include LoopHookHost\n", BuildTarget::Spinel).contains("\"hooked\""));
}

/// A `def` the string writes beside its `included do` is the concern's own,
/// not the hook's: PlainLabel, included later, stands ahead of it (#2278).
#[test]
fn a_def_beside_a_loops_included_hook_stays_the_concerns() {
    let host = (
        "loop_hook_plain_beside",
        "module LoopHookPlainBeside\n  extend ActiveSupport::Concern\n  %w[x].each { |m| class_eval \"def label\\n  \\\"plain\\\"\\nend\\nincluded do\\n  def hooked\\n    \\\"hooked\\\"\\n  end\\nend\\n\" }\nend\n",
    );
    let plain = ("plain_label", "module PlainLabel\n  extend ActiveSupport::Concern\n\n  def label\n    \"other\"\n  end\nend\n");
    let lines = "  include LoopHookPlainBeside\n  include PlainLabel\n";
    single_case(&[host, plain], lines, "label", "other");
    single_case(&[host, plain], lines, "hooked", "hooked");
}

/// A hook def of a name the concern's body also defines: Ruby gives the
/// hook's (`"hooked"`, defined on the includer), which the splice doesn't
/// model, so it is refused as the same `included do` written in the body
/// is, not answered with the body's def (#2278).
#[test]
fn a_loops_hook_def_of_the_hosts_name_is_refused_as_the_bodys_is() {
    let hook = "included do\\n  def label\\n    \\\"hooked\\\"\\n  end\\nend\\n";
    let looped = ("loop_hook_own_def", format!("module LoopHookOwnDef\n  extend ActiveSupport::Concern\n  %w[x].each {{ |m| class_eval \"{hook}\" }}\n\n  def label\n    \"host\"\n  end\nend\n"));
    let direct = ("direct_hook_own_def", "module DirectHookOwnDef\n  extend ActiveSupport::Concern\n  included do\n    def label\n      \"hooked\"\n    end\n  end\n\n  def label\n    \"host\"\n  end\nend\n");
    let refusal = |files: &[(&str, &str)], lines: &str| {
        let (_, errors) = single_app(files, lines, "label").emit(BuildTarget::Ruby);
        errors.iter().map(|e| format!("{e:?}")).find(|e| e.contains("nested def not supported")).map(|e| e.contains("`def label`"))
    };
    assert_eq!(refusal(&[direct], "  include DirectHookOwnDef\n"), Some(true));
    assert_eq!(refusal(&[(looped.0, looped.1.as_str())], "  include LoopHookOwnDef\n"), Some(true));
}

/// Without `extend ActiveSupport::Concern`, `included do` is Module#included
/// called with no argument, which raises as the module loads: the string's
/// hook is not read as a concern's, and nothing of it reaches the includer.
#[test]
fn a_plain_modules_loop_included_block_is_no_hook() {
    let host = ("loop_not_concern", "module LoopNotConcern\n  %w[x].each { |m| class_eval \"included do\\n  def label\\n    \\\"hooked\\\"\\n  end\\nend\\n\" }\nend\n");
    for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
        assert!(!emitted_controller(&[host], "  include LoopNotConcern\n", target).contains("hooked"), "{target:?}");
    }
}

/// A module whose body only extends ActiveSupport::Concern, with no loop,
/// stays out of the library classes as before: only a `class_eval` loop
/// that runs in the concern keeps a module with no `def` of its own (#2278).
#[test]
fn a_concern_with_only_its_extend_is_still_not_a_library_class() {
    let only_extend = "module OnlyExtend\n  extend ActiveSupport::Concern\nend\n";
    assert!(roundhouse::ingest::ingest_library_classes(only_extend.as_bytes(), "only_extend.rb").expect("ingest").is_empty());
    let looped = "module LoopOnly\n  extend ActiveSupport::Concern\n  %w[x].each { |m| class_eval \"included do\\n  def label\\n    \\\"hooked\\\"\\n  end\\nend\\n\" }\nend\n";
    let classes = roundhouse::ingest::ingest_library_classes(looped.as_bytes(), "loop_only.rb").expect("ingest");
    assert_eq!(classes.iter().map(|c| c.name.0.as_str()).collect::<Vec<_>>(), ["LoopOnly"]);
}

/// A concern's `class_eval` loop string with the body's `value` in it.
fn loop_aliased(file: &str, module: &str, string: &str) -> (String, String) {
    (file.to_string(), format!("module {module}\n  extend ActiveSupport::Concern\n\n  def value\n    \"real\"\n  end\n\n  %w[x].each {{ |m| class_eval \"{string}\" }}\nend\n"))
}

/// `alias_method` in a concern's `class_eval` loop string copies the body's
/// own `def`, written before the loop: the includer's `label` is `value`'s
/// (#2278). The wrapped string doesn't define `value`, so it is not answered
/// with an empty method of the name either.
#[test]
fn a_loops_alias_method_of_the_concerns_def_copies_it() {
    let (file, source) = loop_aliased("alias_method_host", "AliasMethodHost", "alias_method :label, :value");
    single_case(&[(file.as_str(), source.as_str())], "  include AliasMethodHost\n", "label", "real");
}

/// The keyword `alias` in a loop string is still refused, as before the
/// string ran in the concern (#2278).
#[test]
fn a_loops_keyword_alias_of_the_concerns_def_is_refused() {
    let (file, source) = loop_aliased("alias_keyword_host", "AliasKeywordHost", "alias label value");
    let mut tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = std::collections::HashMap::new();
    tree.insert(format!("app/controllers/concerns/{file}.rb").into(), source.into_bytes());
    let refused = roundhouse::ingest::ingest_app_from_tree(tree).map(|_| ()).expect_err("the keyword alias is refused");
    assert!(format!("{refused:?}").contains("alias names a method this body has not defined"), "{refused:?}");
}

/// The `label` of each module a class_eval loop test includes.
fn labelled(file: &str, module: &str, label: &str) -> (String, String) {
    (file.to_string(), format!("module {module}\n  def label\n    \"{label}\"\n  end\nend\n"))
}

/// A loop's elements run in order, each string's `include` after the
/// previous one's: `[Single, LoopTwoHost, LoopTwoY, LoopTwoX]`, so `label`
/// is LoopTwoY's (#2278).
#[test]
fn a_class_eval_loops_elements_include_in_order() {
    let host = ("loop_two_host", "module LoopTwoHost\n  def loop_two_host_own\n    \"own\"\n  end\n\n  %w[LoopTwoX LoopTwoY].each { |m| class_eval \"include #{m}\" }\nend\n");
    let x = labelled("loop_two_x", "LoopTwoX", "loop x");
    let y = labelled("loop_two_y", "LoopTwoY", "loop y");
    single_case(&[(x.0.as_str(), x.1.as_str()), (y.0.as_str(), y.1.as_str()), host], "  include LoopTwoHost\n", "label", "loop y");
}

/// One string's `include` statements, `;`-separated, run in order: the
/// last, the host's nested `Leaf`, is nearest (#2278).
#[test]
fn a_class_eval_loop_strings_include_statements_run_in_order() {
    let host = (
        "loop_five_host",
        "module LoopFiveHost\n  def loop_five_host_own\n    \"own\"\n  end\n\n  module Leaf\n    def label\n      \"five leaf\"\n    end\n  end\n\n  %w[x].each { |m| class_eval \"include LoopFiveA; include LoopFiveB; include LoopFiveC; include LoopFiveD; include Leaf\" }\nend\n",
    );
    let mods: Vec<(String, String)> = ["a", "b", "c", "d"]
        .iter()
        .map(|n| labelled(&format!("loop_five_{n}"), &format!("LoopFive{}", n.to_uppercase()), &format!("five {n}")))
        .collect();
    let mut files: Vec<(&str, &str)> = mods.iter().map(|(f, s)| (f.as_str(), s.as_str())).collect();
    files.push(host);
    single_case(&files, "  include LoopFiveHost\n", "label", "five leaf");
}

/// Two `include` lines in one element's string are two statements, run in
/// order: LoopLinesB is nearest (#2278).
#[test]
fn a_class_eval_loop_strings_include_lines_are_two_statements() {
    let host = ("loop_lines_host", "module LoopLinesHost\n  def loop_lines_host_own\n    \"own\"\n  end\n\n  %w[x].each { |m| class_eval \"include LoopLinesA\\ninclude LoopLinesB\" }\nend\n");
    let a = labelled("loop_lines_a", "LoopLinesA", "lines a");
    let b = labelled("loop_lines_b", "LoopLinesB", "lines b");
    single_case(&[(a.0.as_str(), a.1.as_str()), (b.0.as_str(), b.1.as_str()), host], "  include LoopLinesHost\n", "label", "lines b");
}

/// `include A, B` in a loop's string stays one statement: Ruby includes
/// its arguments last first, so LoopCommaA is nearest (#2278).
#[test]
fn a_class_eval_loop_strings_include_of_two_modules_stays_one_statement() {
    let host = ("loop_comma_host", "module LoopCommaHost\n  def loop_comma_host_own\n    \"own\"\n  end\n\n  %w[x].each { |m| class_eval \"include LoopCommaA, LoopCommaB\" }\nend\n");
    let a = labelled("loop_comma_a", "LoopCommaA", "comma a");
    let b = labelled("loop_comma_b", "LoopCommaB", "comma b");
    single_case(&[(a.0.as_str(), a.1.as_str()), (b.0.as_str(), b.1.as_str()), host], "  include LoopCommaHost\n", "label", "comma a");
}

/// The Ruby emit writes a loop's two `include` statements as two lines in
/// the order they ran, not as one `include LoopTwoX, LoopTwoY`, which
/// Ruby would run last first (#2278).
#[test]
fn the_ruby_emit_writes_a_loops_include_statements_as_two_lines() {
    let host = ("loop_two_host", "module LoopTwoHost\n  def loop_two_host_own\n    \"own\"\n  end\n\n  %w[LoopTwoX LoopTwoY].each { |m| class_eval \"include #{m}\" }\nend\n");
    let x = labelled("loop_two_x", "LoopTwoX", "loop x");
    let y = labelled("loop_two_y", "LoopTwoY", "loop y");
    let (emitted, errors) = single_app(&[(x.0.as_str(), x.1.as_str()), (y.0.as_str(), y.1.as_str()), host], "  include LoopTwoHost\n", "label").emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let path = emitted.join("app/models/loop_two_host.rb");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(text.contains("  include LoopTwoX\n  include LoopTwoY\n"), "{text}");
}

/// A loop host whose includes are filtered afterwards without their spans
/// (`included_extend` drops the include of a hook that only extends its
/// includer): the class reads its include statements as main does, one per
/// module, not from a record out of step with them (#2278).
#[test]
fn a_loop_hosts_include_filtered_alone_falls_back_to_the_span_reading() {
    let host = (
        "loop_filter_host",
        "module LoopFilterHost\n  def loop_filter_host_own\n    \"own\"\n  end\n\n  %w[LoopFilterHook LoopFilterX LoopFilterY].each { |m| class_eval \"include #{m}\" }\nend\n",
    );
    let hook = ("loop_filter_hook", "module LoopFilterHook\n  def self.included(base)\n    base.instance_eval { extend LoopFilterMethods }\n  end\nend\n");
    let methods = ("loop_filter_methods", "module LoopFilterMethods\n  def greeting\n    \"hi\"\n  end\nend\n");
    let x = labelled("loop_filter_x", "LoopFilterX", "filter x");
    let y = labelled("loop_filter_y", "LoopFilterY", "filter y");
    let files = [hook, methods, (x.0.as_str(), x.1.as_str()), (y.0.as_str(), y.1.as_str()), host];
    let mut tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = std::collections::HashMap::new();
    for (file, source) in &files {
        tree.insert(format!("app/controllers/concerns/{file}.rb").into(), source.as_bytes().to_vec());
    }
    let app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
    let host_class = app.library_classes.iter().find(|c| c.name.0.as_str() == "LoopFilterHost").expect("LoopFilterHost");
    let includes: Vec<&str> = host_class.includes.iter().map(|i| i.0.as_str()).collect();
    assert_eq!(includes, ["LoopFilterX", "LoopFilterY"], "the hook's include is filtered out");
    single_case(&files, "  include LoopFilterHost\n", "label", "filter y");
}


/// An `alias_method` in a loop string naming a `def` the body writes after
/// the loop gives the includer no `label`, as before. Ruby raises NameError
/// at the loop, since `later` isn't defined yet (#2278).
#[test]
fn a_loops_alias_method_of_a_later_def_copies_nothing() {
    let source = "module AliasLaterHost\n  extend ActiveSupport::Concern\n\n  %w[x].each { |m| class_eval \"alias_method :label, :later\" }\n\n  def later\n    \"late\"\n  end\nend\n";
    let controller = emitted_controller(&[("alias_later_host", source)], "  include AliasLaterHost\n", BuildTarget::Ruby);
    assert!(!controller.contains("def label"), "{controller}");
}

/// The same `alias_method` in a plain module's loop string copies its `def`
/// (#2278).
#[test]
fn a_plain_modules_loop_alias_method_copies_its_def() {
    let source = "module AliasPlainHost\n  def value\n    \"plain real\"\n  end\n\n  %w[x].each { |m| class_eval \"alias_method :label, :value\" }\nend\n";
    single_case(&[("alias_plain_host", source)], "  include AliasPlainHost\n", "label", "plain real");
}

/// A concern's loop string aliasing a `def` only its `included do` writes
/// copies nothing: that `def` is the includer's, not the concern's, and Ruby
/// raises NameError at the loop (#2278).
#[test]
fn a_loops_alias_method_of_a_hook_def_copies_nothing() {
    let source = "module AliasHookOnlyHost\n  extend ActiveSupport::Concern\n\n  included do\n    def hooked\n      \"hook\"\n    end\n  end\n\n  %w[x].each { |m| class_eval \"alias_method :label, :hooked\" }\nend\n";
    let controller = emitted_controller(&[("alias_hook_only_host", source)], "  include AliasHookOnlyHost\n", BuildTarget::Ruby);
    assert!(!controller.contains("def label"), "{controller}");
}

/// An `alias_method` in a loop string's `class << self` is the module's own
/// singleton alias: the includer gets no `label` (#2278).
#[test]
fn a_loops_singleton_alias_method_gives_the_includer_nothing() {
    let source = "module AliasSingletonHost\n  extend ActiveSupport::Concern\n\n  def value\n    \"instance\"\n  end\n\n  def self.value\n    \"module\"\n  end\n\n  %w[x].each { |m| class_eval \"class << self\\n  alias_method :label, :value\\nend\" }\nend\n";
    let controller = emitted_controller(&[("alias_singleton_host", source)], "  include AliasSingletonHost\n", BuildTarget::Ruby);
    assert!(!controller.contains("def label"), "{controller}");
}

/// A second loop's `alias_method` copies the body's `def value` written
/// after the first loop, not a copy the first loop made of that name
/// (#2278).
#[test]
fn a_second_loops_alias_method_copies_the_bodys_later_def() {
    let source = "module AliasTwoLoopsHost\n  extend ActiveSupport::Concern\n\n  def seed\n    \"first\"\n  end\n\n  %w[x].each { |m| class_eval \"alias_method :value, :seed\" }\n\n  def value\n    \"second\"\n  end\n\n  %w[y].each { |m| class_eval \"alias_method :label, :value\" }\nend\n";
    single_case(&[("alias_two_loops_host", source)], "  include AliasTwoLoopsHost\n", "label", "second");
}

/// A `def` the loop string writes after its `alias_method` replaces the
/// alias, as Ruby runs them in order (#2278).
#[test]
fn a_loop_strings_def_after_its_alias_method_replaces_it() {
    let source = "module AliasThenDefHost\n  extend ActiveSupport::Concern\n\n  def value\n    \"old\"\n  end\n\n  %w[x].each { |m| class_eval \"alias_method :label, :value\\ndef label\\n  \\\"new\\\"\\nend\" }\nend\n";
    single_case(&[("alias_then_def_host", source)], "  include AliasThenDefHost\n", "label", "new");
}

/// A loop string's `def label` written before its own `alias_method :label,
/// :seed`: the alias runs last and replaces the `def`, as Ruby runs the
/// string top to bottom (#2410).
#[test]
fn a_loop_strings_alias_method_after_its_def_replaces_it() {
    let source = "module DefThenAliasHost\n  extend ActiveSupport::Concern\n\n  def seed\n    \"seed\"\n  end\n\n  %w[x].each { |m| class_eval \"def label\\n  \\\"string\\\"\\nend\\nalias_method :label, :seed\" }\nend\n";
    single_case(&[("def_then_alias_host", source)], "  include DefThenAliasHost\n", "label", "seed");
}

/// A loop string's `attr_reader :label` after its own `alias_method
/// :label, :seed` replaces the alias, as Ruby runs the string top to
/// bottom, even when the string declared the reader before the alias too
/// (#2410).
#[test]
fn a_loop_strings_reader_after_its_alias_method_replaces_it() {
    let source = "module ReaderAliasReaderHost\n  extend ActiveSupport::Concern\n\n  def seed\n    \"seed\"\n  end\n\n  def remember_label\n    @label = \"ivar\"\n  end\n\n  %w[x].each { |m| class_eval \"attr_reader :label\\nalias_method :label, :seed\\nattr_reader :label\" }\nend\n";
    let controller = emitted_controller(&[("reader_alias_reader_host", source)], "  include ReaderAliasReaderHost\n", BuildTarget::Ruby);
    // `label` reads the ivar: an `attr_reader`, or a `def label` whose body is `@label`, not a copy of `seed`.
    let reader = controller.lines().any(|line| line.trim_start().starts_with("attr_reader") && line.contains(":label"));
    let def_reads_ivar = controller
        .split("def label")
        .skip(1)
        .any(|rest| rest.split("\n  end").next().is_some_and(|body| body.contains("@label") && !body.contains("\"seed\"")));
    assert!(reader || def_reads_ivar, "{controller}");
}

/// A loop string's `public def label` after its `alias_method :label,
/// :seed` replaces the copy, as a bare `def` does (#2410).
#[test]
fn a_loop_strings_visibility_wrapped_def_after_its_alias_method_replaces_it() {
    let source = "module WrappedDefAfterAliasHost\n  extend ActiveSupport::Concern\n\n  def seed\n    \"seed\"\n  end\n\n  %w[x].each { |m| class_eval \"def label\\n  \\\"before\\\"\\nend\\nalias_method :label, :seed\\npublic def label\\n  \\\"after\\\"\\nend\" }\nend\n";
    single_case(&[("wrapped_def_after_alias_host", source)], "  include WrappedDefAfterAliasHost\n", "label", "after");
}

/// `label` reads the ivar: an `attr_reader`, or a `def label` whose body is `@label`, not a copy of `seed`.
fn label_reads_the_ivar(controller: &str) -> bool {
    let reader = controller.lines().any(|line| line.trim_start().starts_with("attr_reader") && line.contains(":label"));
    let def_reads_ivar = controller
        .split("def label")
        .skip(1)
        .any(|rest| rest.split("\n  end").next().is_some_and(|body| body.contains("@label") && !body.contains("\"seed\"")));
    reader || def_reads_ivar
}

/// A loop string's `self.attr_reader :label` after its `alias_method`
/// replaces the copy, as a bare `attr_reader` does (#2410).
#[test]
fn a_loop_strings_self_reader_after_its_alias_method_replaces_it() {
    let source = "module SelfReaderAfterAliasHost\n  extend ActiveSupport::Concern\n\n  def seed\n    \"seed\"\n  end\n\n  def remember_label\n    @label = \"ivar\"\n  end\n\n  %w[x].each { |m| class_eval \"attr_reader :label\\nalias_method :label, :seed\\nself.attr_reader :label\" }\nend\n";
    let controller = emitted_controller(&[("self_reader_after_alias_host", source)], "  include SelfReaderAfterAliasHost\n", BuildTarget::Ruby);
    assert!(label_reads_the_ivar(&controller), "{controller}");
}

/// A loop string's `attr_reader *READERS` after its `alias_method` may
/// define `label`: the copy doesn't stand over it (#2410).
#[test]
fn a_loop_strings_splat_reader_after_its_alias_method_replaces_it() {
    let source = "module SplatReaderAfterAliasHost\n  extend ActiveSupport::Concern\n\n  def seed\n    \"seed\"\n  end\n\n  def remember_label\n    @label = \"ivar\"\n  end\n\n  %w[x].each { |m| class_eval \"READERS = [:label]\\nattr_reader :label\\nalias_method :label, :seed\\nattr_reader *READERS\" }\nend\n";
    let controller = emitted_controller(&[("splat_reader_after_alias_host", source)], "  include SplatReaderAfterAliasHost\n", BuildTarget::Ruby);
    assert!(label_reads_the_ivar(&controller), "{controller}");
}

/// A loop string's `def label` inside a met `with_minimum_ruby` gate
/// after its `alias_method :label, :seed` replaces the copy, as the walk
/// unwraps the gate (#2410).
#[test]
fn a_loop_strings_version_gated_def_after_its_alias_method_replaces_it() {
    let source = "module GatedDefAfterAliasHost\n  extend ActiveSupport::Concern\n\n  def seed\n    \"seed\"\n  end\n\n  %w[x].each { |m| class_eval \"def label\\n  \\\"before\\\"\\nend\\nalias_method :label, :seed\\nwith_minimum_ruby(\\\"2.6\\\") do\\n  def label\\n    \\\"after\\\"\\n  end\\nend\" }\nend\n";
    single_case(&[("gated_def_after_alias_host", source)], "  include GatedDefAfterAliasHost\n", "label", "after");
}

/// A loop string's `def *(other)` after its `alias_method :label, :seed`
/// defines `*`, not `label`: the copy stands (#2410).
#[test]
fn a_loop_strings_star_operator_def_after_its_alias_method_keeps_the_copy() {
    let source = "module StarDefAfterAliasHost\n  extend ActiveSupport::Concern\n\n  def seed\n    \"seed\"\n  end\n\n  %w[x].each { |m| class_eval \"def label\\n  \\\"before\\\"\\nend\\nalias_method :label, :seed\\ndef *(other)\\n  other\\nend\" }\nend\n";
    single_case(&[("star_def_after_alias_host", source)], "  include StarDefAfterAliasHost\n", "label", "seed");
}

/// A loop string's `mattr_reader :label` after its `alias_method :label,
/// :seed` may define `label`: the copy doesn't stand over it. (Main refuses
/// the string's `label`; that refusal is accepted here too.) (#2410)
#[test]
fn a_loop_strings_mattr_reader_after_its_alias_method_keeps_no_copy() {
    let source = "module MattrAfterAliasHost\n  extend ActiveSupport::Concern\n\n  def seed\n    \"seed\"\n  end\n\n  %w[x].each { |m| class_eval \"mattr_reader :label\\nalias_method :label, :seed\\nmattr_reader :label\" }\nend\n";
    let (emitted, errors) = single_app(&[("mattr_after_alias_host", source)], "  include MattrAfterAliasHost\n", "label").emit(BuildTarget::Ruby);
    if !errors.is_empty() {
        return;
    }
    let controller = std::fs::read_to_string(emitted.join("app/controllers/single_controller.rb")).expect("the controller");
    let copies_seed = controller.split("def label").skip(1).any(|rest| rest.split("\n  end").next().is_some_and(|body| body.contains("\"seed\"")));
    assert!(!copies_seed, "{controller}");
}

/// A loop string that defines `seed` itself before its `alias_method
/// :label, :seed`: the alias copies the string's `seed`, not the body's
/// (#2410).
#[test]
fn a_loop_strings_alias_method_of_its_own_def_copies_the_strings_def() {
    let source = "module OwnSeedHost\n  extend ActiveSupport::Concern\n\n  def seed\n    \"body seed\"\n  end\n\n  %w[x].each { |m| class_eval \"def label\\n  \\\"string\\\"\\nend\\ndef seed\\n  \\\"string seed\\\"\\nend\\nalias_method :label, :seed\" }\nend\n";
    single_case(&[("own_seed_host", source)], "  include OwnSeedHost\n", "label", "string seed");
}

/// The same in a plain module (#2410).
#[test]
fn a_plain_modules_loop_string_alias_method_after_its_def_replaces_it() {
    let source = "module DefThenAliasPlainHost\n  def seed\n    \"plain seed\"\n  end\n\n  %w[x].each { |m| class_eval \"def label\\n  \\\"string\\\"\\nend\\nalias_method :label, :seed\" }\nend\n";
    single_case(&[("def_then_alias_plain_host", source)], "  include DefThenAliasPlainHost\n", "label", "plain seed");
}

/// A body `def label` written before the loop: the loop's `alias_method
/// :label, :value` replaces it, as Ruby runs the alias later (#2278).
#[test]
fn a_loops_alias_method_replaces_a_bodys_earlier_def() {
    let source = "module AliasTakenHost\n  extend ActiveSupport::Concern\n\n  def label\n    \"body\"\n  end\n\n  def value\n    \"real\"\n  end\n\n  %w[x].each { |m| class_eval \"alias_method :label, :value\" }\nend\n";
    single_case(&[("alias_taken_host", source)], "  include AliasTakenHost\n", "label", "real");
}

/// A body `def label` written after the loop replaces the loop's
/// `alias_method :label, :value` in Ruby, so it stands (#2278).
#[test]
fn a_bodys_def_after_the_loop_replaces_its_alias_method() {
    let source = "module AliasLaterDefHost\n  extend ActiveSupport::Concern\n\n  def value\n    \"real\"\n  end\n\n  %w[x].each { |m| class_eval \"alias_method :label, :value\" }\n\n  def label\n    \"later\"\n  end\nend\n";
    single_case(&[("alias_later_def_host", source)], "  include AliasLaterDefHost\n", "label", "later");
}

/// An `alias_method` in a loop string's `class_methods do` is the class
/// side's, not the concern's: it doesn't copy the concern's instance
/// `value`, so the includer's instances get no `label` (#2278). Ruby raises
/// NameError at the loop, as the class side has no `value`; the includer
/// has no `label` as before.
#[test]
fn a_loops_class_methods_alias_method_gives_the_includers_instances_nothing() {
    let source = "module AliasClassMethodsHost\n  extend ActiveSupport::Concern\n\n  def value\n    \"instance\"\n  end\n\n  %w[x].each { |m| class_eval \"class_methods do\\n  alias_method :label, :value\\nend\" }\nend\n";
    let controller = emitted_controller(&[("alias_class_methods_host", source)], "  include AliasClassMethodsHost\n", BuildTarget::Ruby);
    assert!(!controller.contains("def label"), "{controller}");
}

/// The same `alias_method` in a module the loop string nests is that
/// module's (#2278).
#[test]
fn a_loops_nested_module_alias_method_gives_the_includers_instances_nothing() {
    let source = "module AliasNestedModuleHost\n  extend ActiveSupport::Concern\n\n  def value\n    \"instance\"\n  end\n\n  %w[x].each { |m| class_eval \"module Helpers\\n  alias_method :label, :value\\nend\" }\nend\n";
    let controller = emitted_controller(&[("alias_nested_module_host", source)], "  include AliasNestedModuleHost\n", BuildTarget::Ruby);
    assert!(!controller.contains("def label"), "{controller}");
}

/// One loop's elements alias `label` in turn: the second element's copy
/// replaces the first's, as Ruby runs them in order (#2278).
#[test]
fn a_loops_second_element_alias_method_replaces_the_firsts() {
    let source = "module AliasTwoElementsHost\n  extend ActiveSupport::Concern\n\n  def first\n    \"first\"\n  end\n\n  def second\n    \"second\"\n  end\n\n  %w[first second].each { |m| class_eval \"alias_method :label, :#{m}\" }\nend\n";
    single_case(&[("alias_two_elements_host", source)], "  include AliasTwoElementsHost\n", "label", "second");
}

/// The same in a plain module (#2278).
#[test]
fn a_plain_modules_second_element_alias_method_replaces_the_firsts() {
    let source = "module AliasTwoElementsPlainHost\n  def first\n    \"plain first\"\n  end\n\n  def second\n    \"plain second\"\n  end\n\n  %w[first second].each { |m| class_eval \"alias_method :label, :#{m}\" }\nend\n";
    single_case(&[("alias_two_elements_plain_host", source)], "  include AliasTwoElementsPlainHost\n", "label", "plain second");
}

/// A loop's string that runs its own `class_eval` loop: the inner loop's
/// `include` statements run in order, so NestPlainB is nearest (#2278).
#[test]
fn a_nested_class_eval_loops_include_statements_run_in_order() {
    let host = (
        "nest_plain_host",
        "module NestPlainHost\n  def nest_plain_host_own\n    \"own\"\n  end\n\n  [:once].each { |u| class_eval '%w[NestPlainA NestPlainB].each { |name| class_eval \"include #{name}\" }' }\nend\n",
    );
    let a = labelled("nest_plain_a", "NestPlainA", "nest a");
    let b = labelled("nest_plain_b", "NestPlainB", "nest b");
    single_case(&[(a.0.as_str(), a.1.as_str()), (b.0.as_str(), b.1.as_str()), host], "  include NestPlainHost\n", "label", "nest b");
}

/// The same nested loop in a concern's body, whose strings are walked with
/// the concern's own names (#2278).
#[test]
fn a_concerns_nested_class_eval_loops_include_statements_run_in_order() {
    let host = (
        "nest_concern_host",
        "module NestConcernHost\n  extend ActiveSupport::Concern\n\n  def nest_concern_host_own\n    \"own\"\n  end\n\n  [:once].each { |u| class_eval '%w[NestConcernA NestConcernB].each { |name| class_eval \"include #{name}\" }' }\nend\n",
    );
    let a = labelled("nest_concern_a", "NestConcernA", "concern a");
    let b = labelled("nest_concern_b", "NestConcernB", "concern b");
    single_case(&[(a.0.as_str(), a.1.as_str()), (b.0.as_str(), b.1.as_str()), host], "  include NestConcernHost\n", "label", "concern b");
}

/// A nested loop's `include A, B` stays one statement: Ruby includes its
/// arguments last first, so NestCommaA is nearest (#2278).
#[test]
fn a_nested_class_eval_loops_include_of_two_modules_stays_one_statement() {
    let host = (
        "nest_comma_host",
        "module NestCommaHost\n  def nest_comma_host_own\n    \"own\"\n  end\n\n  [:once].each { |u| class_eval '%w[x].each { |m| class_eval \"include NestCommaA, NestCommaB\" }' }\nend\n",
    );
    let a = labelled("nest_comma_a", "NestCommaA", "comma a");
    let b = labelled("nest_comma_b", "NestCommaB", "comma b");
    single_case(&[(a.0.as_str(), a.1.as_str()), (b.0.as_str(), b.1.as_str()), host], "  include NestCommaHost\n", "label", "comma a");
}

/// A concern's `included do` that defines `def self.label` runs on the
/// includer: the controller's class has `label` (#2278).
#[test]
fn an_included_hooks_class_method_is_the_includers() {
    let source = "module ClassHookDirectHost\n  extend ActiveSupport::Concern\n\n  included do\n    def self.label\n      \"class hooked\"\n    end\n  end\nend\n";
    single_case(&[("class_hook_direct_host", source)], "  include ClassHookDirectHost\n", "self.class.label", "class hooked");
}

/// The same `included do` written by a `class_eval` loop's string (#2278).
#[test]
fn a_loop_strings_included_class_method_is_the_includers() {
    let source = "module ClassHookLoopHost\n  extend ActiveSupport::Concern\n\n  %w[x].each { |m| class_eval \"included do\\n  def self.label\\n    \\\"class hooked\\\"\\n  end\\nend\" }\nend\n";
    single_case(&[("class_hook_loop_host", source)], "  include ClassHookLoopHost\n", "self.class.label", "class hooked");
    assert!(splices_class_label(&[("class_hook_loop_host", source)], "  include ClassHookLoopHost\n", BuildTarget::Ruby));
}

/// The loop string's `included do` that opens `class << self`: its `def`
/// is the includer's class method too (#2278).
#[test]
fn a_loop_strings_included_singleton_class_method_is_the_includers() {
    let source = "module ClassHookSingletonLoopHost\n  extend ActiveSupport::Concern\n\n  %w[x].each { |m| class_eval \"included do\\n  class << self\\n    def label\\n      \\\"singleton hooked\\\"\\n    end\\n  end\\nend\" }\nend\n";
    single_case(&[("class_hook_singleton_loop_host", source)], "  include ClassHookSingletonLoopHost\n", "self.class.label", "singleton hooked");
}

/// A `def self.label` at the loop string's own top level is the module's:
/// the includer's class gets no `label` (#2278).
#[test]
fn a_loop_strings_own_class_method_is_not_the_includers() {
    let source = "module ClassOwnLoopHost\n  extend ActiveSupport::Concern\n\n  %w[x].each { |m| class_eval \"def self.label\\n  \\\"module own\\\"\\nend\" }\nend\n";
    assert!(!splices_class_label(&[("class_own_loop_host", source)], "  include ClassOwnLoopHost\n", BuildTarget::Ruby));
}

/// The same where the loop string also defines `included_items` and writes
/// no `included do`: the name is not a hook, so the includer's class still
/// gets no `label` (#2278).
#[test]
fn a_loop_strings_included_named_def_is_not_a_hook() {
    let source = "module ClassIncludedNameLoopHost\n  extend ActiveSupport::Concern\n\n  %w[x].each { |m| class_eval \"def self.label\\n  \\\"module own\\\"\\nend\\n\\ndef included_items\\n  []\\nend\" }\nend\n";
    assert!(!splices_class_label(&[("class_included_name_loop_host", source)], "  include ClassIncludedNameLoopHost\n", BuildTarget::Ruby));
}

const DEFAULT_CONST: (&str, &str) = ("default_const", "module DefaultConst\n  extend ActiveSupport::Concern\n\n  VALUE = \"concern\"\n\n  def value(arg = VALUE)\n    arg\n  end\n\n  def keyword_value(arg: VALUE)\n    arg\n  end\nend\n");

/// A concern method's default names the concern's constant: Ruby evaluates
/// it in the method's lexical scope, so the includer's own `VALUE` doesn't
/// answer, and `value` is `"concern"` (#2614).
#[test]
fn a_spliced_methods_default_reads_the_concerns_constant() {
    single_case(&[DEFAULT_CONST], "  VALUE = \"controller\"\n\n  include DefaultConst\n", "value", "concern");
}

/// The same for a keyword's default (#2614).
#[test]
fn a_spliced_methods_keyword_default_reads_the_concerns_constant() {
    single_case(&[DEFAULT_CONST], "  VALUE = \"controller\"\n\n  include DefaultConst\n", "keyword_value", "concern");
}

/// The same concern included into a model whose own `VALUE` is `"model"`:
/// Ruby 4.0.7 gives `"concern"` for both defaults (#2614).
#[test]
fn a_models_concern_methods_defaults_read_the_concerns_constant() {
    emit_and_run::real_blog()
        .write("app/models/concerns/default_model_const.rb", "module DefaultModelConst\n  extend ActiveSupport::Concern\n\n  VALUE = \"concern\"\n\n  def value(arg = VALUE)\n    arg\n  end\n\n  def keyword_value(arg: VALUE)\n    arg\n  end\nend\n")
        .edit("app/models/article.rb", "  validates :title, presence: true", "  VALUE = \"model\"\n\n  include DefaultModelConst\n\n  validates :title, presence: true")
        .run_ruby(r#"
got = [Article.new.value, Article.new.keyword_value]
raise "got #{got.inspect}, want [\"concern\", \"concern\"]" unless got == ["concern", "concern"]
puts "model defaults passed"
"#)
        .assert_passes();
}

const DEFAULT_SHADOW: (&str, &str) = (
    "default_shadow",
    "module DefaultShadow\n  extend ActiveSupport::Concern\n\n  VALUE = \"concern\"\n\n  def value(arg = VALUE)\n    arg\n  end\n\n  def keyword_value(arg: VALUE)\n    arg\n  end\n\n  def body_value\n    VALUE\n  end\nend\n",
);
const SHADOW_OTHER: (&str, &str) = ("shadow_other", "class ShadowOther\n  VALUE = \"other\"\nend\n");
const SHADOWING_INCLUDER: &str = "  DefaultShadow = ShadowOther\n\n  include ::DefaultShadow\n";

/// The includer's own constant named like the concern (`DefaultShadow = ShadowOther`): the concern's default still
/// reads the concern's `VALUE`, `"concern"` (#2614).
#[test]
fn a_spliced_methods_default_reads_the_concerns_constant_past_an_includer_constant_of_its_name() {
    single_case(&[DEFAULT_SHADOW, SHADOW_OTHER], SHADOWING_INCLUDER, "value", "concern");
}

/// The same for a keyword's default (#2614).
#[test]
fn a_spliced_methods_keyword_default_reads_the_concerns_constant_past_an_includer_constant_of_its_name() {
    single_case(&[DEFAULT_SHADOW, SHADOW_OTHER], SHADOWING_INCLUDER, "keyword_value", "concern");
}

/// The same for the method's body (#2614).
#[test]
fn a_spliced_methods_body_reads_the_concerns_constant_past_an_includer_constant_of_its_name() {
    single_case(&[DEFAULT_SHADOW, SHADOW_OTHER], SHADOWING_INCLUDER, "body_value", "concern");
}

const DEFAULT_ALIAS_CONST: (&str, &str) = (
    "default_alias_const",
    "module DefaultAliasConst\n  extend ActiveSupport::Concern\n\n  VALUE = \"concern\"\n\n  def value(arg = VALUE)\n    arg\n  end\n\n  def keyword_value(arg: VALUE)\n    arg\n  end\n\n  included do\n    alias_method :label, :value\n    alias_method :keyword_label, :keyword_value\n  end\nend\n",
);

/// The copy an included hook's `alias_method` makes of a concern method whose
/// default names the concern's constant: Ruby reads it in the def's lexical
/// scope, so `label` is `"concern"`, not the includer's `"controller"` (#2614).
#[test]
fn a_hook_alias_copys_default_reads_the_concerns_constant() {
    single_case(&[DEFAULT_ALIAS_CONST], "  VALUE = \"controller\"\n\n  include DefaultAliasConst\n", "label", "concern");
}

/// The same for a keyword's default (#2614).
#[test]
fn a_hook_alias_copys_keyword_default_reads_the_concerns_constant() {
    single_case(&[DEFAULT_ALIAS_CONST], "  VALUE = \"controller\"\n\n  include DefaultAliasConst\n", "keyword_label", "concern");
}

/// A concern's `included do` that aliases the concern's own method: the hook
/// runs `alias_method` on the includer, which has `value` from the concern
/// already, so `label` is `"real"` (#2349).
#[test]
fn an_included_hooks_alias_method_copies_the_concerns_def() {
    let source = "module HookAliasHost\n  extend ActiveSupport::Concern\n\n  def value\n    \"real\"\n  end\n\n  included do\n    alias_method :label, :value\n  end\nend\n";
    single_case(&[("hook_alias_host", source)], "  include HookAliasHost\n", "label", "real");
}

/// The same hook in a module that writes `self.extend ActiveSupport::Concern`,
/// the same `extend` on the module: Ruby's `label` is `"self real"` (#2424).
#[test]
fn a_self_extend_concerns_included_alias_method_copies_its_def() {
    let source = "module SelfExtendHookHost\n  self.extend ActiveSupport::Concern\n\n  def value\n    \"self real\"\n  end\n\n  included do\n    alias_method :label, :value\n  end\nend\n";
    single_case(&[("self_extend_hook_host", source)], "  include SelfExtendHookHost\n", "label", "self real");
}

/// `self.extend ::ActiveSupport::Concern`, from the root: Ruby's `label` is
/// `"self root real"` (#2424).
#[test]
fn a_self_extend_root_concerns_included_alias_method_copies_its_def() {
    let source = "module SelfExtendRootHookHost\n  self.extend ::ActiveSupport::Concern\n\n  def value\n    \"self root real\"\n  end\n\n  included do\n    alias_method :label, :value\n  end\nend\n";
    single_case(&[("self_extend_root_hook_host", source)], "  include SelfExtendRootHookHost\n", "label", "self root real");
}

/// The same `included do` written by a `class_eval` loop's string (#2420).
#[test]
fn a_loop_strings_included_alias_method_reaches_the_includer() {
    let source = "module HookAliasLoopHost\n  extend ActiveSupport::Concern\n\n  def value\n    \"loop real\"\n  end\n\n  %w[x].each { |m| class_eval \"included do\\n  alias_method :label, :value\\nend\" }\nend\n";
    single_case(&[("hook_alias_loop_host", source)], "  include HookAliasLoopHost\n", "label", "loop real");
}

/// The string's hook defines `other` and then aliases it: the copy is that
/// def's, and the includer's later `other` leaves it (#2420).
#[test]
fn a_loop_strings_included_alias_method_copies_the_hooks_def_above_it() {
    let source = "module HookAliasLoopDef\n  extend ActiveSupport::Concern\n\n  %w[x].each { |m| class_eval \"included do\\n  def unrelated\\n    1\\n  end\\n  def other\\n    \\\"hook\\\"\\n  end\\n  alias_method :label, :other\\nend\" }\nend\n";
    single_case(&[("hook_alias_loop_def", source)], "  include HookAliasLoopDef\n\n  def other\n    \"own\"\n  end\n", "label", "hook");
}

/// The string's hook defines `value` again below the alias, which copied
/// the first (#2420).
#[test]
fn a_loop_strings_included_alias_method_copies_the_def_standing_at_its_line() {
    let source = "module HookAliasLoopTwice\n  extend ActiveSupport::Concern\n\n  %w[x].each { |m| class_eval \"included do\\n  def value\\n    \\\"early\\\"\\n  end\\n  alias_method :label, :value\\n  def value\\n    \\\"late\\\"\\n  end\\nend\" }\nend\n";
    single_case(&[("hook_alias_loop_twice", source)], "  include HookAliasLoopTwice\n", "label", "early");
}

/// A string's `attr_reader` splat of a constant that names only `other`
/// leaves its alias of `label` standing (#2426).
#[test]
fn a_loop_strings_reader_splat_of_another_name_keeps_its_alias() {
    let source = "module LoopAliasSplat\n  extend ActiveSupport::Concern\n\n  def seed\n    \"seed\"\n  end\n\n  %w[x].each { |m| class_eval \"READERS = [:other]\\ndef label\\n  \\\"before\\\"\\nend\\nalias_method :label, :seed\\nattr_reader *READERS\" }\nend\n";
    single_case(&[("loop_alias_splat", source)], "  include LoopAliasSplat\n", "label", "seed");
}

/// A hook's `alias_method` of a method nobody defines: Ruby raises
/// NameError when the module is included. The includer has no `label`,
/// as before (#2349).
#[test]
fn an_included_hooks_alias_method_of_a_missing_method_gives_nothing() {
    let source = "module HookAliasMissingHost\n  extend ActiveSupport::Concern\n\n  def value\n    \"real\"\n  end\n\n  included do\n    alias_method :label, :missing\n  end\nend\n";
    let controller = emitted_controller(&[("hook_alias_missing_host", source)], "  include HookAliasMissingHost\n", BuildTarget::Ruby);
    assert!(!controller.contains("def label"), "{controller}");
}

/// The includer's own `value`, written before the `include`, is the one
/// the hook aliases: `label` is `"own"` (#2349).
#[test]
fn an_included_hooks_alias_method_copies_the_includers_earlier_def() {
    let source = "module HookAliasOwnHost\n  extend ActiveSupport::Concern\n\n  def value\n    \"real\"\n  end\n\n  included do\n    alias_method :label, :value\n  end\nend\n";
    single_case(&[("hook_alias_own_host", source)], "  def value\n    \"own\"\n  end\n\n  include HookAliasOwnHost\n", "label", "own");
}

/// The includer's own `value`, written after the `include`, comes after the
/// hook's alias, which has copied the concern's: `label` is `"real"` (#2425).
#[test]
fn an_included_hooks_alias_method_copies_the_concerns_def_under_the_includers_later_def() {
    let source = "module HookAliasLaterHost\n  extend ActiveSupport::Concern\n\n  def value\n    \"real\"\n  end\n\n  included do\n    alias_method :label, :value\n  end\nend\n";
    single_case(&[("hook_alias_later_host", source)], "  include HookAliasLaterHost\n\n  def value\n    \"own\"\n  end\n", "label", "real");
}


const HOOK_ALIAS_LABELED: (&str, &str) = ("hook_alias_labeled", "module HookAliasLabeled\n  extend ActiveSupport::Concern\n\n  def value\n    \"real\"\n  end\n\n  included do\n    alias_method :label, :value\n  end\nend\n");
const HOOK_ALIAS_OTHER: (&str, &str) = ("hook_alias_other", "module HookAliasOther\n  def value\n    \"other\"\n  end\nend\n");

/// A module included before the concern defines `value` too: the concern's
/// is nearer when its hook runs, so `label` is `"real"` (#2349).
#[test]
fn an_included_hooks_alias_method_copies_its_def_over_an_earlier_includes() {
    single_case(&[HOOK_ALIAS_LABELED, HOOK_ALIAS_OTHER], "  include HookAliasOther\n  include HookAliasLabeled\n", "label", "real");
}

/// A module included after the concern defines `value`: the hook has
/// copied the concern's by then, so `label` is `"real"` (#2425).
#[test]
fn an_included_hooks_alias_method_copies_its_def_under_a_later_includes() {
    single_case(&[HOOK_ALIAS_LABELED, HOOK_ALIAS_OTHER], "  include HookAliasLabeled\n  include HookAliasOther\n", "label", "real");
}

/// The includer's `alias label other` and then `alias saved label`, ahead of
/// the concern whose hook aliases `label` to its `value`: `saved` took
/// `label` while it was still `other`, so it stays `"own"` (#2425).
#[test]
fn an_alias_of_a_name_an_included_hook_rebinds_keeps_the_earlier_method() {
    single_case(&[HOOK_ALIAS_LABELED], "  def other\n    \"own\"\n  end\n\n  alias label other\n  alias saved label\n\n  include HookAliasLabeled\n", "saved", "own");
}

/// The same, read through `label`: the hook's alias is the last, `"real"` (#2425).
#[test]
fn a_name_an_included_hook_rebinds_after_the_includers_aliases_is_the_hooks() {
    single_case(&[HOOK_ALIAS_LABELED], "  def other\n    \"own\"\n  end\n\n  alias label other\n  alias saved label\n\n  include HookAliasLabeled\n", "label", "real");
}

/// The same aliases with `alias saved label` after the `include`: the hook has
/// rebound `label` by then, so `saved` is the hook's, `"real"` (#2425).
#[test]
fn an_alias_after_the_include_whose_hook_rebinds_the_name_takes_the_hooks() {
    single_case(&[HOOK_ALIAS_LABELED], "  def other\n    \"own\"\n  end\n\n  alias label other\n\n  include HookAliasLabeled\n\n  alias saved label\n", "saved", "real");
}

/// The includer's own `def label`, then the concern whose hook aliases `label`
/// to its `value`: the hook runs later, so `label` is `"real"` (#2425).
#[test]
fn an_included_hooks_alias_method_replaces_the_includers_earlier_def() {
    single_case(&[HOOK_ALIAS_LABELED], "  def label\n    \"old\"\n  end\n\n  include HookAliasLabeled\n", "label", "real");
}

/// The same `def label` with `alias saved label` before the `include`: `saved`
/// took the includer's method, `"old"` (#2425).
#[test]
fn an_alias_of_the_includers_def_a_hook_replaces_keeps_the_def() {
    single_case(&[HOOK_ALIAS_LABELED], "  def label\n    \"old\"\n  end\n\n  alias saved label\n\n  include HookAliasLabeled\n", "saved", "old");
}

/// The same, read through `label`: the hook's, `"real"` (#2425).
#[test]
fn an_included_hooks_alias_method_replaces_the_includers_aliased_def() {
    single_case(&[HOOK_ALIAS_LABELED], "  def label\n    \"old\"\n  end\n\n  alias saved label\n\n  include HookAliasLabeled\n", "label", "real");
}

const HOOK_ALIAS_EARLY: (&str, &str) = (
    "hook_alias_early",
    "module HookAliasEarly\n  extend ActiveSupport::Concern\n\n  included do\n    def value\n      \"early\"\n    end\n\n    alias_method :label, :value\n\n    def value\n      \"late\"\n    end\n  end\nend\n",
);

/// A hook's `alias_method` between two defs of `from` in the same hook copies the earlier def, the one standing at
/// its line; `from` itself ends the later one (#2613).
#[test]
fn an_included_hooks_alias_copies_the_hook_def_standing_at_its_line() {
    single_case(&[HOOK_ALIAS_EARLY], "  include HookAliasEarly\n", "label", "early");
}

/// The same hook: `value` is the later def.
#[test]
fn an_included_hook_def_replaced_later_in_the_hook_leaves_the_later_def() {
    single_case(&[HOOK_ALIAS_EARLY], "  include HookAliasEarly\n", "value", "late");
}

const HOOK_ALIAS_TEMP: (&str, &str) = ("hook_alias_temp", "module HookAliasTemp\n  extend ActiveSupport::Concern\n\n  def alt\n    \"alt\"\n  end\n\n  included do\n    alias_method :temp, :alt\n  end\nend\n");

/// The includer's `attr_reader :label`, then the concern whose hook aliases
/// `label` to its `value`: the hook runs later, so `label` is `"real"` (#2425).
#[test]
fn an_included_hooks_alias_method_replaces_the_includers_earlier_reader() {
    single_case(&[HOOK_ALIAS_LABELED], "  attr_reader :label\n\n  include HookAliasLabeled\n", "label", "real");
}

/// The same reader with `alias saved label` before the include: `label` is
/// still the hook's, `"real"` (#2425).
#[test]
fn an_included_hooks_alias_method_replaces_the_includers_aliased_reader() {
    single_case(&[HOOK_ALIAS_LABELED], "  attr_reader :label\n  alias saved label\n\n  include HookAliasLabeled\n", "label", "real");
}

/// `alias temp label` takes the includer's `def label`; `alias saved temp`,
/// after the include that replaces `label` and before the one that replaces
/// `temp`, takes that same method: `"old"` (#2425).
#[test]
fn an_alias_of_an_alias_of_a_replaced_def_keeps_the_def() {
    single_case(&[HOOK_ALIAS_LABELED, HOOK_ALIAS_TEMP], "  def label\n    \"old\"\n  end\n\n  alias temp label\n\n  include HookAliasLabeled\n\n  alias saved temp\n\n  include HookAliasTemp\n", "saved", "old");
}

/// The includer's own `value`, written between an earlier `include` that
/// defines `value` too and the concern's: the includer's is found first,
/// so `label` is `"own"` (#2425).
#[test]
fn an_included_hooks_alias_method_copies_the_includers_def_over_an_earlier_includes() {
    single_case(&[HOOK_ALIAS_LABELED, HOOK_ALIAS_OTHER], "  include HookAliasOther\n\n  def value\n    \"own\"\n  end\n\n  include HookAliasLabeled\n", "label", "own");
}

/// A module prepended before the `include` is found ahead of the
/// includer's own `value`: `label` is `"pre"` (#2425).
#[test]
fn an_included_hooks_alias_method_copies_a_prepended_def_over_the_includers() {
    let pre = ("hook_alias_pre", "module HookAliasPre\n  def value\n    \"pre\"\n  end\nend\n");
    single_case(&[HOOK_ALIAS_LABELED, pre], "  prepend HookAliasPre\n\n  def value\n    \"own\"\n  end\n\n  include HookAliasLabeled\n", "label", "pre");
}

/// `include HookAliasLabeled, HookAliasOther` includes the second first, so
/// the concern is ahead of it when its hook runs: `label` is `"real"` (#2425).
#[test]
fn an_included_hooks_alias_method_copies_its_def_over_a_same_statement_include() {
    single_case(&[HOOK_ALIAS_LABELED, HOOK_ALIAS_OTHER], "  include HookAliasLabeled, HookAliasOther\n", "label", "real");
}

/// `include HookAliasOther, HookAliasLabeled` includes the concern first:
/// its hook runs before the other module is in, so `label` is `"real"` (#2425).
#[test]
fn an_included_hooks_alias_method_copies_its_def_under_a_same_statement_include() {
    single_case(&[HOOK_ALIAS_LABELED, HOOK_ALIAS_OTHER], "  include HookAliasOther, HookAliasLabeled\n", "label", "real");
}

/// A concern whose hook aliases, reached as another concern's dependency:
/// `include HookAliasOuter` includes `HookAliasInner` first, whose hook runs
/// then, so `label` is `"inner"` (#2425).
#[test]
fn an_included_hooks_alias_method_copies_its_def_from_a_concern_dependency() {
    let inner = ("hook_alias_inner", "module HookAliasInner\n  extend ActiveSupport::Concern\n\n  def value\n    \"inner\"\n  end\n\n  included do\n    alias_method :label, :value\n  end\nend\n");
    let outer = ("hook_alias_outer", "module HookAliasOuter\n  extend ActiveSupport::Concern\n  include HookAliasInner\nend\n");
    single_case(&[inner, outer], "  include HookAliasOuter\n", "label", "inner");
}

/// The controller's own `alias label other`, written before the `include`,
/// is replaced by the hook's alias, which runs later: `label` is `"real"` (#2425).
#[test]
fn an_included_hooks_alias_method_replaces_the_includers_earlier_alias() {
    single_case(&[HOOK_ALIAS_LABELED], "  def other\n    \"own\"\n  end\n\n  alias label other\n\n  include HookAliasLabeled\n", "label", "real");
}

/// The same with `alias_method :label, :other` (#2425).
#[test]
fn an_included_hooks_alias_method_replaces_the_includers_earlier_alias_method() {
    single_case(&[HOOK_ALIAS_LABELED], "  def other\n    \"own\"\n  end\n\n  alias_method :label, :other\n\n  include HookAliasLabeled\n", "label", "real");
}

/// The controller `app` emits for Ruby, with the survey lines its ingest recorded.
fn emitted_controller_with_survey(app: emit_and_run::Overlay) -> (String, Vec<String>) {
    roundhouse::ingest::survey::activate();
    let (emitted, errors) = app.emit(BuildTarget::Ruby);
    let survey: Vec<String> = roundhouse::ingest::survey::drain().iter().map(|gap| gap.to_string()).collect();
    assert!(errors.is_empty(), "{errors:#?}");
    let path = emitted.join("app/controllers/single_controller.rb");
    (std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())), survey)
}

/// A `value` that calls `super`: Ruby's copy resolves `super` from the
/// concern, which the includer's copy can't, so the alias is left out and
/// the survey says why (#2425).
#[test]
fn an_included_hooks_alias_method_of_a_def_calling_super_gives_nothing() {
    let source = ("hook_alias_super_host", "module HookAliasSuperHost\n  extend ActiveSupport::Concern\n\n  def value\n    \"#{super} real\"\n  end\n\n  included do\n    alias_method :label, :value\n  end\nend\n");
    let app = single_app(&[source, HOOK_ALIAS_OTHER], "  include HookAliasOther\n  include HookAliasSuperHost\n", "label");
    let (controller, survey) = emitted_controller_with_survey(app);
    assert!(!controller.contains("def label"), "{controller}");
    assert!(survey.iter().any(|line| line.contains("`:label` of `:value` calls `super`")), "{survey:#?}");
}

/// A `value` only the superclass defines: the superclass's chain is left
/// out, so the alias is too, and the survey says why (#2425).
#[test]
fn an_included_hooks_alias_method_of_a_superclass_def_gives_nothing() {
    let source = ("hook_alias_inherited_host", "module HookAliasInheritedHost\n  extend ActiveSupport::Concern\n\n  included do\n    alias_method :label, :value\n  end\nend\n");
    let app = single_app(&[source], "  include HookAliasInheritedHost\n", "label")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\n  def value\n    \"inherited\"\n  end\nend\n");
    let (controller, survey) = emitted_controller_with_survey(app);
    assert!(!controller.contains("def label"), "{controller}");
    assert!(survey.iter().any(|line| line.contains("`:label` of `:value` is not defined when the hook runs")), "{survey:#?}");
}

/// A plain module that includes the concern runs its hook: Ruby's `label`
/// is aliased there, `"real"`, whatever `value` the controller defines, and
/// the controller inherits it from the module (#2349).
#[test]
fn an_included_hooks_alias_method_on_a_wrapper_is_the_wrappers() {
    let wrapper = ("hook_alias_wrapper", "module HookAliasWrapper\n  include HookAliasLabeled\nend\n");
    single_case(&[HOOK_ALIAS_LABELED, wrapper], "  def value\n    \"own\"\n  end\n\n  include HookAliasWrapper\n", "label", "real");
}

/// The controller's own `label`, written after the `include`, replaces the
/// hook's alias: `"own"` (#2349).
#[test]
fn an_included_hooks_alias_method_gives_way_to_the_includers_later_def() {
    single_case(&[HOOK_ALIAS_LABELED], "  include HookAliasLabeled\n\n  def label\n    \"own\"\n  end\n", "label", "own");
}

/// The hook's `delegate :label`, after its `alias_method :label`, replaces
/// the alias: `"source one"` (#2349).
#[test]
fn an_included_hooks_alias_method_gives_way_to_its_later_delegate() {
    let source = "module HookAliasThenDelegate\n  extend ActiveSupport::Concern\n\n  def value\n    \"real\"\n  end\n\n  included do\n    alias_method :label, :value\n    delegate :label, to: :source_one\n  end\nend\n";
    single_case(&[("hook_alias_then_delegate", source)], "  include HookAliasThenDelegate\n", "label", "source one");
}


/// The controller's own `alias label other`, written after the `include`,
/// replaces the hook's alias: `"own"` (#2349).
#[test]
fn an_included_hooks_alias_method_gives_way_to_the_includers_later_alias() {
    single_case(&[HOOK_ALIAS_LABELED], "  def other\n    \"own\"\n  end\n\n  include HookAliasLabeled\n\n  alias label other\n", "label", "own");
}

/// The same with `alias_method :label, :other` (#2349).
#[test]
fn an_included_hooks_alias_method_gives_way_to_the_includers_later_alias_method() {
    single_case(&[HOOK_ALIAS_LABELED], "  def other\n    \"own\"\n  end\n\n  include HookAliasLabeled\n\n  alias_method :label, :other\n", "label", "own");
}

const HOOK_ALIAS_SETTER: (&str, &str) = ("hook_alias_setter", "module HookAliasSetter\n  extend ActiveSupport::Concern\n\n  def discard(value)\n    \"discarded\"\n  end\n\n  included do\n    alias_method :value=, :discard\n  end\nend\n");

/// `attr_writer :value`, `alias saved= value=`, the include whose hook aliases
/// `value=`, then the includer's own `discard`: `saved=` took the writer, so it
/// writes `"set"` (#2425).
#[test]
fn an_alias_of_a_writer_a_hook_replaces_keeps_the_writer() {
    single_case(&[HOOK_ALIAS_SETTER], "  attr_writer :value\n  alias saved= value=\n\n  include HookAliasSetter\n\n  def discard(v)\n    @value = \"late\"\n  end\n\n  def written\n    @value = \"unset\"\n    self.saved = \"set\"\n    @value\n  end\n", "written", "set");
}

/// `attr_reader :label`, then `def label` ("old") and `alias saved label`
/// ahead of the include: `saved` took the def, `"old"` (#2425).
#[test]
fn an_alias_of_a_def_over_a_reader_keeps_the_def() {
    single_case(&[HOOK_ALIAS_LABELED], "  attr_reader :label\n\n  def label\n    \"old\"\n  end\n\n  alias saved label\n\n  include HookAliasLabeled\n\n  def value\n    \"own\"\n  end\n", "saved", "old");
}

/// `attr_writer :value` ahead of the include whose hook aliases `value=` to
/// `discard`: the hook's setter replaces the writer, so `@value` stays
/// `"unset"` (#2425).
#[test]
fn an_included_hooks_setter_alias_replaces_the_includers_earlier_writer() {
    single_case(&[HOOK_ALIAS_SETTER], "  attr_writer :value\n\n  include HookAliasSetter\n\n  def written\n    @value = \"unset\"\n    self.value = \"set\"\n    @value\n  end\n", "written", "unset");
}

/// The same with `attr_accessor :value`: its writer is replaced, and its
/// reader stays, `"unset"` (#2425).
#[test]
fn an_included_hooks_setter_alias_replaces_the_includers_earlier_accessors_writer() {
    single_case(&[HOOK_ALIAS_SETTER], "  attr_accessor :value\n\n  include HookAliasSetter\n\n  def written\n    @value = \"unset\"\n    self.value = \"set\"\n    value\n  end\n", "written", "unset");
}

/// The controller's `attr_accessor :value`, written after the `include`,
/// defines `value=` over the hook's alias of it: the setter assigns
/// `@value`, `"set"`, where the alias would leave it `"unset"` (#2349).
#[test]
fn an_included_hooks_setter_alias_gives_way_to_the_includers_later_accessor() {
    single_case(&[HOOK_ALIAS_SETTER], "  include HookAliasSetter\n\n  attr_accessor :value\n\n  def written\n    @value = \"unset\"\n    self.value = \"set\"\n    @value\n  end\n", "written", "set");
}

/// The same with `attr_writer :value` (#2349).
#[test]
fn an_included_hooks_setter_alias_gives_way_to_the_includers_later_writer() {
    single_case(&[HOOK_ALIAS_SETTER], "  include HookAliasSetter\n\n  attr_writer :value\n\n  def written\n    @value = \"unset\"\n    self.value = \"set\"\n    @value\n  end\n", "written", "set");
}

/// A second concern's `included do define_method(:value=) { ... }`,
/// included after the alias's, defines `value=` over it. Ruby gives
/// `"set"`; the controller gets no `value=` from either hook, as on main,
/// rather than the alias's copy. (The same with `attr_writer :value` is
/// refused at ingest, on main as here: a concern's accessor reaches only a
/// model or class.) (#2349)
#[test]
fn an_included_hooks_setter_alias_gives_way_to_another_hooks_define_method() {
    let writer = ("hook_define_writer_other", "module HookDefineWriterOther\n  extend ActiveSupport::Concern\n\n  included do\n    define_method(:value=) { |value| @value = value }\n  end\nend\n");
    let controller = emitted_controller(&[HOOK_ALIAS_SETTER, writer], "  include HookAliasSetter\n  include HookDefineWriterOther\n", BuildTarget::Ruby);
    assert!(!controller.contains("def value="), "{controller}");
}

/// A plain module whose body is only a `class_eval` loop of includes is kept, and its elements include in order (#2278).
#[test]
fn a_plain_module_of_only_a_loops_includes_passes_them_on() {
    let label = |file: &'static str, module: &str, text: &str| (file, format!("module {module}\n  def label\n    \"{text}\"\n  end\nend\n"));
    let (x, y) = (label("only_x", "OnlyX", "x"), label("only_y", "OnlyY", "y"));
    for (host, want) in [
        ("module OnlyLoop\n  %w[OnlyX OnlyY].each { |m| class_eval \"include #{m}\" }\nend\n", "y"),
        ("module OnlyLoop\n  %w[x].each { |m| class_eval \"include OnlyY; include OnlyX\" }\nend\n", "x"),
    ] {
        single_case(&[(x.0, &x.1), (y.0, &y.1), ("only_loop", host)], "  include OnlyLoop\n", "label", want);
    }
}

/// The controller's own `label` replaced the hook's, so its `super` goes past it: `[Single, HookDef, PlainDef]` (#2278).
#[test]
fn the_controllers_super_passes_the_hook_def_it_replaced() {
    let lines = "  include PlainDef\n  include HookDef\n\n  def label\n    \"own:\" + super\n  end\n  private :label\n";
    single_case(&[HOOK_DEF, PLAIN_DEF], lines, "label", "own:plain");
}

/// `append_features` skips a concern a `prepend` above put there, so its hook registers no filter; an `include`
/// above the `prepend` does (#2278).
#[test]
fn an_include_of_a_prepended_concern_registers_no_filter() {
    let filter = ("hook_filter", "module HookFilter\n  extend ActiveSupport::Concern\n\n  included do\n    before_action :from_hook\n  end\n\n  def from_hook\n    @ran = \"ran\"\n  end\nend\n");
    single_case(&[filter], "  prepend HookFilter\n  include HookFilter\n", "(@ran || \"none\")", "none");
    single_case(&[filter], "  include HookFilter\n  prepend HookFilter\n", "(@ran || \"none\")", "ran");
}

/// Only a model's `prepended do` is carried (#2278).
#[test]
fn a_controllers_prepended_block_is_refused() {
    let block = ("prepend_block", "module PrependBlock\n  extend ActiveSupport::Concern\n\n  prepended do\n    def label\n      \"prepended\"\n    end\n  end\nend\n");
    let (_, errors) = single_app(&[block], "  prepend PrependBlock\n", "label").emit(BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("only a model's is carried")), "{errors:#?}");
}
