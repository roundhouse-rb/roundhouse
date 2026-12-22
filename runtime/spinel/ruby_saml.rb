# frozen_string_literal: true
# Pure-Ruby SAML 2.0 SP (`OneLogin::RubySaml::{Settings, Authrequest, Response,
# Metadata}`) for Spinel, backed by Spinel's `packages/openssl`
# (`OpenSSL::X509::Certificate`, `OpenSSL::PKey::RSA`, `OpenSSL::Digest`) and
# `packages/zlib` (`Zlib`).
#
# On CRuby/JRuby trees, `project::ruby_runtime_files` swaps this path for
# `require "onelogin/ruby-saml"`. On Spinel, this provides full SAML 2.0
# AuthnRequest generation, SP Metadata XML generation, and cryptographically
# verified SAML Response validation (Exclusive & Inclusive XML Canonicalization,
# XML-DSig Reference SHA-256/SHA-1 digest check, RSA/X.509 SignedInfo signature
# verification, unique-ID anti-XSW pinning, StatusCode, Destination, Recipient,
# NotBefore/NotOnOrAfter with clock drift, AudienceRestriction, and NameID).
require "zlib"
require "openssl"
require "securerandom"
require_relative "base64"

module OneLogin
  module RubySaml
    class ValidationError < StandardError
    end

    module XmlUtil
      def self.escape_attr(str)
        out = +""
        s = str.to_s
        i = 0
        n = s.bytesize
        while i < n
          b = s.getbyte(i)
          if b == 38      # &
            out << "&amp;"
          elsif b == 60   # <
            out << "&lt;"
          elsif b == 34   # "
            out << "&quot;"
          elsif b == 9    # \t
            out << "&#x9;"
          elsif b == 10   # \n
            out << "&#xA;"
          elsif b == 13   # \r
            out << "&#xD;"
          else
            out << b.chr
          end
          i += 1
        end
        out
      end

      def self.escape_text(str)
        out = +""
        s = str.to_s
        i = 0
        n = s.bytesize
        while i < n
          b = s.getbyte(i)
          if b == 38      # &
            out << "&amp;"
          elsif b == 60   # <
            out << "&lt;"
          elsif b == 62   # >
            out << "&gt;"
          elsif b == 13   # \r
            out << "&#xD;"
          else
            out << b.chr
          end
          i += 1
        end
        out
      end

      def self.unescape(str)
        s = str.to_s
        return s unless s.include?("&")
        out = +""
        i = 0
        n = s.bytesize
        while i < n
          if s.getbyte(i) == 38 # &
            # Not `s.index(";", i + 1)`: an unmatched `&` rescanned the rest of the text (quadratic on unverified
            # input), and its char offset is not this byte offset. Not a fixed length either: a numeric reference
            # may carry any number of leading zeros. The scan stops at the first byte no reference holds, and `&` is one.
            semi = nil
            j = i + 1
            while j < n
              c = s.getbyte(j)
              if c == 59
                semi = j
                break
              end
              break unless c == 35 || (c >= 48 && c <= 57) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122)
              j += 1
            end
            # A `&#` the scan stops in (`&#-1;`) is a character reference that cannot be one, not literal text.
            raise ValidationError, "Invalid character reference" if semi.nil? && i + 1 < n && s.getbyte(i + 1) == 35
            if semi
              ent = s.byteslice(i + 1, semi - i - 1).to_s
              if ent == "amp"
                out << "&"
                i = semi + 1
                next
              elsif ent == "lt"
                out << "<"
                i = semi + 1
                next
              elsif ent == "gt"
                out << ">"
                i = semi + 1
                next
              elsif ent == "quot"
                out << "\""
                i = semi + 1
                next
              elsif ent == "apos"
                out << "'"
                i = semi + 1
                next
              elsif ent.start_with?("#x") || ent.start_with?("#X")
                out << encode_utf8(char_ref(ent, ent.byteslice(2, ent.bytesize - 2).to_s, 16))
                i = semi + 1
                next
              elsif ent.start_with?("#")
                out << encode_utf8(char_ref(ent, ent.byteslice(1, ent.bytesize - 1).to_s, 10))
                i = semi + 1
                next
              end
            end
          end
          out << s.getbyte(i).chr
          i += 1
        end
        out
      end

      # Not `digits.to_i(base)` alone: it reads "zz" as 0 and takes a code point XML does not allow.
      def self.char_ref(ent, digits, base)
        ok = !digits.empty?
        j = 0
        while ok && j < digits.bytesize
          b = digits.getbyte(j)
          ok = (b >= 48 && b <= 57) || (base == 16 && ((b >= 65 && b <= 70) || (b >= 97 && b <= 102)))
          j += 1
        end
        code = ok ? digits.to_i(base) : -1
        valid = code == 0x9 || code == 0xA || code == 0xD || (code >= 0x20 && code <= 0xD7FF) ||
                (code >= 0xE000 && code <= 0xFFFD) || (code >= 0x10000 && code <= 0x10FFFF)
        raise ValidationError, "Invalid character reference &#{ent};" unless valid
        code
      end

      def self.encode_utf8(cp)
        out = +""
        if cp < 0x80
          out << cp.chr
        elsif cp < 0x800
          out << (0xC0 | (cp >> 6)).chr
          out << (0x80 | (cp & 0x3F)).chr
        elsif cp < 0x10000
          out << (0xE0 | (cp >> 12)).chr
          out << (0x80 | ((cp >> 6) & 0x3F)).chr
          out << (0x80 | (cp & 0x3F)).chr
        else
          out << (0xF0 | (cp >> 18)).chr
          out << (0x80 | ((cp >> 12) & 0x3F)).chr
          out << (0x80 | ((cp >> 6) & 0x3F)).chr
          out << (0x80 | (cp & 0x3F)).chr
        end
        out
      end

      def self.url_encode(str)
        out = +""
        hex = "0123456789ABCDEF"
        s = str.to_s
        i = 0
        n = s.bytesize
        while i < n
          b = s.getbyte(i)
          if (b >= 65 && b <= 90) || (b >= 97 && b <= 122) || (b >= 48 && b <= 57) ||
             b == 45 || b == 95 || b == 46 || b == 126
            out << b.chr
          else
            out << "%"
            out << hex[(b >> 4) & 0xF].to_s
            out << hex[b & 0xF].to_s
          end
          i += 1
        end
        out
      end

      def self.parse_iso8601_utc(str)
        s = str.to_s.strip
        # Expected: YYYY-MM-DDTHH:MM:SS(.frac)?(Z|[+-]HH:MM)
        return nil if s.bytesize < 20
        yr = s.byteslice(0, 4).to_s.to_i
        mo = s.byteslice(5, 2).to_s.to_i
        dy = s.byteslice(8, 2).to_s.to_i
        hr = s.byteslice(11, 2).to_s.to_i
        mn = s.byteslice(14, 2).to_s.to_i
        sc = s.byteslice(17, 2).to_s.to_i
        return nil if mo < 1 || mo > 12 || dy < 1 || dy > 31 || hr > 23 || mn > 59 || sc > 59
        rest = s.byteslice(19, s.bytesize - 19).to_s
        frac = 0.0
        if rest.start_with?(".")
          idx = 1
          while idx < rest.bytesize
            b = rest.getbyte(idx)
            break unless b >= 48 && b <= 57
            idx += 1
          end
          frac = "0.#{rest.byteslice(1, idx - 1)}".to_f if idx > 1
          rest = rest.byteslice(idx, rest.bytesize - idx).to_s
        end
        tz_offset = 0
        if rest == "Z" || rest == "z" || rest.empty?
          tz_offset = 0
        elsif (rest.start_with?("+") || rest.start_with?("-")) && rest.bytesize >= 6
          sign = rest.start_with?("-") ? -1 : 1
          tzh = rest.byteslice(1, 2).to_s.to_i
          tzm = rest.byteslice(4, 2).to_s.to_i
          tz_offset = sign * (tzh * 3600 + tzm * 60)
        else
          return nil
        end
        t = Time.utc(yr, mo, dy, hr, mn, sc)
        # Not the day-of-month bound alone: Time.utc rolls 2026-02-30 over to March 2.
        return nil unless t.month == mo && t.day == dy
        t.to_i - tz_offset + frac
      rescue StandardError
        nil
      end
    end

    # Lightweight XML DOM node (either an element or text node) with explicit
    # namespace map for accurate Exclusive and Inclusive XML Canonicalization.
    class XmlNode
      attr_reader :kind, :raw_name, :prefix, :local_name, :attrs, :ns_decls,
                  :ns_scope, :ancestor_xml_attrs, :children, :text

      def initialize(kind, raw_name, attrs, ns_decls, ns_scope, text, ancestor_xml_attrs = XmlParser::EMPTY_HASH)
        @kind = kind # :element or :text
        @raw_name = raw_name
        @attrs = attrs       # Array of [qname, value]
        @ns_decls = ns_decls # Hash prefix ("" for default) => uri declared on this element
        @ns_scope = ns_scope # Hash prefix => uri active on this element
        @ancestor_xml_attrs = ancestor_xml_attrs # Hash local_name => [qname, value] inherited from ancestors
        @children = []
        @text = text
        colon = raw_name.index(":")
        if colon
          @prefix = raw_name.byteslice(0, colon).to_s
          @local_name = raw_name.byteslice(colon + 1, raw_name.bytesize - colon - 1).to_s
        else
          @prefix = ""
          @local_name = raw_name
        end
      end

      def element?
        @kind == :element
      end

      def text?
        @kind == :text
      end

      def namespace_uri
        @ns_scope[@prefix] || ""
      end

      def attr(name)
        target = name.to_s
        i = 0
        n = @attrs.length
        while i < n
          pair = @attrs[i]
          return pair[1] if pair[0] == target
          i += 1
        end
        nil
      end

      def attr_ns(local, ns_uri)
        target_local = local.to_s
        target_ns = ns_uri.to_s
        i = 0
        n = @attrs.length
        while i < n
          pair = @attrs[i]
          qname = pair[0]
          c = qname.index(":")
          if c
            apfx = qname.byteslice(0, c).to_s
            alocal = qname.byteslice(c + 1, qname.bytesize - c - 1).to_s
            if alocal == target_local
              auri = apfx == "xml" ? "http://www.w3.org/XML/1998/namespace" : (@ns_scope[apfx] || "")
              return pair[1] if auri == target_ns
            end
          end
          i += 1
        end
        nil
      end

      def inner_text
        parts = []
        collect_text(parts)
        parts.join
      end

      def collect_text(parts)
        if @kind == :text
          parts << @text
          return
        end
        i = 0
        n = @children.length
        while i < n
          @children[i].collect_text(parts)
          i += 1
        end
      end

      def child_elements(local = nil, ns = nil)
        out = []
        i = 0
        n = @children.length
        while i < n
          c = @children[i]
          if c.element?
            ok_local = local.nil? || c.local_name == local
            ok_ns = ns.nil? || c.namespace_uri == ns
            out << c if ok_local && ok_ns
          end
          i += 1
        end
        out
      end

      def first_child(local, ns = nil)
        list = child_elements(local, ns)
        list.empty? ? nil : list[0]
      end

      def find_all(local, ns = nil, acc = [])
        if @kind == :element
          ok_local = local.nil? || @local_name == local
          ok_ns = ns.nil? || namespace_uri == ns
          acc << self if ok_local && ok_ns
          i = 0
          n = @children.length
          while i < n
            @children[i].find_all(local, ns, acc)
            i += 1
          end
        end
        acc
      end

      def find_by_id(id_val, acc = [])
        if @kind == :element
          if attr("ID") == id_val || attr("Id") == id_val || attr("id") == id_val
            acc << self
          end
          i = 0
          n = @children.length
          while i < n
            @children[i].find_by_id(id_val, acc)
            i += 1
          end
        end
        acc
      end
    end

    class XmlParser
      MAX_XML_BYTES  = 1_048_576
      MAX_DEPTH      = 64
      MAX_NODES      = 10_000
      MAX_NAMESPACES = 128
      MAX_ATTRS      = 256
      EMPTY_HASH     = {}.freeze

      def self.parse(xml)
        new(xml).parse
      end

      def initialize(xml)
        raw = xml.to_s
        if raw.bytesize > MAX_XML_BYTES
          raise ValidationError, "XML document exceeds maximum size (#{MAX_XML_BYTES} bytes)"
        end
        # Normalize CRLF / CR to LF per XML 1.0 section 2.11
        @src = raw.gsub("\r\n", "\n").gsub("\r", "\n")
        @pos = 0
        @len = @src.bytesize
      end

      def parse
        root = nil
        stack = []
        xml_scope_stack = []
        node_count = 0
        total_ns_decls = 0
        while @pos < @len
          if @src.getbyte(@pos) == 60 # '<'
            if starts_with?("<!--")
              close = @src.index("-->", @pos + 4)
              raise ValidationError, "unterminated XML comment" if close.nil?
              @pos = close + 3
            elsif starts_with?("<?")
              close = @src.index("?>", @pos + 2)
              raise ValidationError, "unterminated XML processing instruction" if close.nil?
              @pos = close + 2
            elsif starts_with?("<![CDATA[")
              close = @src.index("]]>", @pos + 9)
              raise ValidationError, "unterminated CDATA" if close.nil?
              txt = @src.byteslice(@pos + 9, close - @pos - 9).to_s
              if !stack.empty?
                node_count += 1
                raise ValidationError, "XML node count exceeds limit" if node_count > MAX_NODES
                stack[stack.length - 1].children << XmlNode.new(:text, "", [], EMPTY_HASH, EMPTY_HASH, txt, EMPTY_HASH)
              end
              @pos = close + 3
            elsif starts_with?("<!DOCTYPE") || starts_with?("<!ENTITY")
              raise ValidationError, "DOCTYPE and ENTITY declarations are forbidden in SAML XML"
            elsif starts_with?("</")
              @pos += 2
              name = read_name
              skip_ws
              raise ValidationError, "expected '>'" unless @pos < @len && @src.getbyte(@pos) == 62
              @pos += 1
              raise ValidationError, "unexpected closing tag </#{name}>" if stack.empty?
              top = stack.pop
              xml_scope_stack.pop
              raise ValidationError, "mismatched closing tag </#{name}> for <#{top.raw_name}>" if top.raw_name != name
            else
              @pos += 1
              name = read_name
              raise ValidationError, "empty tag name" if name.empty?
              node_count += 1
              raise ValidationError, "XML node count exceeds limit" if node_count > MAX_NODES
              raise ValidationError, "XML nesting depth exceeds limit" if stack.length >= MAX_DEPTH
              parent_ns = stack.empty? ? EMPTY_HASH : stack[stack.length - 1].ns_scope
              parent_xml = xml_scope_stack.empty? ? EMPTY_HASH : xml_scope_stack[xml_scope_stack.length - 1]
              attrs = []
              ns_decls = nil
              local_xml = nil
              self_closing = false

              loop do
                skip_ws
                raise ValidationError, "unexpected EOF in start tag <#{name}>" if @pos >= @len
                b = @src.getbyte(@pos)
                if b == 62 # '>'
                  @pos += 1
                  break
                elsif b == 47 && @pos + 1 < @len && @src.getbyte(@pos + 1) == 62 # '/>'
                  self_closing = true
                  @pos += 2
                  break
                end
                aname = read_name
                raise ValidationError, "expected attribute name in <#{name}>" if aname.empty?
                skip_ws
                raise ValidationError, "expected '=' after attribute #{aname}" unless @pos < @len && @src.getbyte(@pos) == 61
                @pos += 1
                skip_ws
                aval = read_attr_value
                if aname == "xmlns"
                  total_ns_decls += 1
                  raise ValidationError, "XML namespace declaration count exceeds limit" if total_ns_decls > MAX_NAMESPACES
                  ns_decls ||= {}
                  ns_decls[""] = aval
                elsif aname.start_with?("xmlns:")
                  total_ns_decls += 1
                  raise ValidationError, "XML namespace declaration count exceeds limit" if total_ns_decls > MAX_NAMESPACES
                  pfx = aname.byteslice(6, aname.bytesize - 6).to_s
                  ns_decls ||= {}
                  ns_decls[pfx] = aval
                else
                  raise ValidationError, "XML attribute count exceeds limit" if attrs.length >= MAX_ATTRS
                  attrs << [aname, aval]
                  if aname.start_with?("xml:")
                    xlocal = aname.byteslice(4, aname.bytesize - 4).to_s
                    local_xml ||= {}
                    local_xml[xlocal] = [aname, aval]
                  end
                end
              end

              if ns_decls.nil?
                ns_decls = EMPTY_HASH
                ns_scope = parent_ns
              else
                ns_scope = {}
                parent_ns.each { |k, v| ns_scope[k] = v }
                ns_decls.each { |k, v| ns_scope[k] = v }
                raise ValidationError, "XML active namespace scope exceeds limit" if ns_scope.length > MAX_NAMESPACES
              end

              if local_xml.nil?
                active_xml = parent_xml
              else
                active_xml = {}
                parent_xml.each { |k, v| active_xml[k] = v }
                local_xml.each { |k, v| active_xml[k] = v }
                raise ValidationError, "XML xml:* attribute scope exceeds limit" if active_xml.length > MAX_NAMESPACES
              end

              node = XmlNode.new(:element, name, attrs, ns_decls, ns_scope, "", parent_xml)
              if stack.empty?
                raise ValidationError, "multiple root elements" unless root.nil?
                root = node
              else
                stack[stack.length - 1].children << node
              end
              unless self_closing
                stack << node
                xml_scope_stack << active_xml
              end
            end
          else
            lt = @src.index("<", @pos)
            stop = lt.nil? ? @len : lt
            raw_txt = @src.byteslice(@pos, stop - @pos).to_s
            @pos = stop
            if !stack.empty?
              node_count += 1
              raise ValidationError, "XML node count exceeds limit" if node_count > MAX_NODES
              stack[stack.length - 1].children << XmlNode.new(:text, "", [], EMPTY_HASH, EMPTY_HASH, XmlUtil.unescape(raw_txt), EMPTY_HASH)
            end
          end
        end
        raise ValidationError, "unclosed XML tags" unless stack.empty?
        raise ValidationError, "empty XML document" if root.nil?
        root
      end

      private

      def starts_with?(lit)
        n = lit.bytesize
        return false if @pos + n > @len
        i = 0
        while i < n
          return false if @src.getbyte(@pos + i) != lit.getbyte(i)
          i += 1
        end
        true
      end

      def skip_ws
        while @pos < @len
          b = @src.getbyte(@pos)
          break unless b == 32 || b == 9 || b == 10 || b == 13
          @pos += 1
        end
      end

      def read_name
        start = @pos
        while @pos < @len
          b = @src.getbyte(@pos)
          break if b == 32 || b == 9 || b == 10 || b == 13 || b == 61 || b == 62 || b == 47 || b == 60
          @pos += 1
        end
        @src.byteslice(start, @pos - start).to_s
      end

      def read_attr_value
        raise ValidationError, "expected quote for attribute value" if @pos >= @len
        q = @src.getbyte(@pos)
        raise ValidationError, "expected quote for attribute value" unless q == 34 || q == 39
        @pos += 1
        start = @pos
        while @pos < @len && @src.getbyte(@pos) != q
          @pos += 1
        end
        raise ValidationError, "unterminated attribute value" if @pos >= @len
        val = @src.byteslice(start, @pos - start).to_s
        @pos += 1
        # XML attribute-value normalization: a literal line end or tab is a space, a referenced one (`&#xA;`) is not.
        XmlUtil.unescape(val.gsub("\r\n", "\n").tr("\t\n\r", "   "))
      end
    end

    # Exclusive (xml-exc-c14n#) and Inclusive (REC-xml-c14n-20010315) XML
    # Canonicalization 1.0, sufficient for XML-DSig verification in SAML 2.0.
    module C14n
      # Exclusive C14N writes an inherited namespace again on every sibling that uses it, so the output can outgrow
      # the parsed input many times over; it is built before the signature is checked, so unverified input bounds it.
      MAX_OUTPUT_BYTES = 4 * 1_048_576

      class Sink
        def initialize(limit)
          @parts = []
          @bytes = 0
          @limit = limit
        end

        def <<(str)
          @bytes += str.bytesize
          raise ValidationError, "Canonicalized XML exceeds maximum size (#{@limit} bytes)" if @bytes > @limit
          @parts << str
          self
        end

        def join
          @parts.join
        end
      end

      def self.canonicalize(node, exclusive: true, inclusive_prefixes: [], exclude_node: nil)
        parts = Sink.new(MAX_OUTPUT_BYTES)
        inc_set = {}
        i = 0
        while i < inclusive_prefixes.length
          p = inclusive_prefixes[i].to_s
          inc_set[p == "#default" ? "" : p] = true
          i += 1
        end
        render_node(node, XmlParser::EMPTY_HASH, exclusive, inc_set, exclude_node, parts, true)
        parts.join
      end

      def self.render_node(node, rendered_ns, exclusive, inc_set, exclude_node, out, is_root = false)
        return if !exclude_node.nil? && node.equal?(exclude_node)
        if node.text?
          out << XmlUtil.escape_text(node.text)
          return
        end

        next_rendered = rendered_ns
        copied_ns = false

        ns_to_emit = []
        if exclusive
          visibly_used = {}
          visibly_used[node.prefix] = true
          ai = 0
          while ai < node.attrs.length
            qname = node.attrs[ai][0]
            c = qname.index(":")
            if c
              apfx = qname.byteslice(0, c).to_s
              visibly_used[apfx] = true unless apfx == "xml"
            end
            ai += 1
          end
          inc_set.each_key do |ipfx|
            visibly_used[ipfx] = true if node.ns_scope.key?(ipfx)
          end
          visibly_used.each_key do |pfx|
            uri = node.ns_scope[pfx]
            if pfx == ""
              cur_uri = uri.nil? ? "" : uri
              prev_uri = rendered_ns[""] || ""
              if cur_uri != prev_uri
                ns_to_emit << ["", cur_uri]
                unless copied_ns
                  next_rendered = {}
                  rendered_ns.each { |k, v| next_rendered[k] = v }
                  copied_ns = true
                end
                next_rendered[""] = cur_uri
              end
            elsif !uri.nil? && !uri.empty? && rendered_ns[pfx] != uri
              ns_to_emit << [pfx, uri]
              unless copied_ns
                next_rendered = {}
                rendered_ns.each { |k, v| next_rendered[k] = v }
                copied_ns = true
              end
              next_rendered[pfx] = uri
            end
          end
        else
          node.ns_scope.each do |pfx, uri|
            if pfx == ""
              prev_uri = rendered_ns[""] || ""
              if uri != prev_uri
                ns_to_emit << ["", uri]
                unless copied_ns
                  next_rendered = {}
                  rendered_ns.each { |k, v| next_rendered[k] = v }
                  copied_ns = true
                end
                next_rendered[""] = uri
              end
            elsif !uri.empty? && rendered_ns[pfx] != uri
              ns_to_emit << [pfx, uri]
              unless copied_ns
                next_rendered = {}
                rendered_ns.each { |k, v| next_rendered[k] = v }
                copied_ns = true
              end
              next_rendered[pfx] = uri
            end
          end
        end

        ns_to_emit.sort! { |a, b| a[0] <=> b[0] }

        # Sort attributes: default/unprefixed (ns="") first by local name, then by (ns_uri, local_name).
        # For Inclusive C14N 1.0 (REC-xml-c14n-20010315 §2.4), carry inherited ancestor xml:* attributes
        # onto the canonicalized subtree root unless overridden locally.
        sorted_attrs = []
        local_xml_keys = nil
        ai = 0
        while ai < node.attrs.length
          pair = node.attrs[ai]
          qname = pair[0]
          val = pair[1]
          c = qname.index(":")
          if c
            apfx = qname.byteslice(0, c).to_s
            alocal = qname.byteslice(c + 1, qname.bytesize - c - 1).to_s
            if apfx == "xml"
              auri = "http://www.w3.org/XML/1998/namespace"
              if is_root && !exclusive
                local_xml_keys ||= {}
                local_xml_keys[alocal] = true
              end
            else
              auri = node.ns_scope[apfx] || ""
            end
            sorted_attrs << [auri, alocal, qname, val]
          else
            sorted_attrs << ["", qname, qname, val]
          end
          ai += 1
        end
        if is_root && !exclusive && !node.ancestor_xml_attrs.empty?
          node.ancestor_xml_attrs.each do |alocal, pair|
            next if local_xml_keys && local_xml_keys[alocal]
            sorted_attrs << ["http://www.w3.org/XML/1998/namespace", alocal, pair[0], pair[1]]
          end
        end
        sorted_attrs.sort! do |a, b|
          cmp = a[0] <=> b[0]
          cmp == 0 ? (a[1] <=> b[1]) : cmp
        end

        out << "<" << node.raw_name
        ni = 0
        while ni < ns_to_emit.length
          pfx = ns_to_emit[ni][0]
          uri = ns_to_emit[ni][1]
          if pfx.empty?
            out << " xmlns=\"" << XmlUtil.escape_attr(uri) << "\""
          else
            out << " xmlns:" << pfx << "=\"" << XmlUtil.escape_attr(uri) << "\""
          end
          ni += 1
        end
        ai = 0
        while ai < sorted_attrs.length
          out << " " << sorted_attrs[ai][2] << "=\"" << XmlUtil.escape_attr(sorted_attrs[ai][3]) << "\""
          ai += 1
        end
        out << ">"

        ci = 0
        while ci < node.children.length
          render_node(node.children[ci], next_rendered, exclusive, inc_set, exclude_node, out, false)
          ci += 1
        end

        out << "</" << node.raw_name << ">"
      end
    end

    class Settings
      attr_accessor :idp_sso_service_url, :idp_cert, :idp_cert_multi,
                    :idp_cert_fingerprint, :idp_cert_fingerprint_algorithm, :sp_entity_id, :issuer,
                    :assertion_consumer_service_url, :name_identifier_format,
                    :idp_entity_id, :soft

      def initialize
        @idp_sso_service_url = nil
        @idp_cert = nil
        @idp_cert_multi = nil
        @idp_cert_fingerprint = nil
        @idp_cert_fingerprint_algorithm = "http://www.w3.org/2000/09/xmldsig#sha1"
        @sp_entity_id = nil
        @issuer = nil
        @assertion_consumer_service_url = nil
        @name_identifier_format = "urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress"
        @idp_entity_id = nil
        @soft = true
      end

      def effective_sp_entity_id
        @sp_entity_id || @issuer
      end
    end

    class Authrequest
      attr_accessor :uuid

      def initialize
        @uuid = "_#{SecureRandom.hex(16)}"
      end

      def request_id
        @uuid
      end

      def create(settings, params = {})
        id = (@uuid && !@uuid.to_s.empty?) ? @uuid.to_s : "_#{SecureRandom.hex(16)}"
        @uuid = id
        issue_instant = Time.now.utc.strftime("%Y-%m-%dT%H:%M:%SZ")
        sp_id = settings.effective_sp_entity_id.to_s
        acs = settings.assertion_consumer_service_url.to_s
        dest = settings.idp_sso_service_url.to_s
        nid_fmt = settings.name_identifier_format.to_s

        xml = +""
        xml << "<samlp:AuthnRequest xmlns:samlp=\"urn:oasis:names:tc:SAML:2.0:protocol\" "
        xml << "xmlns:saml=\"urn:oasis:names:tc:SAML:2.0:assertion\" "
        xml << "ID=\"#{XmlUtil.escape_attr(id)}\" Version=\"2.0\" "
        xml << "IssueInstant=\"#{issue_instant}\" "
        xml << "ProtocolBinding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" "
        unless acs.empty?
          xml << "AssertionConsumerServiceURL=\"#{XmlUtil.escape_attr(acs)}\" "
        end
        unless dest.empty?
          xml << "Destination=\"#{XmlUtil.escape_attr(dest)}\" "
        end
        xml << ">"
        unless sp_id.empty?
          xml << "<saml:Issuer>#{XmlUtil.escape_text(sp_id)}</saml:Issuer>"
        end
        unless nid_fmt.empty?
          xml << "<samlp:NameIDPolicy Format=\"#{XmlUtil.escape_attr(nid_fmt)}\" AllowCreate=\"true\"/>"
        end
        xml << "</samlp:AuthnRequest>"

        defl = Zlib::Deflate.new(Zlib::DEFAULT_COMPRESSION, -Zlib::MAX_WBITS)
        begin
          deflated = defl.deflate(xml, Zlib::FINISH)
        ensure
          defl.close
        end
        encoded = Base64.strict_encode64(deflated)
        query_parts = ["SAMLRequest=#{XmlUtil.url_encode(encoded)}"]
        if params.is_a?(Hash)
          params.each do |k, v|
            next if v.nil?
            query_parts << "#{XmlUtil.url_encode(k.to_s)}=#{XmlUtil.url_encode(v.to_s)}"
          end
        end
        sep = dest.include?("?") ? "&" : "?"
        "#{dest}#{sep}#{query_parts.join("&")}"
      end
    end

    class Metadata
      def generate(settings)
        sp_id = XmlUtil.escape_attr(settings.effective_sp_entity_id.to_s)
        acs = XmlUtil.escape_attr(settings.assertion_consumer_service_url.to_s)
        nid = XmlUtil.escape_text(settings.name_identifier_format.to_s)

        xml = +""
        xml << "<?xml version='1.0' encoding='UTF-8'?>\n"
        xml << "<md:EntityDescriptor xmlns:md=\"urn:oasis:names:tc:SAML:2.0:metadata\" entityID=\"#{sp_id}\">\n"
        xml << "  <md:SPSSODescriptor AuthnRequestsSigned=\"false\" WantAssertionsSigned=\"true\" protocolSupportEnumeration=\"urn:oasis:names:tc:SAML:2.0:protocol\">\n"
        unless nid.empty?
          xml << "    <md:NameIDFormat>#{nid}</md:NameIDFormat>\n"
        end
        xml << "    <md:AssertionConsumerService Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" Location=\"#{acs}\" index=\"0\" isDefault=\"true\"/>\n"
        xml << "  </md:SPSSODescriptor>\n"
        xml << "</md:EntityDescriptor>\n"
        xml
      end
    end

    class Attributes
      def initialize(attrs = {})
        @attributes = attrs
      end

      def all
        @attributes
      end

      def single(name)
        vals = @attributes[name.to_s]
        return nil if vals.nil? || vals.empty?
        vals[0]
      end

      def [](name)
        single(name)
      end

      def multi(name)
        @attributes[name.to_s]
      end

      def include?(name)
        @attributes.key?(name.to_s)
      end
    end

    class Response
      SAMLP_NS = "urn:oasis:names:tc:SAML:2.0:protocol"
      SAML_NS  = "urn:oasis:names:tc:SAML:2.0:assertion"
      DS_NS    = "http://www.w3.org/2000/09/xmldsig#"
      EC_NS    = "http://www.w3.org/2001/10/xml-exc-c14n#"
      XSI_NS   = "http://www.w3.org/2001/XMLSchema-instance"
      SUCCESS_STATUS = "urn:oasis:names:tc:SAML:2.0:status:Success"
      BEARER_METHOD  = "urn:oasis:names:tc:SAML:2.0:cm:bearer"

      attr_reader :errors, :nameid, :settings, :attributes, :in_response_to

      def initialize(response, options = nil, settings: nil, allowed_clock_drift: nil, matches_request_id: nil)
        @raw_response = response.to_s
        @settings = settings || (options.is_a?(Hash) ? options[:settings] : nil)
        drift = !allowed_clock_drift.nil? ? allowed_clock_drift : (options.is_a?(Hash) ? options[:allowed_clock_drift] : nil)
        @allowed_clock_drift = drift.nil? ? 0.0 : drift.to_f.abs
        req_id = if !matches_request_id.nil?
          matches_request_id
        elsif options.is_a?(Hash)
          options.key?(:matches_request_id) ? options[:matches_request_id] : options["matches_request_id"]
        else
          nil
        end
        @matches_request_id = req_id.nil? ? nil : req_id.to_s
        @errors = []
        @nameid = nil
        @in_response_to = nil
        @attributes = Attributes.new({})
        @valid = false
      end

      def is_valid?
        # Not cached: as ruby-saml, a second call checks the validity window again.
        @errors = []
        @nameid = nil
        @in_response_to = nil
        @attributes = Attributes.new({})
        # A bound that trips while the signature is checked (C14n::Sink) is a failed validation, not an exception.
        @valid = begin
          validate_response
        rescue ValidationError => e
          raise unless soft?
          fail_with(e.message)
        end
      end

      private

      def fail_with(msg)
        @errors << msg
        # As ruby-saml's append_error: a settings `soft = false` raises the first failure.
        raise ValidationError, msg unless soft?
        false
      end

      def soft?
        @settings.nil? || @settings.soft != false
      end

      def validate_response
        return fail_with("Blank SAMLResponse") if @raw_response.strip.empty?
        return fail_with("Missing SAML settings") if @settings.nil?
        if @raw_response.bytesize > XmlParser::MAX_XML_BYTES * 2
          return fail_with("SAMLResponse exceeds maximum size")
        end

        xml_str = decode_base64_clean(@raw_response)
        return fail_with("Empty decoded SAMLResponse") if xml_str.empty?
        if xml_str.bytesize > XmlParser::MAX_XML_BYTES
          return fail_with("Decoded SAMLResponse exceeds maximum size")
        end

        doc = nil
        begin
          doc = XmlParser.parse(xml_str)
        rescue ValidationError => e
          return fail_with("Malformed SAML XML: #{e.message}")
        end

        unless doc.local_name == "Response" && doc.namespace_uri == SAMLP_NS
          return fail_with("Root element is not samlp:Response")
        end
        @in_response_to = doc.attr("InResponseTo")

        # 1. Status must be Success
        status = doc.first_child("Status", SAMLP_NS)
        status_code = status ? status.first_child("StatusCode", SAMLP_NS) : nil
        status_val = status_code ? status_code.attr("Value") : nil
        unless status_val == SUCCESS_STATUS
          return fail_with("SAML Status is not Success (#{status_val})")
        end

        # 2. Destination must match ACS URL if present
        dest = doc.attr("Destination")
        acs_url = @settings.assertion_consumer_service_url.to_s
        return fail_with("The response has an empty Destination value") if !dest.nil? && dest.empty?
        if !dest.nil? && !acs_url.empty? && dest != acs_url
          return fail_with("Destination '#{dest}' does not match ACS URL '#{acs_url}'")
        end

        # 3. Exactly one direct Assertion (blocks XSW multi-assertion smuggling)
        assertions = doc.child_elements("Assertion", SAML_NS)
        return fail_with("Expected exactly 1 SAML Assertion, found #{assertions.length}") unless assertions.length == 1
        assertion = assertions[0]

        # 4. Verify XML-DSig signature(s) (if both Response and Assertion are signed, verify both)
        resp_sigs = doc.child_elements("Signature", DS_NS)
        assert_sigs = assertion.child_elements("Signature", DS_NS)
        if assert_sigs.empty? && resp_sigs.empty?
          return fail_with("Missing XML Signature on Response or Assertion")
        end
        return fail_with("Multiple XML Signatures on Assertion") if assert_sigs.length > 1
        return fail_with("Multiple XML Signatures on Response") if resp_sigs.length > 1
        if !assert_sigs.empty?
          return false unless verify_xml_signature(doc, assert_sigs[0], assertion)
        end
        if !resp_sigs.empty?
          return false unless verify_xml_signature(doc, resp_sigs[0], doc)
        end

        # 4b. Issuer check on the signed Assertion when idp_entity_id is configured
        expected_issuer = @settings.idp_entity_id.to_s
        unless expected_issuer.empty?
          issuer_node = assertion.first_child("Issuer", SAML_NS)
          issuer_val = issuer_node ? issuer_node.inner_text.strip : ""
          if issuer_val != expected_issuer
            return fail_with("Issuer '#{issuer_val}' does not match expected IdP entity ID '#{expected_issuer}'")
          end
        end

        # 4c. InResponseTo binding on Response when matches_request_id is supplied
        unless @matches_request_id.nil?
          return fail_with("Expected request ID cannot be empty") if @matches_request_id.empty?
          if @in_response_to.nil? || @in_response_to != @matches_request_id
            return fail_with("Response InResponseTo '#{@in_response_to}' does not match expected request ID '#{@matches_request_id}'")
          end
        end

        # 5. Conditions (NotBefore / NotOnOrAfter / AudienceRestriction) on the signed Assertion
        now = Time.now.to_f
        conditions = assertion.first_child("Conditions", SAML_NS)
        if conditions
          nb_str = conditions.attr("NotBefore")
          if nb_str && !nb_str.empty?
            nb = XmlUtil.parse_iso8601_utc(nb_str)
            return fail_with("Invalid NotBefore timestamp") if nb.nil?
            return fail_with("Assertion not yet valid (NotBefore #{nb_str})") if now + @allowed_clock_drift < nb
          end
          noa_str = conditions.attr("NotOnOrAfter")
          if noa_str && !noa_str.empty?
            noa = XmlUtil.parse_iso8601_utc(noa_str)
            return fail_with("Invalid NotOnOrAfter timestamp") if noa.nil?
            return fail_with("Assertion expired (NotOnOrAfter #{noa_str})") if now - @allowed_clock_drift >= noa
          end
        end

        sp_id = @settings.effective_sp_entity_id.to_s
        unless sp_id.empty?
          return fail_with("Missing Conditions / AudienceRestriction (expected #{sp_id})") if conditions.nil?
          aud_restrictions = conditions.child_elements("AudienceRestriction", SAML_NS)
          return fail_with("Missing AudienceRestriction (expected #{sp_id})") if aud_restrictions.empty?
          ri = 0
          while ri < aud_restrictions.length
            auds = aud_restrictions[ri].child_elements("Audience", SAML_NS)
            restriction_matched = false
            ai = 0
            while ai < auds.length
              if auds[ai].inner_text.strip == sp_id
                restriction_matched = true
                break
              end
              ai += 1
            end
            return fail_with("Audience mismatch (expected #{sp_id})") unless restriction_matched
            ri += 1
          end
        end

        # 6. Subject / SubjectConfirmationData / NameID
        subject = assertion.first_child("Subject", SAML_NS)
        return fail_with("Missing Subject in Assertion") if subject.nil?

        confirmations = subject.child_elements("SubjectConfirmation", SAML_NS)
        # ruby-saml requires one bearer confirmation with SubjectConfirmationData; none at all fails too
        return fail_with("A valid SubjectConfirmation was not found on this Response") if confirmations.empty?
        begin
          # Not every confirmation's InResponseTo: a holder-of-key one beside the matching bearer is no bearer to check.
          valid_bearer = false
          last_err = nil
          ci = 0
          while ci < confirmations.length
            conf = confirmations[ci]
            method_attr = conf.attr("Method").to_s
            if !method_attr.empty? && method_attr != BEARER_METHOD
              ci += 1
              next
            end
            scd = conf.first_child("SubjectConfirmationData", SAML_NS)
            if scd.nil?
              last_err = @matches_request_id.nil? ? nil : "Missing SubjectConfirmationData InResponseTo"
              ci += 1
              next
            end
            if scd
              scd_nb_str = scd.attr("NotBefore")
              if scd_nb_str && !scd_nb_str.empty?
                scd_nb = XmlUtil.parse_iso8601_utc(scd_nb_str)
                if scd_nb.nil? || now + @allowed_clock_drift < scd_nb
                  last_err = "SubjectConfirmationData is not yet valid"
                  ci += 1
                  next
                end
              end
              if !@matches_request_id.nil?
                scd_irt = scd.attr("InResponseTo")
                if scd_irt.nil? || scd_irt != @matches_request_id
                  last_err = "SubjectConfirmationData InResponseTo mismatch"
                  ci += 1
                  next
                end
              end
              recip = scd.attr("Recipient")
              if !recip.nil? && !recip.empty? && !acs_url.empty? && recip != acs_url
                last_err = "SubjectConfirmationData Recipient mismatch"
                ci += 1
                next
              end
              scd_noa_str = scd.attr("NotOnOrAfter")
              if scd_noa_str && !scd_noa_str.empty?
                scd_noa = XmlUtil.parse_iso8601_utc(scd_noa_str)
                if scd_noa.nil?
                  last_err = "Invalid SubjectConfirmationData NotOnOrAfter"
                  ci += 1
                  next
                end
                if now - @allowed_clock_drift >= scd_noa
                  last_err = "SubjectConfirmationData expired"
                  ci += 1
                  next
                end
              end
            end
            valid_bearer = true
            break
          end
          return fail_with(last_err || "A valid SubjectConfirmation was not found on this Response") unless valid_bearer
        end

        # 7. Require AuthnStatement on the verified assertion
        authn = assertion.first_child("AuthnStatement", SAML_NS)
        if authn.nil?
          return fail_with("Missing AuthnStatement in Assertion")
        end
        session_noa_str = authn.attr("SessionNotOnOrAfter")
        if session_noa_str && !session_noa_str.empty?
          session_noa = XmlUtil.parse_iso8601_utc(session_noa_str)
          return fail_with("Invalid SessionNotOnOrAfter timestamp") if session_noa.nil?
          if now >= session_noa + @allowed_clock_drift
            return fail_with("The attributes have expired, based on the SessionNotOnOrAfter of the AuthnStatement of this Response")
          end
        end

        nid_node = subject.first_child("NameID", SAML_NS)
        return fail_with("Missing NameID in Subject") if nid_node.nil?
        @nameid = nid_node.inner_text.strip
        return fail_with("Empty NameID") if @nameid.empty?

        # 8. Extract AttributeStatement attributes from the verified assertion
        attrs_map = {}
        attr_stmts = assertion.child_elements("AttributeStatement", SAML_NS)
        si = 0
        while si < attr_stmts.length
          attr_nodes = attr_stmts[si].child_elements("Attribute", SAML_NS)
          ai = 0
          while ai < attr_nodes.length
            an = attr_nodes[ai]
            key = an.attr("Name").to_s
            unless key.empty?
              vals = attrs_map[key] || []
              vnodes = an.child_elements("AttributeValue", SAML_NS)
              vi = 0
              while vi < vnodes.length
                vnode = vnodes[vi]
                name_ids = vnode.child_elements("NameID", SAML_NS)
                if !name_ids.empty?
                  ni = 0
                  while ni < name_ids.length
                    nid = name_ids[ni]
                    nq = nid.attr("NameQualifier")
                    ntext = nid.inner_text
                    vals << (nq && !nq.empty? ? "#{nq}/#{ntext}" : ntext)
                    ni += 1
                  end
                else
                  nil_attr = vnode.attr_ns("nil", XSI_NS)
                  if vnode.child_elements.empty? && (nil_attr == "true" || nil_attr == "1")
                    vals << nil
                  else
                    vals << vnode.inner_text
                  end
                end
                vi += 1
              end
              attrs_map[key] = vals
            end
            ai += 1
          end
          si += 1
        end
        @attributes = Attributes.new(attrs_map)

        true
      end

      def verify_xml_signature(doc, sig_node, expected_target)
        signed_info = sig_node.first_child("SignedInfo", DS_NS)
        sig_value_node = sig_node.first_child("SignatureValue", DS_NS)
        return fail_with("Missing SignedInfo or SignatureValue") if signed_info.nil? || sig_value_node.nil?

        c14n_node = signed_info.first_child("CanonicalizationMethod", DS_NS)
        sig_method_node = signed_info.first_child("SignatureMethod", DS_NS)
        refs = signed_info.child_elements("Reference", DS_NS)
        return fail_with("Invalid SignedInfo structure") if c14n_node.nil? || sig_method_node.nil? || refs.length != 1

        ref = refs[0]
        uri = ref.attr("URI").to_s
        return fail_with("Signature Reference URI must be a fragment (#id)") unless uri.start_with?("#") && uri.bytesize > 1
        ref_id = uri.byteslice(1, uri.bytesize - 1).to_s

        # Anti-XSW: ID must be unique in the entire XML document AND match expected_target!
        matched_nodes = doc.find_by_id(ref_id, [])
        return fail_with("Duplicate or missing ID '#{ref_id}'") unless matched_nodes.length == 1
        target = matched_nodes[0]
        return fail_with("Signature does not cover the Response or Assertion") unless target.equal?(expected_target)

        # Verify Transforms in declared order and compute Reference DigestValue.
        # Per XMLDSig Core, when a remaining node-set is serialized without a
        # canonicalization transform, Inclusive Canonical XML 1.0 is the default,
        # and enveloped-signature removal applies only when explicitly declared
        # (and before canonicalization turns the node-set into octets).
        exclusive_ref = false
        inc_prefixes_ref = []
        exclude_sig = nil
        c14n_seen = false
        transforms_node = ref.first_child("Transforms", DS_NS)
        if transforms_node
          tlist = transforms_node.child_elements("Transform", DS_NS)
          ti = 0
          while ti < tlist.length
            alg = tlist[ti].attr("Algorithm").to_s
            if alg == "http://www.w3.org/2000/09/xmldsig#enveloped-signature"
              if c14n_seen
                return fail_with("Invalid XML Transform order: enveloped-signature cannot follow canonicalization")
              end
              exclude_sig = sig_node
            elsif alg == "http://www.w3.org/2001/10/xml-exc-c14n#" || alg == "http://www.w3.org/2001/10/xml-exc-c14n#WithComments"
              if c14n_seen
                return fail_with("Multiple canonicalization transforms are not supported")
              end
              c14n_seen = true
              exclusive_ref = true
              inc_node = tlist[ti].first_child("InclusiveNamespaces", EC_NS)
              if inc_node && inc_node.attr("PrefixList")
                inc_prefixes_ref = inc_node.attr("PrefixList").to_s.strip.split(/\s+/)
              end
            elsif alg == "http://www.w3.org/TR/2001/REC-xml-c14n-20010315" || alg == "http://www.w3.org/TR/2001/REC-xml-c14n-20010315#WithComments"
              if c14n_seen
                return fail_with("Multiple canonicalization transforms are not supported")
              end
              c14n_seen = true
              exclusive_ref = false
              inc_prefixes_ref = []
            else
              return fail_with("Unsupported XML Transform algorithm: #{alg}")
            end
            ti += 1
          end
        end

        digest_method_node = ref.first_child("DigestMethod", DS_NS)
        digest_value_node = ref.first_child("DigestValue", DS_NS)
        return fail_with("Missing DigestMethod or DigestValue") if digest_method_node.nil? || digest_value_node.nil?

        digest_alg = digest_method_node.attr("Algorithm").to_s
        canon_target = C14n.canonicalize(target, exclusive: exclusive_ref, inclusive_prefixes: inc_prefixes_ref, exclude_node: exclude_sig)
        computed_digest_bin = compute_digest(digest_alg, canon_target)
        return fail_with("Unsupported DigestMethod: #{digest_alg}") if computed_digest_bin.nil?

        expected_digest_b64 = strip_ws(digest_value_node.inner_text)
        computed_digest_b64 = Base64.strict_encode64(computed_digest_bin)
        unless constant_time_eq(computed_digest_b64, expected_digest_b64)
          return fail_with("Digest mismatch for Reference #{uri}")
        end

        # Canonicalize SignedInfo and verify RSA signature against IdP cert
        c14n_alg = c14n_node.attr("Algorithm").to_s
        exclusive_si = if c14n_alg == "http://www.w3.org/2001/10/xml-exc-c14n#" || c14n_alg == "http://www.w3.org/2001/10/xml-exc-c14n#WithComments"
          true
        elsif c14n_alg == "http://www.w3.org/TR/2001/REC-xml-c14n-20010315" || c14n_alg == "http://www.w3.org/TR/2001/REC-xml-c14n-20010315#WithComments"
          false
        else
          return fail_with("Unsupported CanonicalizationMethod: #{c14n_alg}")
        end
        inc_prefixes_si = []
        inc_si_node = c14n_node.first_child("InclusiveNamespaces", EC_NS)
        if inc_si_node && inc_si_node.attr("PrefixList")
          inc_prefixes_si = inc_si_node.attr("PrefixList").to_s.strip.split(/\s+/)
        end
        canon_signed_info = C14n.canonicalize(signed_info, exclusive: exclusive_si, inclusive_prefixes: inc_prefixes_si)

        sig_alg = sig_method_node.attr("Algorithm").to_s
        rsa_digest = rsa_digest_name(sig_alg)
        return fail_with("Unsupported SignatureMethod: #{sig_alg}") if rsa_digest.nil?

        sig_bytes = decode_base64_clean(sig_value_node.inner_text)
        certs = load_idp_certs
        certs = fingerprinted_embedded_certs(sig_node) if certs.empty?
        return fail_with("No valid IdP certificate configured") if certs.empty?

        ci = 0
        while ci < certs.length
          begin
            pub = certs[ci].public_key
            return true if pub.verify(rsa_digest, sig_bytes, canon_signed_info)
          rescue StandardError
            # Try next configured cert
          end
          ci += 1
        end

        fail_with("Signature validation failed")
      end

      def load_idp_certs
        raws = []
        if @settings.idp_cert && !@settings.idp_cert.to_s.strip.empty?
          raws << @settings.idp_cert.to_s
        end
        if @settings.idp_cert_multi.is_a?(Hash)
          signing = @settings.idp_cert_multi[:signing] || @settings.idp_cert_multi["signing"]
          if signing.is_a?(Array)
            i = 0
            while i < signing.length
              raws << signing[i].to_s
              i += 1
            end
          end
        end
        certs = []
        i = 0
        while i < raws.length
          pem = normalize_pem_cert(raws[i])
          begin
            certs << OpenSSL::X509::Certificate.new(pem)
          rescue StandardError
            # Skip unparseable cert
          end
          i += 1
        end
        certs
      end

      # As ruby-saml with only idp_cert_fingerprint set: trust the certificate the signature carries when its
      # digest under idp_cert_fingerprint_algorithm matches the configured fingerprint.
      def fingerprinted_embedded_certs(sig_node)
        want = @settings.idp_cert_fingerprint.to_s.gsub(/[^a-zA-Z0-9]/, "").downcase
        return [] if want.empty?
        found = []
        nodes = sig_node.find_all("X509Certificate", DS_NS)
        i = 0
        while i < nodes.length
          begin
            cert = OpenSSL::X509::Certificate.new(normalize_pem_cert(nodes[i].inner_text))
            bin = compute_digest(@settings.idp_cert_fingerprint_algorithm.to_s, cert.to_der)
            found << cert if !bin.nil? && bin.unpack1("H*") == want
          rescue StandardError
            # Skip an unparseable embedded cert
          end
          i += 1
        end
        found
      end

      def normalize_pem_cert(raw)
        s = raw.to_s.strip
        return s if s.include?("-----BEGIN CERTIFICATE-----")
        clean = strip_ws(s)
        "-----BEGIN CERTIFICATE-----\n#{clean}\n-----END CERTIFICATE-----\n"
      end

      def compute_digest(alg, data)
        if alg == "http://www.w3.org/2001/04/xmlenc#sha256"
          OpenSSL::Digest::SHA256.digest(data)
        elsif alg == "http://www.w3.org/2000/09/xmldsig#sha1"
          OpenSSL::Digest::SHA1.digest(data)
        elsif alg == "http://www.w3.org/2001/04/xmldsig-more#sha384"
          OpenSSL::Digest::SHA384.digest(data)
        elsif alg == "http://www.w3.org/2001/04/xmlenc#sha512"
          OpenSSL::Digest::SHA512.digest(data)
        else
          nil
        end
      end

      def rsa_digest_name(alg)
        if alg == "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256"
          "SHA256"
        elsif alg == "http://www.w3.org/2000/09/xmldsig#rsa-sha1"
          "SHA1"
        elsif alg == "http://www.w3.org/2001/04/xmldsig-more#rsa-sha384"
          "SHA384"
        elsif alg == "http://www.w3.org/2001/04/xmldsig-more#rsa-sha512"
          "SHA512"
        else
          nil
        end
      end

      def strip_ws(str)
        out = +""
        s = str.to_s
        i = 0
        n = s.bytesize
        while i < n
          b = s.getbyte(i)
          out << b.chr unless b == 32 || b == 9 || b == 10 || b == 13
          i += 1
        end
        out
      end

      def decode_base64_clean(str)
        Base64.strict_decode64(strip_ws(str))
      end

      def constant_time_eq(a, b)
        return false if a.bytesize != b.bytesize
        diff = 0
        i = 0
        while i < a.bytesize
          diff = diff | (a.getbyte(i) ^ b.getbyte(i))
          i += 1
        end
        diff == 0
      end
    end
  end
end
