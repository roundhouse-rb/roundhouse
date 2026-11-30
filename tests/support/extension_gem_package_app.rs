//! The app `extension_gem_package`'s Ruby lane (emit_and_run) and Spinel lane (spinel_toolchain) both run.

use super::emit_and_run;

pub const GEM_DIR: &str = "vendor/bundle/ruby/3.4.0/gems/dicer-0.1.0";

pub fn app(native: &str, source: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("Gemfile.lock", "    debug (1.11.1)\n", "    dicer (0.1.0)\n    debug (1.11.1)\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  dicer\n")
        .write(".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n")
        .write(
            &format!("{GEM_DIR}/lib/dicer.rb"),
            "require \"dicer/version\"\nrequire \"dicer_native\"\n\nmodule Dicer\n  def self.roll_twice(n)\n    \"#{Native.twice(n)}!\"\n  end\nend\n",
        )
        .write(&format!("{GEM_DIR}/lib/dicer/version.rb"), "module Dicer\n  VERSION = \"0.1.0\"\nend\n")
        .write(&format!("{GEM_DIR}/ext/dicer_native/extconf.rb"), "require \"mkmf\"\ncreate_makefile(\"dicer_native\")\n")
        .write(&format!("{GEM_DIR}/ext/dicer_native/{native}"), source)
        .write(&format!("{GEM_DIR}/ext/dicer_native/Makefile"), "all:\n")
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def dice\n    Dicer.roll_twice(title.length)\n  end\n",
        )
        .write(
            "test/models/dicer_test.rb",
            r##"require "test_helper"

class DicerTest < ActiveSupport::TestCase
  test "the gem's C answers through its Ruby" do
    assert_equal "42!", Dicer.roll_twice(21)
    assert_equal 10, Dicer::Native.twice(5)
    assert_equal "0.1.0", Dicer::VERSION
  end
end
"##,
        )
}

pub const C: &str = r##"#include <ruby.h>

static VALUE twice(VALUE self, VALUE n) {
  return LONG2NUM(NUM2LONG(n) * 2);
}

void Init_dicer_native(void) {
  VALUE mod = rb_define_module("Dicer");
  VALUE native = rb_define_module_under(mod, "Native");
  rb_define_module_function(native, "twice", twice, 1);
}
"##;
