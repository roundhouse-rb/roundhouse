# frozen_string_literal: true
# ActiveSupport::JSON.encode without the jsonable walk when it would
# change nothing. The shared encoder copies the value into JSON-native
# shapes first (Symbols to Strings, Times to Rails' format, a non-finite
# Float to nil), then generates. Most values handed to it already are
# native: campfire's fragment keys digest record attributes, which the
# emit keeps as their stored Strings and Integers. `JSON.generate(value,
# strict: true)` encodes exactly those (and Symbols as their names, which
# is what the walk makes of them) and raises on everything else, a Time,
# NaN, a non-String key, or any subclass of String or Hash, which then
# takes the shared walk as before. The same bytes either way.
#
# A campfire fragment key on rubix2 (2026-10-22): 5.85 -> 4.55 us, and
# with `escape: false` (encode_without_escape) 0.77.
require "json"

module ActiveSupport
  module JSON
    class << self
      # The generated document is fresh and unfrozen, as `gsub`'s copy of it
      # would be: with none of the three characters in it, it is the answer.
      # Looked for with `include?`, not the shared ASCII pattern: CRuby builds
      # that regexp again for a document in another encoding, and a document
      # with one non-ASCII character paid it on every encode (1.6 us for a
      # 515-byte fragment key against 0.09).
      #
      # A character it holds is escaped by cutting the document at it and
      # joining the pieces with the escape, not by the shared `gsub` with a
      # Hash, which makes and looks up a String at every match: the nine
      # fragment-key documents of a campfire room page (about 570 bytes and
      # four tags each) took 27-34 us that way and 6 split and joined. The
      # pieces keep the document's encoding, and the joined String is new.
      def encode(value)
        json = encode_without_escape(value)
        json = json.split("<", -1).join("\\u003c") if json.include?("<")
        json = json.split(">", -1).join("\\u003e") if json.include?(">")
        json = json.split("&", -1).join("\\u0026") if json.include?("&")
        json
      end

      # One frozen Hash: a literal `strict: true` was a new Hash for every
      # document, and json 3's `JSON.generate` copies options that are not frozen.
      STRICT_GENERATE = { strict: true }.freeze

      def encode_without_escape(value)
        ::JSON.generate(value, STRICT_GENERATE)
      rescue ::JSON::GeneratorError
        ::JSON.generate(ActiveSupport::JSON.jsonable(value))
      end
    end
  end
end
