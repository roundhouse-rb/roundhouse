# frozen_string_literal: true
# Minimal Base64 shim — provides only the surface called from
# framework Ruby. The Ruby target's `require_relative "runtime/base64"`
# resolves here uniformly; under CRuby this module is also reachable
# via the stdlib's `require "base64"` but the framework Ruby's
# `Base64.strict_encode64` call site doesn't depend on which path
# loaded the constant — both implementations produce the same RFC
# 4648 strict (no-line-wrap) encoding.
#
# Grown on demand, as the header always said it would be:
# `strict_encode64` for turbo-stream signed names, `strict_decode64` for
# the Action Cable glue, and the `urlsafe_*` pair for campfire's QR-code
# helper (`Base64.urlsafe_encode64(url)` / the controller's decode).
# `encode64`'s line-wrapping form still has no caller and stays out.
module Base64
  ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"

  # RFC 4648 §4 base64 encoding with no line wrapping. Iterates the
  # input bytes in 3-byte chunks producing 4 output characters per
  # chunk; trailing 1- or 2-byte remainders pad with "=" / "==".
  def self.strict_encode64(s)
    bytes = s.bytes
    n = bytes.length
    out = +""
    i = 0
    while i + 3 <= n
      b0 = bytes[i]
      b1 = bytes[i + 1]
      b2 = bytes[i + 2]
      out << ALPHABET[(b0 >> 2) & 0x3F].to_s
      out << ALPHABET[((b0 << 4) | (b1 >> 4)) & 0x3F].to_s
      out << ALPHABET[((b1 << 2) | (b2 >> 6)) & 0x3F].to_s
      out << ALPHABET[b2 & 0x3F].to_s
      i = i + 3
    end
    rem = n - i
    if rem == 1
      b0 = bytes[i]
      out << ALPHABET[(b0 >> 2) & 0x3F].to_s
      out << ALPHABET[(b0 << 4) & 0x3F].to_s
      out << "=="
    elsif rem == 2
      b0 = bytes[i]
      b1 = bytes[i + 1]
      out << ALPHABET[(b0 >> 2) & 0x3F].to_s
      out << ALPHABET[((b0 << 4) | (b1 >> 4)) & 0x3F].to_s
      out << ALPHABET[(b1 << 2) & 0x3F].to_s
      out << "="
    end
    out
  end

  # RFC 4648 §4 strict decode — inverse of strict_encode64. Rejects
  # non-multiple-of-4 length, non-alphabet bytes (including whitespace),
  # and misplaced or excessive "=" padding with ArgumentError, matching
  # Ruby's `Base64.strict_decode64`.
  def self.strict_decode64(s)
    n = s.bytesize
    return +"" if n == 0
    raise ArgumentError, "invalid base64" if (n % 4) != 0
    out = +""
    acc = 0
    nbits = 0
    i = 0
    pad = 0
    while i < n
      b = s.getbyte(i)
      if b == 61
        # "=" is only valid in the final 1 or 2 positions of the input.
        if i < n - 2 || (i == n - 2 && s.getbyte(n - 1) != 61)
          raise ArgumentError, "invalid base64"
        end
        pad = pad + 1
        i = i + 1
        next
      end
      raise ArgumentError, "invalid base64" if pad > 0
      val = byte_value(b)
      raise ArgumentError, "invalid base64" if val < 0
      i = i + 1
      # Masked: only the low `nbits + 6` bits (at most 13) are ever
      # read, and an unmasked accumulator grows without bound — a
      # Bignum in Ruby, and on a fixed-width Integer a silent wrap that
      # spinel now raises on (`integer overflow in <<`, e3883499).
      acc = ((acc << 6) | val) & 0xFFFF
      nbits = nbits + 6
      if nbits >= 8
        nbits = nbits - 8
        byte = (acc >> nbits) & 0xFF
        out << byte.chr
      end
    end
    out
  end

  # The 6-bit value of one base64 alphabet byte, or -1 for anything
  # outside the alphabet (padding / separators). Arithmetic on the byte,
  # not a scan of ALPHABET: the scan made decoding 64 comparisons per
  # character, and since the session cookie is signed every request
  # decodes it — the lobsters ruby lane spent a third of its time here.
  def self.byte_value(b)
    return b - 65 if b >= 65 && b <= 90   # A-Z
    return b - 71 if b >= 97 && b <= 122  # a-z
    return b + 4 if b >= 48 && b <= 57    # 0-9
    return 62 if b == 43                  # +
    return 63 if b == 47                  # /
    -1
  end

  # RFC 4648 §5 — the URL-safe alphabet is the standard one with `+` and
  # `/` swapped for `-` and `_`. Implemented as a translation over the
  # standard encoder's output rather than by parameterizing it: the
  # encoder is the verified path for turbo-stream signed names and is
  # left untouched. `String#tr` would say this in one line, but the
  # explicit loop uses only the shapes the rest of this file already
  # does, which is what keeps it compiling on every ruby-family target.
  #
  # Padding is KEPT by default, matching Ruby's `urlsafe_encode64(bin,
  # padding: true)` contract; passing `padding: false` strips trailing "=".
  def self.urlsafe_encode64(s, padding: true)
    std = strict_encode64(s)
    out = +""
    i = 0
    n = std.length
    while i < n
      c = std[i]
      if c == "+"
        out << "-"
      elsif c == "/"
        out << "_"
      elsif c == "=" && !padding
        # omit padding when padding: false
      else
        out << c.to_s
      end
      i = i + 1
    end
    out
  end

  # The `padding: false` form, which GlobalID#to_param uses:
  #
  #   Base64.urlsafe_encode64(to_s, padding: false)   # globalid 1.3.0
  #
  # A separate method rather than a keyword on the one above, for the
  # reason that comment gives about parameterizing the encoder — and
  # because an omitted optional parameter is its own hazard on the
  # strict targets. Trailing "=" are what padding means in base64, and
  # nothing else in the alphabet produces one, so stripping them is the
  # whole difference. The padding is tested by byte (61 is "="): the
  # output is ASCII, and `out[n - 1]` built a String per test, for every
  # masked CSRF token a page renders.
  def self.urlsafe_encode64_nopad(s)
    out = urlsafe_encode64(s)
    n = out.length
    while n > 0 && out.getbyte(n - 1) == 61
      n = n - 1
    end
    out[0, n].to_s
  end

  # Ruby's lax `decode64` ignores padding and out-of-alphabet bytes
  # (newlines included). lobsters' FetchEmailBlocklistJob decodes a
  # GitHub contents-API payload, which wraps at 60 columns.
  def self.decode64(s)
    out = +""
    acc = 0
    nbits = 0
    qpos = 0
    i = 0
    n = s.bytesize
    while i < n
      b = s.getbyte(i)
      i = i + 1
      if b == 61
        break if qpos >= 2
        next
      end
      val = byte_value(b)
      if val < 0
        next
      end
      acc = ((acc << 6) | val) & 0xFFFF
      nbits = nbits + 6
      qpos = (qpos + 1) & 3
      if nbits >= 8
        nbits = nbits - 8
        byte = (acc >> nbits) & 0xFF
        out << byte.chr
      end
    end
    out
  end

  # The inverse: map the URL-safe pair back and hand off to the lax
  # decoder, which handles both padded and unpadded URL-safe payloads.
  def self.urlsafe_decode64(s)
    std = +""
    i = 0
    n = s.length
    while i < n
      c = s[i]
      if c == "-"
        std << "+"
      elsif c == "_"
        std << "/"
      else
        std << c.to_s
      end
      i = i + 1
    end
    decode64(std)
  end
end
