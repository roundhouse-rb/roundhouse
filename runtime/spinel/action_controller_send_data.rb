# frozen_string_literal: true
# Rails 8.1.4 `send_data(data, type:, disposition:, filename:, status:, content_type:)` and `send_file`.
#
# With a filename the Content-Disposition header is what
# `ActionDispatch::Http::ContentDisposition.format` writes:
# `attachment; filename="a.tgz"; filename*=UTF-8''a.tgz`.
#
# Ruby family and Spinel only. The escaping works over the name's UTF-8
# bytes, and the shared runtime's String is code points on the strict
# targets, so they keep the shared `send_data` (no `filename:`) in
# runtime/ruby/action_controller/base.rb.
module ActionController
  class MissingFile < StandardError
  end

  class Base
    def send_data(data, type: :"", disposition: "attachment", filename: nil, status: nil, content_type: nil)
      sent = sent_media_type(type, filename)
      sent = sent_media_type(content_type, nil) unless content_type.nil?
      @_body = data
      @_headers.delete("Content-Type")
      @_content_type = sent
      @_status = resolve_status(status) unless status.nil?
      @_performed = true
      unless disposition.nil?
        disp = disposition.to_s
        @_headers["Content-Disposition"] = filename.nil? ? disp : ActionController::Base.content_disposition(disp, filename)
      end
      @_headers["Content-Transfer-Encoding"] = "binary"
      apply_vary_header
      nil
    end

    def send_file(path, type: :"", disposition: "attachment", filename: nil, status: nil, content_type: nil)
      p = path.to_s
      raise ActionController::MissingFile, "Cannot read file " + p unless File.file?(p) && File.readable?(p)
      name = filename.nil? ? File.basename(p) : filename.to_s
      # Rack::ETag reads no file, so Rails sends it with the middleware's "no-cache" and not the default of a digested body.
      @_headers["Cache-Control"] = "no-cache" if @_headers["Cache-Control"].nil?
      send_data(File.binread(p), type: type, disposition: disposition, filename: name, status: status.nil? ? 200 : status, content_type: content_type)
    end

    # The type of `type:`, or without one of the name's extension. Not nil for a call that gives none: Rails refuses
    # a written `type: nil`, so that call is `:""` here.
    def sent_media_type(type, filename)
      return type if type.is_a?(String)
      raise ArgumentError, ":type option required" if type.nil?
      if type == :""
        return "application/octet-stream" if filename.nil?
        guessed = Mime::Type.lookup_by_extension(File.extname(filename.to_s).downcase.delete("."))
        return guessed.nil? ? "application/octet-stream" : guessed.to_s
      end
      known = Mime::Type.lookup_by_extension(type.to_s)
      raise ArgumentError, "Unknown MIME type " + type.to_s if known.nil?
      known.to_s
    end

    # Rails' two escaping sets: the quoted name keeps the space and
    # A-Za-z0-9 ! # $ + - . ^ _ ` | ~ and percent-escapes every other
    # byte; the RFC 5987 name keeps the same set plus `&`, and escapes the
    # space. One divergence: Rails transliterates a non-ASCII character
    # for the quoted name through I18n (`z` for `ż`); this writes `%3F`
    # (`?`) per character. `filename*`, which browsers read, matches
    # Rails byte for byte.
    def self.content_disposition(disp, filename)
      name = filename.to_s
      disp + "; filename=\"" + content_disposition_ascii(name) +
        "\"; filename*=UTF-8''" + content_disposition_utf8(name)
    end

    # One `%3F` per non-ASCII character: a UTF-8 lead byte (0xC0 and up)
    # writes it, a continuation byte (0x80..0xBF) writes nothing.
    def self.content_disposition_ascii(name)
      out = +""
      name.bytes.each do |b|
        if b >= 192
          out << "%3F"
        elsif b >= 128
          nil
        elsif b == 32 || content_disposition_plain?(b)
          out << b.chr
        else
          out << format("%%%02X", b)
        end
      end
      out
    end

    def self.content_disposition_utf8(name)
      out = +""
      name.bytes.each do |b|
        if b == 38 || content_disposition_plain?(b)
          out << b.chr
        else
          out << format("%%%02X", b)
        end
      end
      out
    end

    # A-Z a-z 0-9 and ! # $ + - . ^ _ ` | ~
    def self.content_disposition_plain?(b)
      (b >= 48 && b <= 57) || (b >= 65 && b <= 90) || (b >= 97 && b <= 122) ||
        b == 33 || b == 35 || b == 36 || b == 43 || b == 45 || b == 46 ||
        b == 94 || b == 95 || b == 96 || b == 124 || b == 126
    end
  end
end
