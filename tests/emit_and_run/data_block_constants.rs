//! A `Data.define` block may write a constant and name a class method
//! private after its `def`:
//!
//! ```ruby
//! module Kit
//!   Spec = Data.define(:path) do
//!     PATH_RE = /\A[a-z]+(?:\.[a-z]+)*\z/
//!     def self.parse(raw) = valid?(raw) ? new(path: raw) : nil
//!     def self.valid?(raw) = PATH_RE.match?(raw.to_s)
//!     private_class_method :valid?
//!   end
//! end
//! ```
//!
//! The block is a closure, so `PATH_RE` is `Kit::PATH_RE`, not
//! `Kit::Spec::PATH_RE`. Both shapes were refused ("Data.define blocks
//! support only methods, …") and ingest left the whole file out. A Ruby
//! gem's `Evidence::Spec` and `Pack` did this.

use super::emit_and_run;

const KIT: &str = r#"module Kit
  Spec = Data.define(:path) do
    PATH_RE = /\A[a-z]+(?:\.[a-z]+)*\z/
    LIMIT = 3

    def self.parse(raw) = valid?(raw) ? new(path: raw) : nil

    def self.valid?(raw) = PATH_RE.match?(raw.to_s)
    private_class_method :valid?

    def depth = [path.split(".").size, LIMIT].min
  end
end
"#;

const ASSERTIONS: &str = r#"got = [Kit::Spec.parse("a.b")&.path, Kit::Spec.parse("A b"), Kit::Spec.parse("a.b.c.d").depth, Kit::PATH_RE.source, Kit::LIMIT]
raise got.inspect unless got == ["a.b", nil, 3, "\\A[a-z]+(?:\\.[a-z]+)*\\z", 3]
raise "public" if Kit::Spec.respond_to?(:valid?)
raise "scoped" if Kit::Spec.const_defined?(:PATH_RE, false)
puts "data block constants passed"
"#;

#[test]
fn a_data_block_s_constants_are_its_owner_s_and_named_class_methods_private() {
    emit_and_run::real_blog().write("app/lib/kit.rb", KIT).run_ruby(ASSERTIONS).assert_passes();
}

/// A name the owner writes as well would be redefined; that stays reported.
#[test]
fn a_block_constant_the_owner_also_writes_is_reported() {
    let source = "module Kit\n  LIMIT = 1\n  Spec = Data.define(:a) do\n    LIMIT = 2\n    def big? = a > LIMIT\n  end\nend\n";
    let error = roundhouse::ingest::ingest_library_classes(source.as_bytes(), "kit.rb").unwrap_err();
    assert!(format!("{error:?}").contains("constant `LIMIT` written both in a Data.define block and its owner"), "{error:?}");
}

/// Shapes that would answer something else once moved to the owner.
#[test]
fn a_block_constant_that_cannot_move_is_reported() {
    let block = |body: &str| format!("  Spec = Data.define(:a) do\n    {body}\n    def shown = a\n  end\n");
    for (body, expected) in [
        (block("WHO = self"), "`WHO` in a Data.define block is not a literal"),
        (block("WHO = name"), "`WHO` in a Data.define block is not a literal"),
        (format!("  LIMIT = Struct.new(:n)\n{}", block("LIMIT = 2")), "`LIMIT` written both in a Data.define block and its owner"),
        (format!("  class LIMIT\n  end\n{}", block("LIMIT = 2")), "`LIMIT` written both in a Data.define block and its owner"),
        (format!("{}{}", block("LIMIT = 1"), block("LIMIT = 2").replace("Spec", "Other")), "`LIMIT` written in two Data.define blocks"),
    ] {
        let source = format!("module Kit\n{body}end\n");
        let error = roundhouse::ingest::ingest_library_classes(source.as_bytes(), "kit.rb").unwrap_err();
        assert!(format!("{error:?}").contains(expected), "{source}\n{error:?}");
    }
}

/// A constant below the class reads what the class's reopening gave it: `TOP` is written after `FIRST`, as the file does.
#[test]
fn a_file_constant_reads_a_reopened_data_classs_own() {
    emit_and_run::real_blog()
        .write("app/services/pt.rb", "Pt = Data.define(:x)\nclass Pt\n  FIRST = new(x: 1)\nend\nTOP = Pt::FIRST\n")
        .run_ruby("raise Pt::FIRST.x.inspect unless Pt::FIRST.x == 1 && ::TOP.equal?(Pt::FIRST)\n")
        .assert_passes();
}
