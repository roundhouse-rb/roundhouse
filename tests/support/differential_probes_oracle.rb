# frozen_string_literal: true
# The CRuby side of tests/support/differential_probes.rs: what Ruby answers.
#
#   ruby differential_probes_oracle.rb <probes.json>
#
# Input: {"helpers": <Ruby source of the encoders>, "probes": [{"id", "ret", "src", "tuples"}]}, where
# `src` is `def self.fz_<id>(...)`, `ret` its declared type code, and each tuple a list of Ruby literals.
# Each probe runs on each tuple in a module of its own, with all of ActiveSupport loaded, as a Rails app has it.
# A tuple on which the probe raises, or answers outside its declared type, after the tuples kept before it,
# is dropped: each candidate runs with the kept ones, in order, in a fresh module (a memoizing probe carries
# state from call to call, so a dropped call must not have run before a kept one). Answers are encoded by the same encoder methods
# the emitted program runs.
#
# Output, one JSON document on stdout: {"<id>": {"tuples": [...], "answers": [...]}} for the probes kept.
# Exit 3, with the reason on stderr, when the Rails components are not installed.
require "json"
require_relative "rails_oracle"

input = JSON.parse(File.read(ARGV.fetch(0)))
# A cell that calls a view helper (`ActionController::Base.helpers.link_to …`, as a model can) needs
# ActionView and ActionPack too; only then are they loaded.
VIEW = input.fetch("probes").any? { |p| p.fetch("src").include?("ActionController::Base") }
components = VIEW ? %w[activesupport actionview actionpack] : %w[activesupport]
components.each do |c|
  next if RailsOracle.available?(c)
  warn "#{RailsOracle.label}: #{c} is not installed"
  exit 3
end
RailsOracle.activate(*components)
require "active_support/all"
if VIEW
  require "action_view"
  require "action_controller"
  # What `config.load_defaults 8.1` (the blog's, a new app's) sets that changes what the table's
  # helpers write, applied as action_view/railtie.rb applies it (railties 8.1.4
  # rails/application/configuration.rb): without it, bare ActionView sanitizes `simple_format`
  # with the HTML4 sanitizer, writes media="screen" on a stylesheet link and autocomplete="off"
  # on a hidden field.
  ActionView::Helpers::SanitizeHelper.sanitizer_vendor = Rails::HTML::Sanitizer.best_supported_vendor
  ActionView::Helpers::AssetTagHelper.apply_stylesheet_media_default = false
  ActionView::Base.remove_hidden_field_autocomplete = true
end
# Base64 is a bundled gem from Ruby 3.4: an app that calls it has it loaded.
require "base64" if input.fetch("probes").any? { |p| p.fetch("src").include?("Base64.") }

INT_BOUND = 2**31
TYPE_OK = {
  "i" => ->(v) { v.is_a?(Integer) && v.abs < INT_BOUND },
  "f" => ->(v) { v.is_a?(Float) && v.finite? },
  "s" => ->(v) { v.is_a?(String) },
  "b" => ->(v) { v == true || v == false },
  "ni" => ->(v) { v.nil? || (v.is_a?(Integer) && v.abs < INT_BOUND) },
  "ns" => ->(v) { v.nil? || v.is_a?(String) },
  "ai" => ->(v) { v.is_a?(Array) && v.all? { |x| x.is_a?(Integer) && x.abs < INT_BOUND } },
  "as" => ->(v) { v.is_a?(Array) && v.all?(String) },
  "h" => ->(v) { v.is_a?(Hash) && v.all? { |k, x| k.is_a?(String) && x.is_a?(Integer) && x.abs < INT_BOUND } },
  "sy" => ->(v) { v.is_a?(Symbol) },
}.freeze

HELPERS = input.fetch("helpers")

# [[tuple, encoded answer]...] when every tuple answers in type; nil when one does not.
# The tuples are Ruby literals the test generated from its own tables, so `eval` reads only those.
def run_tuples(probe, tuples)
  mod = Module.new
  mod.module_eval(HELPERS)
  mod.module_eval(probe.fetch("src"))
  name = probe.fetch("src")[/def self\.(\w+)/, 1]
  check = TYPE_OK.fetch(probe.fetch("ret"))
  encoder = "fz_enc_#{probe.fetch('ret')}"
  tuples.map do |tuple|
    value = mod.public_send(name, *tuple.map { |literal| eval(literal) })
    raise TypeError, "answered #{value.inspect}" unless check.call(value)
    [tuple, mod.public_send(encoder, value)]
  rescue StandardError
    return nil
  end
rescue StandardError, SyntaxError
  nil
end

out = {}
input.fetch("probes").each do |probe|
  # Each tuple joins the kept ones in a fresh module, so a dropped call never runs before a later kept one.
  kept = []
  probe.fetch("tuples").each do |tuple|
    run = run_tuples(probe, kept.map(&:first) + [tuple])
    kept = run if run
  end
  next if kept.empty?
  out[probe.fetch("id").to_s] = { "tuples" => kept.map(&:first), "answers" => kept.map(&:last) }
end
puts JSON.generate(out)
