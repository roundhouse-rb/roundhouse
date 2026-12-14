# frozen_string_literal: true
# A job argument's String as JSON text, as the shared `ActiveJob::Arguments.str` writes it
# (active_job_serialization.rb), without its walk: that walk appends every byte on its own, an
# Integer#chr and a `<<` each, and a POST's broadcast and push jobs write about 280 bytes so.
# Here the bytes the walk rewrites are replaced in one pass, with the escapes asked of the walk
# itself once: it reads one byte at a time, so a byte's escape is the same wherever the byte
# stands. The `json_string` overlay (message_verifier_cruby.rb) does the same for its walk.
# Loaded after active_job_serialization.rb; the shared walk stays as `str_walk`.
module ActiveJob
  module Arguments
    STR_ESCAPES = (0..255).each_with_object({}) { |byte, escapes|
      one = byte.chr.b
      written = str(one).b
      escapes[one.freeze] = written[1, written.bytesize - 2].freeze unless written == "\"".b + one + "\""
    }.freeze
    # One pattern for the ASCII-only values, matched as they are, and one for binary copies of the
    # others: CRuby recompiles a regexp in place when the encoding it is matched in changes.
    STR_REWRITTEN = Regexp.new("[" + STR_ESCAPES.keys.select(&:ascii_only?).map { |one| format("\\x%02x", one.ord) }.join + "]").freeze
    STR_REWRITTEN_BYTES = Regexp.new("[" + STR_ESCAPES.keys.map { |one| format("\\x%02x", one.ord) }.join + "]", Regexp::NOENCODING).freeze

    class << self
      alias_method :str_walk, :str

      def str(value)
        bytes = value.to_s
        if bytes.ascii_only?
          bytes = bytes.gsub(STR_REWRITTEN, STR_ESCAPES) if bytes.match?(STR_REWRITTEN)
        else
          bytes = bytes.b
          bytes = bytes.gsub(STR_REWRITTEN_BYTES, STR_ESCAPES) if bytes.match?(STR_REWRITTEN_BYTES)
        end
        out = "\"".b
        out << bytes << "\""
        out.force_encoding(Encoding::UTF_8)
      end
    end
  end
end
