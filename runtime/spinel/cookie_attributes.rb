# frozen_string_literal: true
# What Rails' `cookies[:k] = { value:, path:, … }` keeps of its options, and the Set-Cookie lines a jar sends.
#
# NOT in the shared `runtime/ruby/action_controller/cookies.rb`: an option holds a Time, a Duration, an Array or a Symbol, and
# a `domain:` Proc takes the parked request, which only the ruby family carries. Both of its servers write `cookie_lines`.
#
# Unlike Rails, which leaves both to `force_ssl` and the app: a cookie on an https request, and one with `same_site: :none`, is Secure.
module ActionController
  class CookieJar
    # Rack's `VALID_COOKIE_KEY`.
    COOKIE_NAME = /\A[!#$%&'*+\-.\^_`|~0-9a-zA-Z]+\z/

    def []=(key, value)
      text = cookie_text(value.is_a?(Hash) ? cookie_option(value, :value) : value)
      expires = value.is_a?(Hash) && !cookie_option(value, :expires).nil?
      return text if !expires && holds?(key, text)
      stored = raw_set(key, text)
      value.is_a?(Hash) ? record_options(key, value) : forget_options(key)
      stored
    end

    # Not `[]=` with an expiry after it: that sends nothing for a value the jar already holds.
    def permanent_write(key, value)
      stored = raw_set(key, cookie_text(value.is_a?(Hash) ? cookie_option(value, :value) : value))
      value.is_a?(Hash) ? record_options(key, value) : forget_options(key)
      record_permanent(key)
      stored
    end

    def cookie_text(value)
      value.is_a?(Array) ? value.map { |item| item.to_s }.join("&") : value.to_s
    end

    # Rails symbolizes the keys.
    def cookie_option(options, name)
      options.key?(name) ? options[name] : options[name.to_s]
    end

    def record_options(key, options)
      forget_options(key)
      k = key.to_s
      record_flags(k, cookie_option(options, :httponly) ? true : false, cookie_same_site(options), cookie_option(options, :secure) ? true : false)
      path = cookie_option(options, :path)
      @flag_path[k] = attribute_text(path.to_s) unless path.nil?
      domain = cookie_domain(options)
      @flag_domain[k] = attribute_text(domain) unless domain.empty?
      age = cookie_option(options, :max_age)
      @flag_max_age[k] = age.to_i.to_s unless age.nil?
      expires = cookie_option(options, :expires)
      # Not `to_i` seconds for a Duration: a month from January 31 ends on February 28.
      expires = expires.from_now if expires.is_a?(ActiveSupport::Duration)
      expires = Time.now + expires if expires.is_a?(Integer)
      record_expires(k, expires) unless expires.nil?
      k
    end

    def cookie_same_site(options)
      return "Lax" unless options.key?(:same_site) || options.key?("same_site")
      value = cookie_option(options, :same_site)
      return "" if value.nil? || value == false
      return "Strict" if value == true
      name = value.to_s
      raise ArgumentError, "Invalid :same_site value: #{value.inspect}" unless ["none", "None", "lax", "Lax", "strict", "Strict"].include?(name)
      name
    end

    # Rails' `handle_options`: `:all` is the registrable part of the request's host, a list is its first name the host is under.
    def cookie_domain(options)
      domain = cookie_option(options, :domain)
      return "" if domain.nil? || domain == false
      host = ActionController.url_host_without_port(@host)
      if domain.is_a?(Array)
        found = domain.find { |name| host == name.to_s.delete_prefix(".") || host.end_with?("." + name.to_s.delete_prefix(".")) }
        return found.to_s
      end
      return domain.call(ActionController::Current.request).to_s if domain.is_a?(Proc) || domain.is_a?(Method)
      return domain.to_s unless domain.to_s == "all"
      parts = host.split(".", -1)
      return "" if host.match?(/\A[\d.]+\z/) || parts.include?("") || parts.length == 1
      length = cookie_option(options, :tld_length).to_i
      length = host.match?(/\.[^.]{2,3}\.[^.]{2}\z/) ? 3 : 2 if length == 0
      parts.length < length ? "" : parts.last(length).join(".")
    end

    # Not as Rails, which writes a line break in a `path:` into the header.
    def attribute_text(text)
      text.delete("\r\n\0")
    end

    def delete(key, options = {})
      k = key.to_s
      return nil unless @out.key?(k) ? !deleted?(k) : @inbound.key?(k)
      value = raw(k)
      record_options(k, options)
      @flag_expires.delete(k)
      @out[k] = ""
      @deleted[k] = "1"
      value
    end

    # Each pending write as its Set-Cookie line, for a request on https or not, to `host`.
    def cookie_lines(https, host)
      lines = []
      pending.each do |name, value|
        removed = deleted?(name)
        unless name.match?(COOKIE_NAME)
          next if removed
          raise ArgumentError, "invalid cookie key: #{name.inspect}"
        end
        # Rails' `write_cookie?`.
        next if flag_secure?(name) && !removed && !https && !ActionController.url_host_without_port(host).end_with?(".onion")
        lines << cookie_line(name, value, removed, https)
      end
      lines
    end

    def cookie_line(name, value, removed, https)
      same_site = flag_samesite(name)
      line = +""
      line << name << "=" << escape_cookie_value(value)
      line << "; Domain=" << @flag_domain[name].to_s if @flag_domain.key?(name)
      line << "; Path=" << (@flag_path.key?(name) ? @flag_path[name].to_s : "/")
      if removed
        line << "; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
      else
        line << "; Max-Age=" << @flag_max_age[name].to_s if @flag_max_age.key?(name)
        line << "; Expires=" << flag_expires(name) unless flag_expires(name) == ""
      end
      line << "; HttpOnly" if flag_httponly?(name)
      line << "; SameSite=" << same_site unless same_site == ""
      line << "; Secure" if https || flag_secure?(name) || same_site == "None"
      line
    end

    def escape_cookie_value(value)
      ActiveSupport.query_escape(value)
    end
  end

  class PermanentCookieJar
    def []=(key, value)
      @jar.permanent_write(key, value)
    end
  end
end
