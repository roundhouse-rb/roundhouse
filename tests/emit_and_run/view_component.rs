use super::view_component_gem::{app, with_collection, COLLECTION_EXPECTED, COLLECTION_SCRIPT, KNOWN_GAPS, SCRIPT};

#[test]
fn a_component_renders_its_template_on_ruby() {
    let Some(app) = app() else { return };
    let run = app.run_ruby(SCRIPT);
    let unknown: Vec<_> = run
        .errors
        .iter()
        .filter(|e| !KNOWN_GAPS.iter().any(|gap| e.contains(gap)))
        .collect();
    assert!(unknown.is_empty(), "{unknown:#?}");
    for gap in KNOWN_GAPS {
        assert!(run.errors.iter().any(|e| e.contains(gap)), "{gap} is answered now: drop it from KNOWN_GAPS\n{:#?}", run.errors);
    }
    assert!(run.program_succeeded(), "{}\n{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("view_component passed"), "{}", run.stdout);
}


/// A polymorphic slot `define_method`s setters named as it runs, which no tree carries: reported, not left to raise.
#[test]
fn a_polymorphic_slot_is_reported() {
    let Some(app) = app() else { return };
    let (_, errors) = app
        .write(
            "app/components/badge_component.rb",
            "class BadgeComponent < ViewComponent::Base\n  renders_one :icon, types: { svg: \"SvgIcon\" }\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("polymorphic slot")), "{errors:#?}");
}

/// The preview pages of the gem's engine: their controller is Rails' `Rails::ApplicationController`'s, no route
/// dispatches to it (the engine draws the preview routes only when previews are shown), and the concern that renders
/// them runs only as its action. The Spinel tree leaves them out, as they call route helpers no route defines.
#[test]
fn the_preview_pages_no_route_reaches_are_left_out_of_the_spinel_tree() {
    let Some(app) = app() else { return };
    let (emitted, _errors) = app.emit(roundhouse::project::BuildTarget::Spinel);
    assert!(!emitted.join("app/views/view_components/index.rb").exists());
    assert!(!emitted.join("app/views/view_components/previews.rb").exists());
    assert!(emitted.join("app/views/articles/index.rb").exists());
}

/// A design system's components, shaped as maybe's are, render on Ruby as Rails renders them (`ui_app`).
#[test]
fn design_system_components_render_as_rails_renders_them_on_ruby() {
    let Some(app) = super::view_component_gem::ui_app() else { return };
    let run = app.run_ruby("UiReport.lines.each { |line| puts line }\n");
    let unknown: Vec<_> = run.errors.iter().filter(|e| !KNOWN_GAPS.iter().any(|gap| e.contains(gap))).collect();
    assert!(unknown.is_empty(), "{unknown:#?}");
    assert!(run.program_succeeded(), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.stdout, super::view_component_gem::UI_EXPECTED);
}

const LABEL: &str = "class LabelComponent < ViewComponent::Base\n  def initialize(text:)\n    @text = text\n  end\n\n  def call\n    content_tag(:b, @text)\n  end\nend\n";

/// A slot's class named by a String is built by the component's own `__vc_slot_component_new`, as the gem's
/// `const_get` of the name builds it, and renders as Rails renders it.
#[test]
fn a_slot_class_named_by_a_string_renders_on_ruby() {
    let Some(app) = app() else { return };
    let run = app
        .write("app/components/label_component.rb", LABEL)
        .write(
            "app/components/box_component.rb",
            "class BoxComponent < ViewComponent::Base\n  renders_one :label, \"LabelComponent\"\n  renders_many :marks, LabelComponent\n\n  def call\n    safe_join([label, *marks], \"|\")\n  end\nend\n",
        )
        .run_ruby(
            "view = ActionView::Base.new\nputs BoxComponent.new.render_in(view) { |c| c.with_label(text: \"hi\"); c.with_mark(text: \"a\"); c.with_mark(text: \"b\"); nil }\n",
        );
    let unknown: Vec<_> = run.errors.iter().filter(|e| !KNOWN_GAPS.iter().any(|gap| e.contains(gap))).collect();
    assert!(unknown.is_empty(), "{unknown:#?}");
    assert!(run.program_succeeded(), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.stdout.trim(), "<b>hi</b>|<b>a</b>|<b>b</b>");
}

/// A slot's class callable that names no class of the program's is left to the gem's own lookup, which raises
/// NameError as Rails does, not reported as unsupported.
#[test]
fn a_slot_class_naming_no_class_is_left_to_the_gem() {
    let Some(app) = app() else { return };
    let run = app
        .write("app/components/box_component.rb", "class BoxComponent < ViewComponent::Base\n  renders_one :label, \"NoSuchComponent\"\nend\n")
        .run_ruby("view = ActionView::Base.new\nbegin\n  BoxComponent.new.render_in(view) { |c| c.with_label; nil }\nrescue NameError => e\n  puts e.class\nend\n");
    assert!(!run.errors.iter().any(|e| e.contains("slot's class callable")), "{:#?}", run.errors);
    assert!(run.program_succeeded(), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.stdout.trim(), "NameError");
}

/// A slot's class the hook cannot pin to one class is built by the gem's own lookup: a name computed as it runs, a
/// namespace (`Catalog`) Ruby resolves to the component's own class inheriting `Label` rather than the top-level
/// `Catalog::Label`, and a String Ruby rejects for its spacing or a doubled leading `::`.
#[test]
fn a_slot_class_the_hook_cannot_pin_is_left_to_the_gem() {
    let Some(app) = app() else { return };
    let run = app
        .write("app/components/label_component.rb", LABEL)
        .write(
            "app/components/catalog.rb",
            "module Catalog\n  class Label < ViewComponent::Base\n    def initialize\n      super\n    end\n\n    def call\n      content_tag(:u, \"top\")\n    end\n  end\nend\n",
        )
        .write(
            "app/components/shelf.rb",
            "class Shelf < ViewComponent::Base\n  class Label < ViewComponent::Base\n    def call\n      content_tag(:em, \"shelf\")\n    end\n  end\nend\n",
        )
        .write(
            "app/components/box_component.rb",
            "class BoxComponent < ViewComponent::Base\n  class Catalog < Shelf\n  end\n\n  renders_one :computed, \"Label#{:Component}\"\n  renders_one :cat, Catalog::Label\n  renders_one :spaced, \"::LabelComponent \"\n  renders_one :doubled, \"::::LabelComponent\"\n\n  def call\n    safe_join([computed, cat, spaced].compact, \"|\")\n  end\nend\n",
        )
        .run_ruby(
            "view = ActionView::Base.new\nputs BoxComponent.new.render_in(view) { |c| c.with_computed(text: \"c\"); c.with_cat; nil }\n%i[with_spaced with_doubled].each do |slot|\n  begin\n    BoxComponent.new.render_in(view) { |c| c.public_send(slot, text: \"s\"); nil }\n  rescue NameError => e\n    puts e.class\n  end\nend\n",
        );
    let unknown: Vec<_> = run.errors.iter().filter(|e| !KNOWN_GAPS.iter().any(|gap| e.contains(gap))).collect();
    assert!(unknown.is_empty(), "{unknown:#?}");
    assert!(run.program_succeeded(), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.stdout.trim(), "<b>c</b>|<em>shelf</em>\nNameError\nNameError");
}

/// A slot's class looked up as Ruby looks it up: a constant through the component's namespace first (the nested
/// `LabelComponent`), a parenthesized one as the class it wraps, a leading `::` at the top level alone, a constant
/// holding a class as that class, and a String through the component's ancestors (`ParentComponent::Tag`), as the
/// gem's `const_get` reads it.
#[test]
fn a_slot_class_resolves_as_ruby_resolves_the_constant() {
    let Some(app) = app() else { return };
    let run = app
        .write("app/components/label_component.rb", LABEL)
        .write(
            "app/components/parent_component.rb",
            "class ParentComponent < ViewComponent::Base\n  class Tag < ViewComponent::Base\n    def call\n      content_tag(:s, \"tag\")\n    end\n  end\nend\n",
        )
        .write(
            "app/components/box_component.rb",
            "class BoxComponent < ParentComponent\n  class LabelComponent < ViewComponent::Base\n    def initialize(text:)\n      @text = text\n    end\n\n    def call\n      content_tag(:i, @text)\n    end\n  end\n\n  TOP = ::LabelComponent\n\n  renders_one :near, LabelComponent\n  renders_one :wrapped, (LabelComponent)\n  renders_one :far, \"::LabelComponent\"\n  renders_one :aliased, TOP\n  renders_one :tag, \"Tag\"\n\n  def call\n    safe_join([near, wrapped, far, aliased, tag], \"|\")\n  end\nend\n",
        )
        .run_ruby(
            "view = ActionView::Base.new\nputs BoxComponent.new.render_in(view) { |c| c.with_near(text: \"n\"); c.with_wrapped(text: \"w\"); c.with_far(text: \"f\"); c.with_aliased(text: \"a\"); c.with_tag; nil }\n",
        );
    let unknown: Vec<_> = run.errors.iter().filter(|e| !KNOWN_GAPS.iter().any(|gap| e.contains(gap))).collect();
    assert!(unknown.is_empty(), "{unknown:#?}");
    assert!(run.program_succeeded(), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.stdout.trim(), "<i>n</i>|<i>w</i>|<b>f</b>|<b>a</b>|<s>tag</s>");
}

/// A String slot a subclass inherits reads the name on the subclass, as the gem's `self.class.const_get` does: a
/// subclass's own constant of that name answers it there.
#[test]
fn an_inherited_string_slot_reads_the_subclass_constant() {
    let Some(app) = app() else { return };
    let run = app
        .write("app/components/label_component.rb", LABEL)
        .write(
            "app/components/frame_component.rb",
            "class FrameComponent < ViewComponent::Base\n  renders_one :label, \"LabelComponent\"\n\n  def call\n    label.to_s\n  end\nend\n",
        )
        .write(
            "app/components/fancy_frame_component.rb",
            "class FancyFrameComponent < FrameComponent\n  class LabelComponent < ViewComponent::Base\n    def initialize(text:)\n      @text = text\n    end\n\n    def call\n      content_tag(:em, @text)\n    end\n  end\nend\n",
        )
        .run_ruby(
            "view = ActionView::Base.new\nputs FrameComponent.new.render_in(view) { |c| c.with_label(text: \"p\"); nil }\nputs FancyFrameComponent.new.render_in(view) { |c| c.with_label(text: \"c\"); nil }\n",
        );
    let unknown: Vec<_> = run.errors.iter().filter(|e| !KNOWN_GAPS.iter().any(|gap| e.contains(gap))).collect();
    assert!(unknown.is_empty(), "{unknown:#?}");
    assert!(run.program_succeeded(), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.stdout.trim(), "<b>p</b>\n<em>c</em>");
}

/// A compact declaration (`class M::BoxComponent`) opens `M::BoxComponent` alone: a bare constant there is read in it,
/// its ancestors and the top level, not in `M`. A qualified name reads each segment after the first through the
/// ancestors of the class before it (`ChildComponent::Tag` is `ParentComponent::Tag`).
#[test]
fn a_slot_class_reads_the_namespaces_its_declaration_opens() {
    let Some(app) = app() else { return };
    let run = app
        .write("app/components/label_component.rb", LABEL)
        .write(
            "app/components/m/label_component.rb",
            "module M\n  class LabelComponent < ViewComponent::Base\n    def initialize(text:)\n      @text = text\n    end\n\n    def call\n      content_tag(:em, @text)\n    end\n  end\nend\n",
        )
        .write(
            "app/components/parent_component.rb",
            "class ParentComponent < ViewComponent::Base\n  class Tag < ViewComponent::Base\n    def initialize(text:)\n      @text = text\n    end\n\n    def call\n      content_tag(:s, @text)\n    end\n  end\nend\n",
        )
        .write("app/components/child_component.rb", "class ChildComponent < ParentComponent\nend\n")
        .write(
            "app/components/m/box_component.rb",
            "class M::BoxComponent < ViewComponent::Base\n  renders_one :label, LabelComponent\n  renders_one :tag, ChildComponent::Tag\n\n  def call\n    safe_join([label, tag], \"|\")\n  end\nend\n",
        )
        .run_ruby(
            "view = ActionView::Base.new\nputs M::BoxComponent.new.render_in(view) { |c| c.with_label(text: \"t\"); c.with_tag(text: \"g\"); nil }\n",
        );
    let unknown: Vec<_> = run.errors.iter().filter(|e| !KNOWN_GAPS.iter().any(|gap| e.contains(gap))).collect();
    assert!(unknown.is_empty(), "{unknown:#?}");
    assert!(run.program_succeeded(), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.stdout.trim(), "<b>t</b>|<s>g</s>");
}

/// A component's template renders other components by keyword, beside a class of the app whose instance method is named
/// as a reader the gem's `inherited` has (`identifier`, as CarrierWave's storage and files do) and calls what is not
/// known. That method never runs on a component's class, so the components' `new` stays the one Ruby runs.
#[test]
fn a_component_renders_a_component_beside_an_unrelated_identifier_method() {
    let Some(app) = app() else { return };
    let run = app
        .write(
            "app/lib/stored_file.rb",
            "class StoredFile\n  def initialize(reader)\n    @reader = reader\n  end\n\n  def name = \"kept.png\"\n\n  def identifier\n    public_send(@reader)\n  end\nend\n",
        )
        .write("app/components/list_component.rb", "class ListComponent < ViewComponent::Base\n  def initialize(names:)\n    @names = names\n  end\nend\n")
        .write(
            "app/components/list_component.html.erb",
            "<section><%= render GreetingComponent.new(name: @names.first, count: 1) %></section>\n",
        )
        .run_ruby("puts ListComponent.new(names: [\"a<b\", \"c\"]).render_in(ActionView::Base.new)\nputs StoredFile.new(:name).identifier\n");
    let unknown: Vec<_> = run.errors.iter().filter(|e| !KNOWN_GAPS.iter().any(|gap| e.contains(gap))).collect();
    assert!(unknown.is_empty(), "{unknown:#?}");
    assert!(run.program_succeeded(), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(
        run.stdout,
        "<section><p class=\"greeting\">Hello, A&lt;B! (1 article)</p>\n</section>\nkept.png\n",
    );
}

/// A component's `time_tag` is lowered to the builder as a view's is: its template is compiled after the pass that
/// lowers a view's, so the call stayed a bare `time_tag(…)` that the Spinel tree could not resolve.
#[test]
fn a_components_time_tag_is_lowered_to_the_builder() {
    let Some(app) = app() else { return };
    let (emitted, _errors) = app
        .write(
            "app/components/stamp_component.rb",
            "class StampComponent < ViewComponent::Base\n  def initialize(at:)\n    @at = at\n  end\nend\n",
        )
        .write("app/components/stamp_component.html.erb", "<%= time_tag(@at, \"noon\", class: \"t\") %>\n")
        .emit(roundhouse::project::BuildTarget::Spinel);
    let source = std::fs::read_to_string(emitted.join("app/models/stamp_component.rb")).expect("component");
    assert!(source.contains("<time"), "{source}");
    assert!(!source.contains("time_tag("), "{source}");
}

/// `with_collection` builds an `ActionView::PartialIteration` for each collection, which the runtime did not define: the
/// first collection a component rendered raised "constant not supported". A component asking for its iteration reads it.
#[test]
fn a_component_collection_renders_each_item_with_its_iteration_on_ruby() {
    let Some(app) = app() else { return };
    let run = with_collection(app).run_ruby(COLLECTION_SCRIPT);
    let unknown: Vec<_> = run.errors.iter().filter(|e| !KNOWN_GAPS.iter().any(|gap| e.contains(gap))).collect();
    assert!(unknown.is_empty(), "{unknown:#?}");
    assert!(run.program_succeeded(), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.stdout, COLLECTION_EXPECTED);
}
