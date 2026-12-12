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
    def encoded(date, message_id, boundary)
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

    def __nullify
      @null = true
      self
    end
  end

  class Base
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

    def self.__deliver_message(mail)
      return nil unless ActionMailer::Base.perform_deliveries
      method = ActionMailer::Base.delivery_method
      if method == :test
        ActionMailer::Base.deliveries.push(mail)
        return nil
      end
      begin
        ActionMailer::Delivery.deliver(method, mail, ActionMailer::Base.smtp_settings)
      rescue StandardError => e
        raise e if ActionMailer::Base.raise_delivery_errors
      end
      nil
    end

    # The mail is kept as `message`, for the after callbacks; headers
    # given before it was built are added to it.
    def mail(opts = nil, text_body = nil, html_body = nil)
      current = @_message
      # Not rebuilt by a bare `mail` once the action built one: Rails answers that mail, which an after_action reads (lobsters' blocklist check).
      return current if opts.nil? && current
      built = Message.new(opts || {}, text_body, html_body).__link(self)
      __headers.each { |name, value| built.add_header(name, value) }
      @_message = built
      built
    end

    def message
      @_message
    end

    # What an action that built no mail answers, as Rails' `NullMail`:
    # delivering it runs the delivery callbacks and sends nothing.
    def __null_mail
      built = Message.new({}, nil, nil).__link(self).__nullify
      @_message = built
      built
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
      separator = field == "references" || field == "in-reply-to" ? "\r\n " : ", "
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
    # its actions run their chains.
    def __processing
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
