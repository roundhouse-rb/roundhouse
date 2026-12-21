//! The app behind the class-variable-beside-class_attribute contract: a class
//! body that writes `@@instance_lock = Mutex.new` beside `extend` and a
//! `class_attribute` of names and literal options, and a `class << self`
//! loop defining methods over literal Symbols that call `super` (active_hash's
//! `ActiveFile::Base`). None of them reads the class variable, so
//! the body's order is not needed. Plain Ruby with ActiveSupport passes the
//! probe. Shared by the Ruby lane (emit_and_run) and the Spinel lane
//! (spinel_toolchain).

use super::emit_and_run;

#[allow(dead_code)]
pub const SCRIPT: &str = r#"Locker.filename = "data.yml"
got = [Locker.guarded, Locker.filename, Locker.root_path, Locker.first_name, Locker.last_name]
raise got.inspect unless got == ["locker", "data.yml", nil, "FIRST", "LAST"]
puts "probe passed"
"#;

#[allow(dead_code)]
pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/locker.rb", r#"module Locking
  def lock_name
    "locker"
  end
end

class Shelf
  def self.first_name
    "first"
  end

  def self.last_name
    "last"
  end
end

class Locker < Shelf
  extend Locking
  @@instance_lock = Mutex.new

  class_attribute :filename, :root_path, instance_reader: false, instance_writer: false

  class << self
    [:first_name, :last_name].each do |method|
      define_method(method) do |*args, &block|
        super(*args, &block).upcase
      end
    end
  end

  def self.guarded
    @@instance_lock.synchronize { lock_name }
  end
end
"#)
}

/// [`app`] without the `define_method` loop, whose names Spinel's emit cannot define ahead of time (a reported gap of
/// its own), and the probe of what is left.
#[allow(dead_code)]
pub fn app_without_loop() -> (emit_and_run::Overlay, &'static str) {
    (
        emit_and_run::real_blog().write("app/models/locker.rb", LOCKER_WITHOUT_LOOP),
        "Locker.filename = \"data.yml\"\ngot = [Locker.guarded, Locker.filename, Locker.root_path]\nraise got.inspect unless got == [\"locker\", \"data.yml\", nil]\nputs \"probe passed\"\n",
    )
}

const LOCKER_WITHOUT_LOOP: &str = "module Locking\n  def lock_name\n    \"locker\"\n  end\nend\n\nclass Locker\n  extend Locking\n  @@instance_lock = Mutex.new\n\n  class_attribute :filename, :root_path, instance_reader: false, instance_writer: false\n\n  def self.guarded\n    @@instance_lock.synchronize { lock_name }\n  end\nend\n";
