use super::emit_and_run;

/// Methods one path of which answers what a JSON document holds, beside a path the analysis types (#964, #395).
pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/models/prefs.rb",
            r##"module Prefs
  def self.either(h)
    h["lang"] || :en
  end

  def self.ternary(h)
    h["lang"] ? h["lang"] : :en
  end

  def self.early(h)
    return :en unless h.key?("lang")
    h["lang"]
  end

  def self.branch(h)
    case h["kind"]
    when "set" then h["lang"]
    else :en
    end
  end

  def self.rescued(h)
    h.fetch("lang")
  rescue KeyError
    :en
  end

  def self.local(h)
    found = h["lang"]
    found ||= :en
    found
  end

  def self.passed_on(h)
    kept = either(h)
    h.key?("skip") ? :skipped : kept
  end

  def self.text(h)
    either(h).to_s
  end

  def self.fixed(h)
    h.key?("lang") ? :set : :unset
  end
end
"##,
        )
        .write(
            "app/models/narrow.rb",
            r##"class Narrow
  def scalar_value(any_value)
    return nil unless any_value.is_a?(Hash)
    return any_value["stringValue"] if any_value.key?("stringValue")
    return any_value["boolValue"] if any_value.key?("boolValue")
    return any_value["intValue"].to_i if any_value.key?("intValue")

    any_value["doubleValue"]
  end

  def self.hash_value(value)
    return nil unless value.is_a?(Hash)
    value["stringValue"]
  end
end
"##,
        )
        .write(
            "app/models/prefs_reader.rb",
            r##"require "json"

class PrefsSource
  def initialize(h)
    @h = h
  end

  def pick(h)
    Prefs.either(h)
  end
end

class InheritedPrefs < PrefsSource
  def answer(h)
    pick(h)
  end
end

class FixedPrefs < PrefsSource
  def pick(h)
    h.key?("lang") ? :set : :unset
  end

  def answer(h)
    pick(h)
  end
end

class PrefsReader
  def self.read(text)
    h = JSON.parse(text)
    [Prefs.either(h), Prefs.ternary(h), Prefs.early(h), Prefs.branch(h), Prefs.rescued(h), Prefs.local(h), Prefs.passed_on(h)].map { |v| v.inspect }.join(" ")
  end

  def self.plain(text)
    h = JSON.parse(text)
    "#{Prefs.text(h)} #{Prefs.fixed(h)} #{InheritedPrefs.new(h).answer(h).inspect} #{FixedPrefs.new(h).answer(h).inspect}"
  end

  def self.scalar(text)
    Narrow.new.scalar_value(JSON.parse(text)).inspect
  end

  def self.hash_values
    [Narrow.hash_value({ "a" => 1 }), Narrow.hash_value(ActiveSupport::HashWithIndifferentAccess.new({ "stringValue" => "101" }))].inspect
  end

  def self.typed_scalar
    Narrow.new.scalar_value({ "a" => 1 }).inspect
  end
end
"##,
        )
}

/// #964: the answers are CRuby 4.0.9's for the app as written.
pub const PREFS_SCRIPT: &str = r##"set = PrefsReader.read('{"lang":"ca","kind":"set"}')
raise "set: #{set}" unless set == '"ca" "ca" "ca" "ca" "ca" "ca" "ca"'
bare = PrefsReader.read("{}")
raise "bare: #{bare}" unless bare == ":en :en :en :en :en :en :en"
number = PrefsReader.read('{"lang":7,"kind":"set","skip":1}')
raise "number: #{number}" unless number == "7 7 7 7 7 7 :skipped"
plain = PrefsReader.plain('{"lang":"ca"}')
raise "plain: #{plain}" unless plain == 'ca set "ca" :set'
puts "untyped returns passed"
"##;

/// #395: the same method called with an Integer hash and with parsed JSON.
pub const SCALAR_SCRIPT: &str = r##"got = [
  PrefsReader.scalar('{"stringValue":"server-proxy"}'), PrefsReader.scalar('{"stringValue":"101"}'),
  PrefsReader.scalar('{"boolValue":true}'), PrefsReader.scalar('{"intValue":"42"}'),
  PrefsReader.scalar('{"doubleValue":1.5}'), PrefsReader.scalar("[1]"), PrefsReader.typed_scalar
].join(" ")
raise "scalars: #{got}" unless got == '"server-proxy" "101" true 42 1.5 nil nil'
hashes = PrefsReader.hash_values
raise "hashes: #{hashes}" unless hashes == '[nil, "101"]'
puts "scalar arms passed"
"##;
