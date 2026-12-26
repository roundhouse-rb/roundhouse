//! A method that hands its parameter on, called only with values the analysis does not type (#2909): the parameter it
//! reaches is another class's, whose other caller passes a record. Through a second such method, a keyword's neighbour, and
//! a concern the caller includes, too.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/models/scope_finder.rb",
            r#"class ScopeFinder
  # Takes a scope name or a record.
  def self.scope_for(obj)
    case obj
    when Symbol
      obj
    else
      :article
    end
  end

  def self.kept(obj)
    obj
  end

  def self.through_concern(obj)
    obj.to_s
  end

  def self.typed(obj)
    obj.to_s
  end
end
"#,
        )
        .write("app/models/signs_in.rb", "module SignsIn\n  def sign_in_through(resource_or_scope)\n    ScopeFinder.through_concern(resource_or_scope)\n  end\nend\n")
        .write(
            "app/models/sign_in_helper.rb",
            r#"class SignInHelper
  include SignsIn

  def notify(record)
    ScopeFinder.scope_for(record)
    ScopeFinder.kept(record)
    ScopeFinder.through_concern(record)
    ScopeFinder.typed(record)
  end

  def run
    notify(Article.new)
    [with_scope(:widget) { |s| sign_in(s) }, with_scope(:gadget) { |s| relay(s, times: 1) }, with_scope(:gizmo) { |s| sign_in_through(s) }]
  end

  def with_scope(name)
    yield name
  end

  def sign_in(resource_or_scope)
    ScopeFinder.scope_for(resource_or_scope)
  end

  def relay(first, times:)
    hand_on(first)
  end

  def hand_on(second)
    ScopeFinder.kept(second)
  end
end
"#,
        )
}

pub const SCRIPT: &str = r#"
got = SignInHelper.new.run.map { |v| v.to_s }.join(" ")
raise got unless got == "widget gadget gizmo"
puts "forwarded passed"
"#;
