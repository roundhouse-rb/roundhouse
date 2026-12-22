//! Stdlib names an app reads, which Ruby and spinel both define:
//! `RUBY_DESCRIPTION`, `Dir.glob(…, File::FNM_DOTMATCH)`,
//! `Digest::SHA384`/`SHA512`, and the 4xx/5xx response classes
//! `is_a?` asks about. Each was "constant not supported" on every target,
//! beside siblings that resolved (`RUBY_VERSION`, `Digest::SHA256`,
//! `Net::HTTPSuccess`). A target without them still refuses each.

use super::emit_and_run;
use roundhouse::project::BuildTarget;

const PROBE: &str = r##"class StdlibProbe
  def engine = RUBY_DESCRIPTION
  def files(dir) = Dir.glob("#{dir}/*", File::FNM_DOTMATCH).map { |f| File.basename(f) }
  def long(text) = Digest::SHA512.hexdigest(text)
  def mid(text) = Digest::SHA384.hexdigest(text)
  def server?(response) = response.is_a?(Net::HTTPServerError)
  def client?(response) = response.is_a?(Net::HTTPClientError)
end
"##;

const ASSERTIONS: &str = r##"require "net/http"
require "digest"
require "tmpdir"
probe = StdlibProbe.new
raise probe.engine unless probe.engine == RUBY_DESCRIPTION
Dir.mktmpdir do |dir|
  File.write("#{dir}/.hidden", "")
  File.write("#{dir}/shown", "")
  raise probe.files(dir).inspect unless (probe.files(dir) - ["."]).sort == [".hidden", "shown"]
end
raise probe.long("abc") unless probe.long("abc").start_with?("ddaf35a193617aba") && probe.long("abc").size == 128
raise probe.mid("abc") unless probe.mid("abc").start_with?("cb00753f45a35e8b") && probe.mid("abc").size == 96
down = Net::HTTPServiceUnavailable.new("1.1", "503", "down")
gone = Net::HTTPNotFound.new("1.1", "404", "gone")
got = [probe.server?(down), probe.client?(down), probe.server?(gone), probe.client?(gone)]
raise got.inspect unless got == [true, false, false, true]
puts "stdlib values passed"
"##;

#[test]
fn stdlib_values_answer_as_ruby_s() {
    emit_and_run::real_blog().write("app/models/stdlib_probe.rb", PROBE).run_ruby(ASSERTIONS).assert_passes();
}

#[test]
fn a_target_without_them_refuses_each() {
    let (_, errors) = emit_and_run::real_blog().write("app/models/stdlib_probe.rb", PROBE).emit(BuildTarget::Typescript);
    for name in ["RUBY_DESCRIPTION", "File::FNM_DOTMATCH", "Digest::SHA512", "Digest::SHA384", "Net::HTTPServerError", "Net::HTTPClientError"] {
        assert!(errors.iter().any(|e| e.contains(name)), "{name}: {errors:#?}");
    }
}

/// `Object::File::FNM_DOTMATCH` is the same constant.
#[test]
fn a_target_without_them_refuses_the_object_spelling() {
    let probe = "class StdlibProbe\n  def flag = Object::File::FNM_DOTMATCH\n  def long(text) = Object::Digest::SHA512.hexdigest(text)\nend\n";
    let (_, errors) = emit_and_run::real_blog().write("app/models/stdlib_probe.rb", probe).emit(BuildTarget::Typescript);
    for name in ["File::FNM_DOTMATCH", "Digest::SHA512"] {
        assert!(errors.iter().any(|e| e.contains(name)), "{name}: {errors:#?}");
    }
}

/// An app's own `Digest::SHA512` is its class, not the stdlib's. The
/// `Object::` spelling is still refused: it emits `Object.Digest`, which
/// TypeScript does not have.
#[test]
fn a_target_without_them_keeps_the_apps_own_class() {
    let own = "module Digest\n  class SHA512\n    def self.label = \"mine\"\n  end\nend\n";
    let probe = "class StdlibProbe\n  def own = Digest::SHA512.label\n  def rooted = Object::Digest::SHA512.label\n  def long(text) = Digest::SHA384.hexdigest(text)\nend\n";
    let (_, errors) = emit_and_run::real_blog().write("app/models/digest/sha512.rb", own).write("app/models/stdlib_probe.rb", probe).emit(BuildTarget::Typescript);
    assert!(!errors.iter().any(|e| e.contains("`Digest::SHA512`")), "{errors:#?}");
    for name in ["`Object::Digest::SHA512`", "`Digest::SHA384`"] {
        assert!(errors.iter().any(|e| e.contains(name)), "{name}: {errors:#?}");
    }
}
