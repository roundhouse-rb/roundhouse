# frozen_string_literal: true
# Mail's interceptors and observers, and the writers an interceptor changes a mail with. Only a tree whose app
# registers one carries this file (`project::apply_mail_hooks`): it reopens action_mailer.rb's classes.
#
# As `Mail::Message#deliver`: each interceptor's `delivering_email(mail)`, then the delivery unless `perform_deliveries`
# is off, then each observer's `delivered_email(mail)`, all inside the mailer's delivery callbacks. An observer hears of
# a mail that was held back, or whose failure `raise_delivery_errors` silenced; an interceptor's own error always raises.
module ActionMailer
  class Header
    def to_s
      value
    end

    def decoded
      value
    end

    # This header as `encoded` writes it. Not skipped when empty, as one `mail` was given is: Mail writes the bare name.
    def __line
      value.empty? ? name + ": \r\n" : Message.unstructured(name, value)
    end
  end

  # What `message.header` answers: the mail's headers by name.
  class MailHeader
    def initialize(mail)
      @mail = mail
    end

    def [](name)
      @mail[name]
    end

    def []=(name, value)
      @mail[name] = value
    end

    def to_s
      raise NotImplementedError, "a mail's whole header as text is not modeled"
    end
  end

  class Message
    # Not the list itself: Mail answers a copy whose `<<` alone changes the mail (`ingest::mail_hooks` writes that call as
    # `__append_address`), so any other change to it raises here instead of being lost, or kept, unlike Mail's.
    def self.shown(list)
      list.nil? ? nil : list.dup.freeze
    end

    def to
      Message.shown(@to)
    end

    def from
      Message.shown(@from)
    end

    def cc
      Message.shown(@cc)
    end

    def bcc
      Message.shown(@bcc)
    end

    def reply_to
      Message.shown(@reply_to)
    end

    def to_addrs
      (@to || []).dup.freeze
    end

    def from_addrs
      (@from || []).dup.freeze
    end

    def cc_addrs
      (@cc || []).dup.freeze
    end

    def bcc_addrs
      (@bcc || []).dup.freeze
    end

    def destinations
      envelope_to.freeze
    end

    def to=(value)
      @to = __written("To", value)
      value
    end

    def from=(value)
      @from = __written("From", value)
      value
    end

    def cc=(value)
      @cc = __written("Cc", value)
      value
    end

    def bcc=(value)
      @bcc = __written("Bcc", value)
      value
    end

    def reply_to=(value)
      @reply_to = __written("Reply-To", value)
      value
    end

    # Keeps an address header as given, for `encoded`, and answers its bare addresses; nil removes it.
    def __written(name, value)
      found = Message.addresses(value)
      unless found.nil?
        # Not taken as Mail's unparsed field: it keeps the old header beside the new one, and mails the old addresses.
        raise NotImplementedError, "the #{name} address #{value.inspect} is not one Mail can read" if found.any? { |a| a.empty? || a.match?(/\s/) }
      end
      @written[name] = Message.written(value)
      found
    end

    # `message.to << address`.
    def __append_address(field, address)
      name = field == "reply_to" ? "Reply-To" : field.capitalize
      kept = @written[name]
      kept = Message.written(@bcc) if kept.nil? && name == "Bcc"
      raise NoMethodError, "undefined method '<<' for nil" if kept.nil?
      raise ArgumentError, "Need to pass an address" if address.nil?
      list = kept + [address.to_s]
      case field
      when "to" then self.to = list
      when "from" then self.from = list
      when "cc" then self.cc = list
      when "bcc" then self.bcc = list
      else self.reply_to = list
      end
      nil
    end

    # Mail answers no subject for an empty one, and writes none.
    def subject=(value)
      text = value.nil? ? "" : value.to_s
      @subject = text.empty? ? nil : text
      value
    end

    def body=(value)
      raise NotImplementedError, "replacing the body of a multipart mail is not modeled" if multipart? || !attachments.empty?
      text = value.nil? ? "" : value.to_s
      @text_body = text unless @text_body.nil?
      @html_body = text unless @html_body.nil?
      @body = text
      value
    end

    def mime_type
      return "multipart/mixed" unless attachments.empty?
      return "multipart/alternative" if multipart?
      @html_body.nil? ? "text/plain" : "text/html"
    end

    def header
      MailHeader.new(self)
    end

    # `message.headers("X-A" => "1")` sets each, and answers the Hash it was given.
    def headers(values = nil)
      given = values.nil? ? {} : values
      given.each { |name, value| self[name] = value }
      given
    end

    # The headers set on the built mail that Mail has no field class for, in order: a name set twice is written twice.
    def __set_headers
      @set_headers ||= []
    end

    def __remove_header(key)
      @headers = @headers.reject { |name, _value| Message.field_key(name) == key }
      @set_headers = __set_headers.reject { |header| Message.field_key(header.name) == key }
      nil
    end

    def self.field_name(name)
      name.to_s.tr("_", "-")
    end

    def self.field_key(name)
      Message.field_name(name).downcase
    end

    # Fields Mail writes in places of their own, or reads the message by.
    def self.modeled_field?(key)
      return false if key.start_with?("content-") || key.start_with?("resent-")
      !["date", "message-id", "mime-version", "sender", "return-path", "received", "comments", "keywords"].include?(key)
    end

    def []=(name, value)
      key = Message.field_key(name)
      raise NotImplementedError, "the mail header #{Message.field_name(name)} is not modeled" unless Message.modeled_field?(key)
      case key
      when "to" then self.to = value
      when "from" then self.from = value
      when "cc" then self.cc = value
      when "bcc" then self.bcc = value
      when "reply-to" then self.reply_to = value
      when "subject" then self.subject = value
      when "in-reply-to", "references"
        __remove_header(key)
        @headers[key == "references" ? "References" : "In-Reply-To"] = Message.field_text(value, " ") unless value.nil?
      else
        if value.nil?
          __remove_header(key)
        else
          __set_headers << Header.new(Message.field_name(name), Message.field_text(value, ", "))
        end
      end
      value
    end

    def self.field_text(value, separator)
      return value.to_s unless value.is_a?(Array)
      parts = []
      value.each { |part| parts << part.to_s }
      parts.join(separator)
    end

    def [](name)
      key = Message.field_key(name)
      raise NotImplementedError, "the mail header #{Message.field_name(name)} is not modeled" unless Message.modeled_field?(key)
      found = []
      @headers.each { |given, value| found << Header.new(given.to_s, value.to_s) if Message.field_key(given) == key }
      __set_headers.each { |header| found << header if Message.field_key(header.name) == key }
      raise NotImplementedError, "the mail header #{Message.field_name(name)} is set more than once, which Mail answers as an Array" if found.length > 1
      return found[0] unless found.empty?
      case key
      when "to" then __shown_field("To", @to)
      when "from" then __shown_field("From", @from)
      when "cc" then __shown_field("Cc", @cc)
      when "bcc" then __shown_field("Bcc", @bcc)
      when "reply-to" then __shown_field("Reply-To", @reply_to)
      when "subject"
        subject = @subject
        subject.nil? ? nil : Header.new("Subject", subject.to_s)
      end
    end

    # Not the bare addresses: Mail's field keeps each display name.
    def __shown_field(name, bare)
      list = @written[name]
      list = bare if list.nil?
      list.nil? ? nil : Header.new(name, list.join(", "))
    end

    # Delivers whatever `perform_deliveries` and `raise_delivery_errors` say, as `Mail::Message#deliver!`.
    def deliver_now!
      @bang = true
      begin
        deliver_now
      ensure
        @bang = false
      end
    end

    def deliver_later!
      deliver_now!
    end

    # What `__push` calls in place of the plain delivery (`project::apply_mail_hooks`).
    def __deliver_hooked
      ActionMailer::Base.__deliver_hooked(self, @bang == true)
    end

    # What Mail's own delivery methods refuse a mail for, before they open a connection.
    def __envelope_problem
      return nil unless delivery_method.__class_name.nil?
      from = @from
      return "SMTP From address may not be blank: nil" if from.nil? || from.empty?
      envelope_to.empty? ? "SMTP To address may not be blank: []" : nil
    end
  end

  class Base
    # Not each mailer's own list: Mail keeps one, which every mailer's registration writes.
    def self.__interceptors
      @interceptors ||= []
    end

    def self.__observers
      @observers ||= []
    end

    # `to_s`: compiled code names the class (`ingest::mail_hooks`), a script run over the tree gives the class itself.
    def self.register_interceptor(name)
      list = ActionMailer::Base.__interceptors
      list << name.to_s unless list.include?(name.to_s)
      nil
    end

    def self.unregister_interceptor(name)
      ActionMailer::Base.__interceptors.delete(name.to_s)
      nil
    end

    def self.register_observer(name)
      list = ActionMailer::Base.__observers
      list << name.to_s unless list.include?(name.to_s)
      nil
    end

    def self.unregister_observer(name)
      ActionMailer::Base.__observers.delete(name.to_s)
      nil
    end

    # `config.action_mailer.interceptors` and `observers`, nil in an environment that assigns none.
    def self.__register_interceptors(names)
      names.each { |name| ActionMailer::Base.register_interceptor(name) } unless names.nil?
      nil
    end

    def self.__register_observers(names)
      names.each { |name| ActionMailer::Base.register_observer(name) } unless names.nil?
      nil
    end

    def self.__deliver_hooked(mail, bang)
      mailer = mail.__mailer
      raise ArgumentError, "no mailer delivers this mail" if mailer.nil?
      ActionMailer::Base.__interceptors.each { |name| mailer.__intercept(name, mail) }
      if bang || mail.perform_deliveries
        raises = mail.raise_delivery_errors
        problem = mail.__envelope_problem
        if problem.nil?
          mail.raise_delivery_errors = true if bang
          begin
            ActionMailer::Base.__deliver_message(mail)
          ensure
            mail.raise_delivery_errors = raises
          end
        elsif bang || raises
          raise ArgumentError, problem
        end
      end
      ActionMailer::Base.__observers.each { |name| mailer.__observe(name, mail) }
      nil
    end

    # Calls the interceptor `name`; the app's mailers override both (`ingest::mail_hooks`).
    def __intercept(name, mail)
      raise ArgumentError, "no mail interceptor #{name}"
    end

    def __observe(name, mail)
      raise ArgumentError, "no mail observer #{name}"
    end
  end
end
