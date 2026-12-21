# frozen_string_literal: true
# ActionMailer's sending delivery methods, as Mail's `delivery_method :smtp` / `:sendmail` / `:file` send a message:
# the encoded message (`Message#encoded`) to its envelope, from its first From address.
require "socket"
require "securerandom"
require "open3"
require "fileutils"

# Mail's error for a sendmail that exits non-zero, which an app may rescue by name.
module Mail
  class DeliveryError < StandardError
  end
end

module ActionMailer
  module Delivery
    def self.deliver(method, mail, settings)
      date = Time.now.strftime("%a, %d %b %Y %H:%M:%S %z")
      host = Socket.gethostname
      message_id = SecureRandom.hex(7) + "_" + Process.pid.to_s + "@" + host + ".mail"
      boundary = "--==_mimepart_" + SecureRandom.hex(7) + "_" + Process.pid.to_s
      inner = "--==_mimepart_" + SecureRandom.hex(7) + "_" + Process.pid.to_s
      text = mail.encoded(date, message_id, boundary, inner)
      from = (mail.from || []).first.to_s
      to = mail.envelope_to
      if method == :smtp
        Delivery.smtp(settings, text, from, to)
      elsif method == :sendmail
        Delivery.sendmail(text, from, to)
      elsif method == :file
        location = settings[:location]
        Delivery.file(text, to, location.nil? ? nil : location.to_s)
      else
        raise ArgumentError, "Invalid delivery method #{method.inspect}"
      end
      nil
    end

    # Mail's `SMTP::DEFAULTS`, under an assigned `smtp_settings` hash as Mail merges it.
    SMTP_DEFAULTS = { address: "localhost", port: 25, domain: "localhost.localdomain", open_timeout: 5, read_timeout: 5 }

    # Mail's SMTP delivery: implicit TLS under `tls`/`ssl`, else STARTTLS as `enable_starttls` and
    # `enable_starttls_auto` choose (`:auto` when neither is given), then the authentication the settings name.
    def self.smtp(given, text, from, to)
      # Not at load: net-smtp is a bundled gem a Ruby may not have installed, and only an SMTP delivery needs it.
      require "net/smtp"
      settings = SMTP_DEFAULTS.merge(given)
      tls = settings[:tls] || settings[:ssl]
      always = settings[:enable_starttls]
      auto = settings[:enable_starttls_auto]
      if tls && (always || auto)
        raise ArgumentError, ":enable_starttls and :tls are mutually exclusive. Set :tls if you're on an SMTPS connection. Set :enable_starttls if you're on an SMTP connection and using STARTTLS for secure TLS upgrade."
      end
      smtp = Net::SMTP.new(settings[:address].to_s, settings[:port].to_i)
      if tls
        smtp.disable_starttls
        smtp.enable_tls(Delivery.ssl_context(settings))
      else
        smtp.disable_tls
        mode = if always
          always == :auto ? :auto : :always
        elsif !auto.nil?
          auto ? :auto : :off
        else
          always.nil? ? :auto : :off
        end
        if mode == :always
          smtp.enable_starttls(Delivery.ssl_context(settings))
        elsif mode == :auto
          smtp.enable_starttls_auto(Delivery.ssl_context(settings))
        else
          smtp.disable_starttls
        end
      end
      smtp.open_timeout = settings[:open_timeout].to_f unless settings[:open_timeout].nil?
      smtp.read_timeout = settings[:read_timeout].to_f unless settings[:read_timeout].nil?
      user = settings[:user_name]
      domain = settings[:domain].to_s
      started = if user.nil?
        smtp.start(domain)
      else
        auth = settings[:authentication]
        smtp.start(domain, user.to_s, settings[:password].to_s, auth.nil? ? :plain : auth.to_s.to_sym)
      end
      begin
        started.send_message(text, from, *to)
      ensure
        started.finish
      end
      nil
    end

    # Mail's `ssl_context`: Net::SMTP's default context with the settings' verify mode and CA locations.
    def self.ssl_context(settings)
      context = Net::SMTP.default_ssl_context
      mode = settings[:openssl_verify_mode]
      unless mode.nil?
        # Not `OpenSSL::SSL.const_get`: the names Mail accepts are these, and a constant read by name is not typed.
        context.verify_mode = if mode.is_a?(Integer)
          mode
        else
          case mode.to_s.upcase
          when "NONE" then OpenSSL::SSL::VERIFY_NONE
          when "PEER" then OpenSSL::SSL::VERIFY_PEER
          when "FAIL_IF_NO_PEER_CERT" then OpenSSL::SSL::VERIFY_FAIL_IF_NO_PEER_CERT
          when "CLIENT_ONCE" then OpenSSL::SSL::VERIFY_CLIENT_ONCE
          else raise NameError, "uninitialized constant OpenSSL::SSL::VERIFY_" + mode.to_s.upcase
          end
        end
      end
      context.ca_path = settings[:ca_path].to_s unless settings[:ca_path].nil?
      context.ca_file = settings[:ca_file].to_s unless settings[:ca_file].nil?
      context
    end

    # Mail's sendmail delivery: `/usr/sbin/sendmail -i -f <from> -- <to…>`, the message on its stdin with LF lines,
    # and `Mail::DeliveryError` when it exits non-zero.
    def self.sendmail(text, from, to)
      command = ["/usr/sbin/sendmail", "-i", "-f", from, "--"] + to
      body = text.gsub("\r\n", "\n")
      # Not IO.popen: Spinel takes Open3 for a child's stdin.
      _out, _err, status = Open3.capture3(*command, stdin_data: body.end_with?("\n") ? body : body + "\n")
      code = status.exitstatus
      raise Mail::DeliveryError, "Delivery failed with exitstatus #{code}: #{command.inspect}" unless code == 0
      nil
    end

    # Mail's file delivery: the message, then a blank line, appended to `tmp/mails/<address>` under the app's root
    # for each distinct recipient.
    def self.file(text, to, location)
      dir = location.nil? ? File.join(File.join(Rails.root.to_s, "tmp"), "mails") : location
      # Not `Dir.mkdir` after `Dir.exist?`: another process delivering at once may create it in between.
      FileUtils.mkdir_p(dir)
      to.uniq.each { |address| File.write(File.join(dir, File.basename(address)), text + "\r\n\r\n", mode: "a") }
      nil
    end
  end
end
