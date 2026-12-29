# frozen_string_literal: true
# The response headers a controller writes, assembled without a copy per
# header on CRuby/JRuby. The shared runtime spells both pieces below in the
# forms every target compiles; these are the same answers, encoding
# included (tests/header_validation.rs compares them):
#
# - HeaderStore#index_of downcases the name it is asked for, on every
#   read and every write (`store_value` looks the name up first). An ASCII
#   name is compared with `casecmp` instead, which folds ASCII letters
#   only: the stored names are downcased already, so the answer is the
#   same, and nothing is allocated. `casecmp` is a full C call where YJIT
#   compiles `==` inline, so a stored name of another byte length (which
#   can never compare equal) is passed over on its `bytesize` first.
#   Anything else takes the shared path.
# - ContentSecurityPolicy#build and #join_sources grow their result with
#   `out = out + piece`, a new String per piece. The same loop appends to
#   one buffer here (`<<` negotiates encodings as `+` does; a `to_s` that
#   answers something other than a String goes through `+` and raises as
#   the shared code does, where `<<` would append a codepoint).
module ActionController
  module HeaderStoreLookup
    def index_of(key)
      return super unless key.is_a?(String) && key.ascii_only?
      lower = @lower
      size = key.bytesize
      i = 0
      n = lower.length
      while i < n
        name = lower[i]
        if name.is_a?(String)
          return i if name.bytesize == size && key.casecmp(name) == 0
        elsif key.casecmp(name) == 0
          return i
        end
        i += 1
      end
      -1
    end
  end
  HeaderStore.prepend(HeaderStoreLookup) if defined?(HeaderStore)

  # Rails' `ActionDispatch::Response#successful?` on `ActionController::Base`
  # (which serves as its own `response` object in the Roundhouse runtime).
  if defined?(Base) && !Base.method_defined?(:successful?)
    class Base
      def successful?
        st = @_status.to_i
        st >= 200 && st < 300
      end
    end
  end
end

module ActionController
  # Rails' `object.try(:updated_at)`, for `fresh_when` and `stale?` of an object that is no model.
  module FreshnessOfAnyObject
    def freshness_modified_at_other(object)
      object.respond_to?(:updated_at) ? freshness_time(object.updated_at) : super
    end
  end
  Base.prepend(FreshnessOfAnyObject) if defined?(Base)
end

module ActionDispatch
  module ContentSecurityPolicyBuffer
    # The header in one buffer: the shared body's `out = out + …` builds a new String for every piece, four per
    # directive (Campfire's policy: 12 per response, on every page and /up). The same pieces in the same order,
    # each dynamic source and the nonce resolved as there.
    def build_in(controller, nonce, nonce_directives)
      n = @names.length
      return "" if n == 0
      out = +""
      i = 0
      while i < n
        out << "; " if i > 0
        name = @names[i].to_s
        out << name << " " << join_sources(resolve_sources(@values[i], controller))
        # `+` takes a nonce through `to_str` and refuses anything else; `<<` would write an Integer as a character.
        out << " 'nonce-" << (nonce.is_a?(String) ? nonce : +"" + nonce) << "'" if !nonce.nil? && nonce_directives.include?(name)
        i += 1
      end
      out
    end

    def join_sources(list)
      return super unless list.is_a?(Array)
      n = list.length
      return "" if n == 0
      out = +""
      i = 0
      while i < n
        out << " " if i > 0
        item = list[i]
        unless item.nil?
          text = item.to_s
          out << (text.is_a?(String) ? text : +"" + text)
        end
        i += 1
      end
      out
    end
  end
  ContentSecurityPolicy.prepend(ContentSecurityPolicyBuffer) if defined?(ContentSecurityPolicy)
end
