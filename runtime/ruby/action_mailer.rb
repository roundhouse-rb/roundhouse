# frozen_string_literal: true
# ActionMailer runtime — the delivery-capture slice.
#
# Rails' mailer machinery is method_missing at both ends (class-side
# `BanNotification.notify(...)` proxies to `new.notify(...)`, and
# delivery routes through delivery-method plugins). This runtime keeps
# the statically-resolvable core: `mail(opts)` builds a Message value
# object from the header options, and `deliver_now`/`deliver_later`
# hand it to the environment's delivery method: `:test` appends it to
# `ActionMailer::Base.deliveries` (what emitted tests assert against),
# `:smtp`, `:sendmail` and `:file` send it (runtime/ruby/action_mailer_delivery.rb).
#
# The class-side call idiom is grounded at emit
# (`apply_mailer_class_side_lowering` synthesizes `def self.notify` →
# `new.notify(...)` wrappers on mailer classes), so nothing here is
# reflective.
#
# A mailer action's templates are rendered at compile time into the
# parts `mail` receives (`lower::mailer_templates`), with the class's
# `default` headers merged under the action's own.
require_relative "action_mailer_delivery"

module ActionMailer
  # One built mail. Header values are stored verbatim from the mail()
  # opts — raw SQL-style honesty: the corpus interpolates arbitrary
  # strings here, and nothing downstream needs them re-typed.
  # One part of a multipart message: its rendered template.
  class Part
    def initialize(body, mime)
      @body = body
      @mime = mime
    end

    def body
      @body
    end

    def decoded
      @body
    end

    def mime_type
      @mime
    end
  end

  # One header of a built mail, as `Mail::Message#[]` answers it.
  class Header
    def initialize(name, value)
      @name = name
      @value = value
    end

    def name
      @name
    end

    def value
      @value
    end
  end

  # One attachment of a mail, as Mail's attachment `Part` answers it.
  class MailAttachment
    def initialize(filename, content_type, binary, body)
      @filename = filename
      @content_type = content_type
      @binary = binary
      @body = body
      @derived = false
    end

    def filename
      @filename
    end

    def body
      @body
    end

    def decoded
      @body
    end

    def mime_type
      @content_type
    end

    # The Content-Type field's value, as Mail writes it: `text/*` takes the charset, a type the filename chose takes
    # the filename too.
    def content_type
      MailAttachment.params(@content_type, MailAttachment.type_params(@content_type, @derived ? @filename : nil)).gsub(";\r\n ", "; ")
    end

    def __derive
      @derived = true
      self
    end

    def self.type_params(type, filename)
      out = []
      out << "charset=UTF-8" if type.start_with?("text/")
      out << "filename=" + MailAttachment.quoted(filename) unless filename.nil?
      out
    end

    def self.params(value, params)
      params.empty? ? value : value + ";\r\n " + params.join(";\r\n ")
    end

    # A filename as a MIME parameter: quoted when it holds a space or a tspecial, as Mail's ParameterHash writes it.
    def self.quoted(name)
      raise NotImplementedError, "an attachment filename outside ASCII is written RFC 2231-encoded, which is not modeled" unless name.ascii_only?
      # Not escaped here: Mail writes these unescaped, doubled or as `=0D=0A`, and folds that header differently.
      raise NotImplementedError, "an attachment filename with a quote, backslash or control character is not modeled" if name.match?(/["\\\x00-\x1f\x7f]/)
      name.match?(/[ ()<>@,;:\\"\/\[\]?=]/) ? "\"" + name + "\"" : name
    end

    # This attachment as a part of the mail: a binary type base64, any other 7bit when it can be, as Mail negotiates.
    def __encoded
      out = "Content-Type: " + MailAttachment.params(@content_type, MailAttachment.type_params(@content_type, @derived ? @filename : nil)) + "\r\n"
      disposition = "Content-Disposition: attachment;\r\n filename=" + MailAttachment.quoted(@filename) + "\r\n"
      if @binary
        return out + "Content-Transfer-Encoding: base64\r\n" + disposition + "\r\n" + [@body].pack("m").gsub("\n", "\r\n")
      end
      text = @body.gsub("\r\n", "\n").gsub("\r", "\n")
      if Message.seven_bit?(text)
        return out + "Content-Transfer-Encoding: 7bit\r\n" + disposition + "\r\n" + text.gsub("\n", "\r\n")
      end
      if Message.quoted_printable_cost(text) <= 4.0 / 3
        return out + "Content-Transfer-Encoding: quoted-printable\r\n" + disposition + "\r\n" + [text].pack("M").gsub("\n", "\r\n")
      end
      out + "Content-Transfer-Encoding: base64\r\n" + disposition + "\r\n" + [text].pack("m").gsub("\n", "\r\n")
    end
  end

  # A mail's attachments, as Mail's `AttachmentsList`: `attachments["a.zip"] = data`, or a Hash of `mime_type:` and
  # `content:`. The filename's extension picks the type (mini_mime's, for the extensions below) and whether it is
  # binary, which decides the transfer encoding even when `mime_type:` names another type, as in Mail.
  class MailAttachments
    def initialize
      @list = []
    end

    def []=(name, value)
      ext = name.include?(".") ? name.split(".").last.to_s.downcase : ""
      derived = MailAttachments.type_for(ext)
      raise NotImplementedError, "the type of an attachment named #{name} is not known (mini_mime's table is not carried whole)" if derived.nil?
      binary = !["txt", "log", "ics", "js", "md", "tsv"].include?(ext)
      if value.is_a?(Hash)
        keys = value.keys
        k = 0
        while k < keys.length
          key = keys[k]
          raise NotImplementedError, "attachment option #{key} is not modeled" unless key == :mime_type || key == :content
          k += 1
        end
        given = value[:mime_type]
        built = MailAttachment.new(name, given.nil? ? derived : given.to_s, binary, value[:content].to_s)
        built.__derive if given.nil?
        @list << built
      else
        @list << MailAttachment.new(name, derived, binary, value.to_s).__derive
      end
      value
    end

    def [](name)
      rows = __list
      i = 0
      while i < rows.length
        return rows[i] if rows[i].filename == name
        i += 1
      end
      nil
    end

    def each
      rows = __list
      i = 0
      n = rows.length
      while i < n
        yield rows[i]
        i += 1
      end
      rows
    end

    def size
      @list.length
    end

    def length
      @list.length
    end

    def empty?
      @list.empty?
    end

    def __list
      @list
    end

    # In the order Mail writes them (`PartsList#sort!` by the mail's `parts_order`): `text/plain`, `text/enriched` and
    # `text/html` first, each in the order added, then the rest as added.
    def __sorted
      order = ["text/plain", "text/enriched", "text/html", ""]
      rows = __list
      out = []
      o = 0
      while o < order.length
        i = 0
        while i < rows.length
          type = rows[i].mime_type.downcase
          rank = order.index(type)
          out << rows[i] if (rank.nil? ? "" : type) == order[o]
          i += 1
        end
        o += 1
      end
      out
    end

    def __take(other)
      rows = other.__list
      i = 0
      while i < rows.length
        @list << rows[i]
        i += 1
      end
      self
    end

    def self.type_for(ext)
      case ext
      when "7z" then "application/x-7z-compressed"
      when "avi" then "video/x-msvideo"
      when "bmp" then "image/bmp"
      when "bz2" then "application/x-bzip2"
      when "css" then "text/css"
      when "csv" then "text/csv"
      when "doc" then "application/msword"
      when "docx" then "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
      when "eml" then "message/rfc822"
      when "eps" then "application/postscript"
      when "epub" then "application/epub+zip"
      when "gif" then "image/gif"
      when "gz" then "application/gzip"
      when "htm", "html" then "text/html"
      when "ics" then "text/calendar"
      when "jpeg", "jpg" then "image/jpeg"
      when "js" then "text/javascript"
      when "json" then "application/json"
      when "key" then "application/x-iwork-keynote-sffkey"
      when "log", "txt" then "text/plain"
      when "m4a" then "audio/mp4"
      when "md" then "text/markdown"
      when "mov" then "video/quicktime"
      when "mp3" then "audio/mpeg"
      when "mp4" then "application/mp4"
      when "mpeg" then "video/mpeg"
      when "numbers" then "application/x-iwork-numbers-sffnumbers"
      when "odp" then "application/vnd.oasis.opendocument.presentation"
      when "ods" then "application/vnd.oasis.opendocument.spreadsheet"
      when "odt" then "application/vnd.oasis.opendocument.text"
      when "ogg" then "audio/ogg"
      when "otf" then "font/otf"
      when "pages" then "application/x-iwork-pages-sffpages"
      when "pdf" then "application/pdf"
      when "png" then "image/png"
      when "ppt" then "application/vnd.ms-powerpoint"
      when "pptx" then "application/vnd.openxmlformats-officedocument.presentationml.presentation"
      when "rar" then "application/x-rar-compressed"
      when "rtf" then "application/rtf"
      when "svg" then "image/svg+xml"
      when "tar" then "application/x-tar"
      when "tgz" then "application/x-gtar"
      when "tif", "tiff" then "image/tiff"
      when "ttf" then "font/ttf"
      when "tsv" then "text/tab-separated-values"
      when "vcf" then "text/x-vcard"
      when "wav" then "audio/wav"
      when "webm" then "audio/webm"
      when "webp" then "image/webp"
      when "woff" then "font/woff"
      when "woff2" then "font/woff2"
      when "xls" then "application/vnd.ms-excel"
      when "xlsx" then "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
      when "xml" then "application/xml"
      when "yaml", "yml" then "text/x-yaml"
      when "zip" then "application/zip"
      end
    end
  end

  # What `mail.delivery_method` answers, as Mail's delivery method object: a built-in method by its Symbol, or the app's
  # own class by its name (`message.delivery_method(Klass, options)`), with the settings the delivery reads, which
  # `settings.merge!` changes in place.
  class DeliveryMethod
    def initialize(method, class_name, settings)
      @method = method
      @class_name = class_name
      @settings = settings
    end

    def settings
      @settings
    end

    def settings=(value)
      @settings = value
      value
    end

    def __method
      @method
    end

    def __class_name
      @class_name
    end
  end

  # One built mail, as ActionMailer's `Mail::Message` answers it: address
  # headers as Arrays of bare addresses, and with both a text and an html
  # template, a multipart/alternative whose own body is empty.
  class Message
    def initialize(opts, text_body = nil, html_body = nil)
      @to = Message.addresses(opts[:to])
      @from = Message.addresses(opts[:from])
      @cc = Message.addresses(opts[:cc])
      @bcc = Message.addresses(opts[:bcc])
      @reply_to = Message.addresses(opts[:reply_to])
      # Not the bare addresses alone: the headers a delivery writes keep a display name as given (`Bot <bot@x>`).
      @written = { "To" => Message.written(opts[:to]), "From" => Message.written(opts[:from]), "Cc" => Message.written(opts[:cc]), "Reply-To" => Message.written(opts[:reply_to]) }
      @subject = opts[:subject]
      @headers = {}
      @mailer = nil
      @null = false
      @perform_deliveries = true
      @raise_delivery_errors = true
      @delivery = nil
      @attachments = MailAttachments.new
      @text_body = text_body
      @html_body = html_body
      given = opts[:body]
      @body = if !text_body.nil? && !html_body.nil?
        ""
      elsif !text_body.nil?
        text_body
      elsif !html_body.nil?
        html_body
      else
        given.nil? ? "" : given.to_s
      end
    end

    # `"Name <a@example.com>, b@example.com"` → `["a@example.com", "b@example.com"]`; nil stays nil.
    def self.addresses(value)
      list = Message.written(value)
      return nil if list.nil?
      list.map do |text|
        open = Message.angle_open(text)
        close = open.nil? ? nil : text.index(">", open)
        open.nil? || close.nil? ? text : text[open + 1, close - open - 1].to_s
      end
    end

    # Where a mailbox's angle address opens: the first `<` outside its quoted display name (`"Ann <boss>" <a@x>`).
    def self.angle_open(text)
      quoted = false
      escaped = false
      found = nil
      text.chars.each_with_index do |c, i|
        if escaped
          escaped = false
        elsif quoted && c == "\\"
          escaped = true
        elsif c == "\""
          quoted = !quoted
        elsif !quoted && c == "<" && found.nil?
          found = i
        end
      end
      found
    end

    # A header's mailboxes: split at each comma outside a quoted name or an angle address, each stripped.
    def self.mailboxes(text)
      out = []
      current = ""
      quoted = false
      angled = false
      escaped = false
      text.chars.each do |c|
        if escaped
          escaped = false
        elsif quoted && c == "\\"
          escaped = true
        elsif c == "\""
          quoted = !quoted
        elsif !quoted && c == "<"
          angled = true
        elsif !quoted && c == ">"
          angled = false
        elsif !quoted && !angled && c == ","
          out << current.strip
          current = ""
          next
        end
        current = current + c
      end
      out << current.strip
      out.reject(&:empty?)
    end

    def to
      @to
    end

    def from
      @from
    end

    def cc
      @cc
    end

    def bcc
      @bcc
    end

    def reply_to
      @reply_to
    end

    def subject
      @subject
    end

    # Headers a mailer added (`headers("X-Priority" => "1")`), by name.
    def headers
      @headers
    end

    def add_header(name, value)
      # Not an added header: Mail's `headers["Bcc"]` names the Bcc, which goes to the envelope and never the message.
      if name.to_s.downcase == "bcc"
        given = Message.addresses(value)
        @bcc = (@bcc || []) + given unless given.nil?
        return value
      end
      @headers[name] = value
      value
    end

    # `message["To"]`: an added header, or an address header `mail` set, by
    # name in any case; nil when the mail has none. The subject is
    # `subject` (its value is stored as given, untyped).
    def [](name)
      key = name.downcase
      found = nil
      @headers.each { |given, value| found = Header.new(given, value) if found.nil? && given.downcase == key }
      return found unless found.nil?
      value = case key
      when "to" then Message.joined(@to)
      when "from" then Message.joined(@from)
      when "cc" then Message.joined(@cc)
      when "bcc" then Message.joined(@bcc)
      when "reply-to" then Message.joined(@reply_to)
      end
      value.nil? ? nil : Header.new(name, value)
    end

    def self.joined(list)
      list.nil? ? nil : list.join(", ")
    end

    # The mailboxes as given, a comma-separated list split, each stripped; nil stays nil.
    def self.written(value)
      return nil if value.nil?
      list = value.is_a?(Array) ? value : [value]
      out = []
      list.each { |item| Message.mailboxes(item.to_s).each { |box| out << box } }
      out
    end

    # Every address the mail goes to, as Mail's `smtp_envelope_to` answers it: To, then Cc, then Bcc.
    def envelope_to
      out = []
      [@to, @cc, @bcc].each { |list| list.each { |a| out << a } unless list.nil? }
      out
    end

    # The mail as Mail's `encoded` writes it, CRLF-terminated: its headers in Mail's order, then the body, or the
    # multipart/alternative of its text and html parts. `date`, `message_id` and `boundary` are the delivery's.
    def encoded(date, message_id, boundary, inner)
      out = "Date: " + date + "\r\n"
      ["From", "Reply-To", "To", "Cc"].each do |name|
        list = @written[name]
        next if list.nil? || list.empty?
        # Not as addresses: Mail parses no address out of a line break and writes the field unstructured, =0D=0A.
        if list.any? { |item| item.include?("\r") || item.include?("\n") }
          out = out + Message.unstructured(name, list.join(", "))
        else
          out = out + name + ": " + list.map { |item| Message.encoded_address(item) }.join(", \r\n ") + "\r\n"
        end
      end
      out = out + "Message-ID: <" + message_id + ">\r\n"
      # Not with the added headers: Mail writes these message-id fields after Message-ID, an id per folded line.
      ["In-Reply-To", "References"].each do |field|
        @headers.each do |name, value|
          next unless name.to_s.downcase == field.downcase
          text = value.is_a?(Array) ? value.join(" ") : value.to_s
          # Not the bracketed ids alone: Mail brackets a bare one (`b2@x` is `<b2@x>`), and drops a `(comment)`.
          ids = text.gsub(/\([^()]*\)/, " ").scan(/<[^<>]*>|[^\s<>,]+/).map { |id| id.start_with?("<") ? id : "<" + id + ">" }
          # Not as ids when the value holds a line break: written unstructured, it reaches the wire as =0D=0A.
          raw = ids.empty? || text.include?("\r") || text.include?("\n")
          # Not bracketed when a bare id quotes its local part (`"a b"@x`): Mail cannot read it as ids and writes the text.
          raw = true if text.gsub(/\([^()]*\)/, " ").gsub(/<[^<>]*>/, "").include?("\"")
          out = out + (raw ? Message.unstructured(field, text) : field + ": " + ids.join("\r\n ") + "\r\n")
        end
      end
      subject = @subject
      out = out + Message.unstructured("Subject", subject.to_s) unless subject.nil?
      out = out + "MIME-Version: 1.0\r\n"
      # Not beside the Subject: Mail sorts a field it does not know after every one it does.
      added = ""
      @headers.each do |name, value|
        next if ["in-reply-to", "references"].include?(name.to_s.downcase)
        added = added + Message.unstructured(name.to_s, value.to_s)
      end
      unless @attachments.empty?
        out = out + "Content-Type: multipart/mixed;\r\n boundary=\"" + boundary + "\";\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n" + added + "\r\n"
        out = out + "\r\n--" + boundary + "\r\n"
        if multipart?
          out = out + "Content-Type: multipart/alternative;\r\n boundary=\"" + inner + "\"\r\nContent-Transfer-Encoding: 7bit\r\n\r\n"
          out = out + "\r\n--" + inner + "\r\n" + Message.encoded_part(@text_body.to_s, "text/plain", "")
          out = out + "\r\n--" + inner + "\r\n" + Message.encoded_part(@html_body.to_s, "text/html", "")
          out = out + "\r\n--" + inner + "--\r\n"
        else
          out = out + Message.encoded_part(@body.to_s, @html_body.nil? ? "text/plain" : "text/html", "")
        end
        @attachments.__sorted.each { |attachment| out = out + "\r\n--" + boundary + "\r\n" + attachment.__encoded }
        return out + "\r\n--" + boundary + "--\r\n"
      end
      if multipart?
        out = out + "Content-Type: multipart/alternative;\r\n boundary=\"" + boundary + "\";\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n" + added + "\r\n"
        out = out + "\r\n--" + boundary + "\r\n" + Message.encoded_part(@text_body.to_s, "text/plain", "")
        out = out + "\r\n--" + boundary + "\r\n" + Message.encoded_part(@html_body.to_s, "text/html", "")
        out + "\r\n--" + boundary + "--\r\n"
      else
        out + Message.encoded_part(@body.to_s, @html_body.nil? ? "text/plain" : "text/html", added)
      end
    end

    # One body with its Content-Type and Content-Transfer-Encoding headers, encoded as Mail negotiates it: 7bit for
    # ASCII lines of at most 998 bytes, else the cheaper of quoted-printable and base64 (quoted-printable on a tie).
    def self.encoded_part(body, mime, added)
      head = "Content-Type: " + mime + ";\r\n charset=UTF-8\r\n"
      text = body.gsub("\r\n", "\n").gsub("\r", "\n")
      if Message.seven_bit?(text)
        return head + "Content-Transfer-Encoding: 7bit\r\n" + added + "\r\n" + text.gsub("\n", "\r\n")
      end
      if Message.quoted_printable_cost(text) <= 4.0 / 3
        return head + "Content-Transfer-Encoding: quoted-printable\r\n" + added + "\r\n" + [text].pack("M").gsub("\n", "\r\n")
      end
      head + "Content-Transfer-Encoding: base64\r\n" + added + "\r\n" + [text].pack("m").gsub("\n", "\r\n")
    end

    def self.seven_bit?(text)
      text.ascii_only? && text.split("\n").all? { |line| line.bytesize <= 998 }
    end

    # Mail's `QuotedPrintable.cost`: a byte that needs no escape costs one, any other three, per byte of the text.
    def self.quoted_printable_cost(text)
      plain = text.count("\t\n\r -<>-~")
      ((text.bytesize - plain) * 3 + plain).to_f / text.bytesize
    end

    # An unstructured header as Mail's UnstructuredField writes it: its words folded to 78 columns with the name, a
    # non-ASCII value as one Q word per line, CR and LF as `=0D` and `=0A`; none when the value is empty.
    def self.unstructured(name, value)
      return "" if value.empty?
      encode = !value.ascii_only?
      words = []
      value.split(/[ \t]/).each_with_index do |word, i|
        word = " " + word if encode && i > 0
        if encode && word.ascii_only?
          word.scan(/.{7}|.+$/).each { |piece| words << piece }
        else
          words << word
        end
      end
      lines = []
      prepend = name.length + 2
      until words.empty?
        limit = encode ? 78 - prepend - 12 : 78 - prepend
        line = ""
        first = true
        until words.empty?
          word = words.first.to_s
          word = Message.q_word(word) if encode
          word = word.gsub("\r", "=0D").gsub("\n", "=0A")
          break if !line.empty? && line.length + word.length + 1 > limit
          words.shift
          if first
            first = false
          elsif !encode
            line = line + " "
          end
          line = line + word
        end
        lines << (encode ? "=?UTF-8?Q?" + line + "?=" : line)
        prepend = 0
      end
      name + ": " + lines.join("\r\n ") + "\r\n"
    end

    # Mail's Q encoding of one word: quoted-printable, with `"()?_` escaped and a space as `_`.
    def self.q_word(word)
      [word].pack("M").gsub("=\n", "").gsub("\"", "=22").gsub("(", "=28").gsub(")", "=29").gsub("?", "=3F").gsub("_", "=5F").gsub(" ", "_")
    end

    # `Name <a@example.com>` with a non-ASCII name as one `=?UTF-8?B?…?=` word, as Mail writes an address.
    def self.encoded_address(item)
      open = Message.angle_open(item)
      return item if open.nil? || item.ascii_only?
      name = item[0, open].to_s.strip
      # Not encoded with its quotes: Mail encodes the display name a quoted string stands for.
      name = name[1, name.length - 2].to_s.gsub(/\\(.)/, "\\1") if name.length >= 2 && name.start_with?("\"") && name.end_with?("\"")
      "=?UTF-8?B?" + [name].pack("m0") + "?= " + item[open, item.length - open].to_s
    end

    def body
      @body
    end

    def multipart?
      !@text_body.nil? && !@html_body.nil?
    end

    def text_part
      multipart? ? Part.new(@text_body.to_s, "text/plain") : nil
    end

    def html_part
      multipart? ? Part.new(@html_body.to_s, "text/html") : nil
    end

    # Rails' :test delivery semantics — collect, don't transmit. Both
    # return the message so `X.notify(...).deliver_now` chains stay
    # value-shaped. `deliver_later` has no queue in a single-process
    # runtime; immediate collection is the honest equivalent.
    #
    # A mail a mailer built is delivered through it, which runs its
    # delivery callbacks (`before_deliver`, …) around `__push`.
    def deliver_now
      mailer = @mailer
      mailer.nil? ? __push : mailer.__deliver(self)
    end

    def deliver_later
      deliver_now
    end

    # Collects the mail; a null one (`NullMail`: an action that built no
    # mail) is not collected and answers nil.
    def __push
      return nil if @null
      ActionMailer::Base.__deliver_message(self) if @perform_deliveries
      self
    end

    # Mail's switch: a mail an after_action turns off still runs its
    # delivery callbacks, and is not sent (lobsters' blocklist check).
    def perform_deliveries
      @perform_deliveries
    end

    def perform_deliveries=(value)
      @perform_deliveries = value
    end

    def __link(mailer)
      @mailer = mailer
      self
    end

    def __mailer
      @mailer
    end

    def attachments
      @attachments
    end

    # What a mailer action answers is this mail too: `MessageDelivery#message` is itself.
    def message
      self
    end

    def raise_delivery_errors
      @raise_delivery_errors
    end

    def raise_delivery_errors=(value)
      @raise_delivery_errors = value
      value
    end

    # `delivery_method` reads this mail's delivery (as the class's settings give it, until one is chosen);
    # `delivery_method(:smtp, address: …)` chooses a built-in one with those settings.
    def delivery_method(method = nil, settings = nil)
      unless method.nil?
        @delivery = DeliveryMethod.new(method, nil, settings.nil? ? {} : settings)
        return @delivery
      end
      current = @delivery
      return current unless current.nil?
      built = Message.delivery_for(nil, nil)
      @delivery = built
      built
    end

    # `message.delivery_method(Klass, options)` with the app's own delivery class, by its name (`ingest` writes the
    # call so): delivering the mail runs `Klass.new(options).deliver!(mail)`.
    # A built-in method's Symbol held in a local reaches here by its name too (`Symbol#name`).
    def __delivery_class(name, settings)
      return delivery_method if name.nil?
      given = settings.nil? ? {} : settings
      builtin = case name
      when "smtp" then :smtp
      when "sendmail" then :sendmail
      when "file" then :file
      when "test" then :test
      end
      @delivery = builtin.nil? ? DeliveryMethod.new(nil, name, given) : DeliveryMethod.new(builtin, nil, given)
      @delivery
    end

    # Rails' `wrap_delivery_behavior!`: `method` (else the class's), with the class's settings for it under `options`.
    # Not the caller's Hash itself: a later change to it does not reach the mail.
    def self.delivery_for(method, options)
      chosen = method.nil? ? ActionMailer::Base.delivery_method : method
      settings = chosen == :smtp ? ActionMailer::Base.smtp_settings.dup : {}
      settings = settings.merge(options) unless options.nil?
      DeliveryMethod.new(chosen, nil, settings)
    end

    def __wrap_delivery(method, options)
      @delivery = Message.delivery_for(method, options)
      @perform_deliveries = ActionMailer::Base.perform_deliveries
      @raise_delivery_errors = ActionMailer::Base.raise_delivery_errors
      self
    end

    def __nullify
      @null = true
      self
    end
  end

  # Rails' `cattr_accessor`s, read and written from a mailer instance: `self.perform_deliveries = false` (forem's
  # before_action) sets the one value every mailer reads, not one of its own. A module of their own, not methods of
  # Base beside its class-side readers of the same names.
  module DeliverySwitches
    def perform_deliveries=(value)
      ActionMailer::Base.perform_deliveries = value
      value
    end

    def perform_deliveries
      ActionMailer::Base.perform_deliveries
    end

    def raise_delivery_errors=(value)
      ActionMailer::Base.raise_delivery_errors = value
      value
    end

    def raise_delivery_errors
      ActionMailer::Base.raise_delivery_errors
    end
  end

  class Base
    include DeliverySwitches

    # Class-body DSL (`default from: ...`) — accepted and ignored when
    # an ingest ever carries it through (today it's dropped upstream).
    def self.default(opts = nil)
      nil
    end

    # ActionMailer's own defaults (`ActionMailer::Base.default_params`); a mailer with `default` entries answers them
    # merged over these (`lower::mailer_templates`).
    def self.base_default_params
      { mime_version: "1.0", charset: "UTF-8", content_type: "text/plain", parts_order: ["text/plain", "text/enriched", "text/html"] }
    end

    def default_params
      ActionMailer::Base.base_default_params
    end

    # The :test-style delivery log. Lazy-init on first read (top-level
    # assignment at require time is a load-order trap under AOT).
    def self.deliveries
      ActionMailer::Base.__deliveries
    end

    # Not each mailer's own: Rails' test delivery log is one, which every mailer's `deliveries` answers.
    def self.__deliveries
      @deliveries ||= []
    end

    # Sends `mail` as the environment's `config.action_mailer` says: `:test` collects it, another method sends it, and
    # a failure raises unless `raise_delivery_errors` is off.
    # Delivery settings an initializer assigns (`ActionMailer::Base.smtp_settings = …`), over the config the app's
    # environment gives. Not each mailer's own: an initializer sets them on ActionMailer::Base, which every mailer answers.
    def self.delivery_method=(value)
      ActionMailer::Base.__delivery_method_given = value
      value
    end

    def self.delivery_method
      given = ActionMailer::Base.__delivery_method_given
      given.nil? ? Rails.application.action_mailer_delivery_method : given
    end

    def self.__delivery_method_given=(value)
      @delivery_method = value
      value
    end

    def self.__delivery_method_given
      @delivery_method
    end

    def self.smtp_settings=(value)
      ActionMailer::Base.__smtp_settings_given = value
      value
    end

    def self.smtp_settings
      given = ActionMailer::Base.__smtp_settings_given
      given.nil? ? Rails.application.action_mailer_smtp_settings : given
    end

    def self.__smtp_settings_given=(value)
      @smtp_settings = value
      value
    end

    def self.__smtp_settings_given
      @smtp_settings
    end

    def self.perform_deliveries=(value)
      ActionMailer::Base.__perform_deliveries_given = value
      value
    end

    def self.perform_deliveries
      given = ActionMailer::Base.__perform_deliveries_given
      given.nil? ? Rails.application.action_mailer_perform_deliveries : given
    end

    def self.__perform_deliveries_given=(value)
      @perform_deliveries = value
      value
    end

    def self.__perform_deliveries_given
      @perform_deliveries
    end

    def self.raise_delivery_errors=(value)
      ActionMailer::Base.__raise_delivery_errors_given = value
      value
    end

    def self.raise_delivery_errors
      given = ActionMailer::Base.__raise_delivery_errors_given
      given.nil? ? Rails.application.action_mailer_raise_delivery_errors : given
    end

    def self.__raise_delivery_errors_given=(value)
      @raise_delivery_errors = value
      value
    end

    def self.__raise_delivery_errors_given
      @raise_delivery_errors
    end

    # Not the class's `perform_deliveries` here: as in Mail, the mail's own switch decides, which `mail` copied from
    # the class and an after_action may have changed (`__push` reads it).
    def self.__deliver_message(mail)
      delivery = mail.delivery_method
      method = delivery.__method
      if method == :test
        ActionMailer::Base.deliveries.push(mail)
        return nil
      end
      begin
        name = delivery.__class_name
        if name.nil?
          ActionMailer::Delivery.deliver(method.nil? ? :smtp : method, mail, delivery.settings)
        else
          mailer = mail.__mailer
          raise ArgumentError, "no mailer delivers through #{name}" if mailer.nil?
          mailer.__deliver_through(name, delivery.settings, mail)
        end
      rescue StandardError => e
        raise e if mail.raise_delivery_errors
      end
      nil
    end

    # The mail is kept as `message`, for the after callbacks; headers
    # given before it was built are added to it.
    def mail(opts = nil, text_body = nil, html_body = nil)
      current = @_message
      # Not rebuilt by a bare `mail` once the action built one: Rails answers that mail, which an after_action reads (lobsters' blocklist check).
      return current if opts.nil? && @_mail_was_called && current
      given = opts || {}
      built = Message.new(given, text_body, html_body).__link(self)
      # Not a fresh list: Rails' `mail` fills the message `attachments[…] =` already wrote to.
      built.attachments.__take(current.attachments) unless current.nil?
      built.__wrap_delivery(given[:delivery_method], given[:delivery_method_options])
      __headers.each { |name, value| built.add_header(name, value) }
      @_message = built
      @_mail_was_called = true
      built
    end

    def attachments
      message.attachments
    end

    # Never nil, as Rails' `message` (the mail its constructor makes): one read before `mail` is a blank mail.
    def message
      current = @_message
      return current unless current.nil?
      built = Message.new({}, nil, nil).__link(self)
      @_message = built
      built
    end

    # The mail the action built, else a null one: `message` alone is never nil.
    def __mail_or_null
      @_mail_was_called ? message : __null_mail
    end

    # What an action that built no mail answers, as Rails' `NullMail`:
    # delivering it runs the delivery callbacks and sends nothing.
    def __null_mail
      built = Message.new({}, nil, nil).__link(self).__nullify
      @_message = built
      built
    end

    # Delivers `mail` through the app's delivery class `name`; a mailer whose code chooses one overrides it
    # (`lower::mail_delivery_classes`).
    def __deliver_through(name, settings, mail)
      raise ArgumentError, "no delivery method #{name}"
    end

    # Delivers `mail`; a mailer with delivery callbacks overrides it
    # (`ingest::mailer_callbacks`).
    def __deliver(mail)
      mail.__push
    end

    # The action this mailer runs, which the generated callback chain sets
    # (`ingest::mailer_callbacks`).
    def action_name
      (@_action_name || @_called_action).to_s
    end

    # The action a mailer whose `mail` looks its template up runs, the
    # outermost: what `action_name` answers without a callback chain
    # (`lower::mailer_templates`).
    def __called(name)
      @_called_action = name if @_called_action.nil?
      nil
    end

    # Starts the action's chain, or answers false while another action
    # runs: a public method called from inside one is a plain call, as in
    # Rails, where only processing an action runs the callbacks.
    #
    # Only a mailer the class side or `with` built processes an action, as
    # in Rails: `Mailer.new.action` is a plain call too.
    def __start_action(name)
      return false unless @_processing && @_action_name.nil?
      @_action_name = name
      @_message = nil
      @_mail_was_called = false
      @_headers = {}
      true
    end

    # Ends the chain `__start_action` started.
    def __end_action
      @_action_name = nil
      nil
    end

    # `headers("X-Priority" => "1")` adds them; `headers["X"] = value`
    # adds one through the answer.
    def headers(values = nil)
      values.each { |name, value| __add_header(name, __header_text(name, value)) } unless values.nil?
      Headers.new(self)
    end

    # A list value as the mail gem writes it: a message-id list
    # (`References`, `In-Reply-To`) folds one id per line, any other
    # field joins with ", " (lobsters' reply mail sets `References` to the
    # thread's ids).
    def __header_text(name, value)
      return value.to_s unless value.is_a?(Array)
      parts = []
      value.each { |part| parts << part.to_s }
      field = name.downcase
      # Not folded here: the delivery folds a message-id list itself, and reads a line break as text to encode.
      separator = field == "references" || field == "in-reply-to" ? " " : ", "
      parts.join(separator)
    end

    def __headers
      @_headers ||= {}
    end

    def __add_header(name, value)
      __headers[name] = value
      built = @_message
      built.add_header(name, value) unless built.nil?
      value
    end

    def params
      @params ||= {}
    end

    def _with_params(params)
      @params = params
      __processing
    end

    # Marks a mailer the class side (`Mailer.action(...)`) or `with` built:
    # its actions run their chains. What a helper kept for the mail before
    # it (`ActionController::Current.view_state`) is not this one's.
    def __processing
      Thread.current[:ac_mail_view_state] = nil
      @_processing = true
      self
    end
  end

  # What `headers` answers: `headers["X"] = value` adds a header to the
  # mail, or to the one `mail` will build.
  class Headers
    def initialize(mailer)
      @mailer = mailer
    end

    def []=(name, value)
      @mailer.__add_header(name, value)
    end

    def [](name)
      @mailer.__headers[name]
    end
  end
end
