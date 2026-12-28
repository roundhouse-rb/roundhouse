# frozen_string_literal: true
# `Module#delegate` — ActiveSupport's, for the GEMS in the emitted
# Gemfile, not for app code.
#
# CRuby/JRuby only. The shared scaffold base drops this file and the two
# ruby-family forks in `project.rs` push it back, because a reopen of
# `Module` that defines methods from a computed name is exactly what the
# strict targets cannot compile.
#
# WHY IT EXISTS AT ALL. An app's own `delegate :x, to: :y` is lowered at
# ingest (`src/ingest/delegate.rs`) into real methods, so nothing in the
# emitted app needs this. A GEM's is not: `platform_agent`'s second line
# is `delegate :browser, :version, :product, :os, to: :user_agent`, and
# the gem declares `activesupport` as a runtime dependency for that one
# call. Pulling ActiveSupport into the emitted tree to satisfy it would
# be the opposite of what the tree is for; supplying the one method it
# names is thirty lines. MEASURED: with this defined, the real
# `platform_agent` gem loads and answers correctly.
#
# Rails' own implementation `module_eval`s a generated method per name
# so the delegation costs nothing at call time; this one closes over the
# target instead, which is the same semantics at a small dispatch cost —
# and every consumer here is a gem's cold path.
#
# Faithful on the four keywords Rails accepts, because a partial
# implementation of a name this well-known is worse than none: a gem
# using `prefix:` would silently get methods under the wrong names.
# Kernel#public_send, bound to the target: a module method binds to any
# object, BasicObject included, and ignores a `send` the target defines.
RZ_DELEGATE_PUBLIC_SEND = Kernel.instance_method(:public_send)
RZ_DELEGATE_SEND = Kernel.instance_method(:send)
RZ_DELEGATE_IVAR_GET = Kernel.instance_method(:instance_variable_get)

class Module
  def delegate(*methods, to: nil, prefix: nil, allow_nil: nil, private: nil)
    raise ArgumentError, "Delegation needs a target. Supply a keyword argument 'to'" if to.nil?

    # Rails' own check, verbatim: `prefix: true` needs a method name to
    # prefix with, so an `:@ivar` raises ArgumentError and a constant
    # `to:` raises TypeError (ActiveSupport 8.1.4.1 on Ruby 4.0.7).
    if prefix == true && /^[^a-z_]/.match?(to)
      raise ArgumentError, "Can only automatically set the delegation prefix when delegating to a method."
    end

    location = case prefix
    when nil, false then ""
    when true then "#{to}_"
    else "#{prefix}_"
    end

    # Rails evaluates `to:` as an expression in the delegating method:
    # a value that is not a name (a constant, `to: Registry`) is the
    # target itself, `:@ivar` reads the instance variable and `:@@cvar`
    # the class variable as the delegating module's body sees it.
    owner = self
    variable = (to.is_a?(Symbol) || to.is_a?(String)) && to.start_with?("@")

    methods.each do |method|
      name = :"#{location}#{method}"
      define_method(name) do |*args, **kwargs, &block|
        target = if !to.is_a?(Symbol) && !to.is_a?(String)
          to
        elsif !variable
          # `send`, not `public_send`: Rails delegates to private readers
          # routinely, and platform_agent's `user_agent` IS private.
          # Bound via Kernel so BasicObject subclasses (e.g. delegators / DSL proxies) work too.
          RZ_DELEGATE_SEND.bind_call(self, to)
        elsif to.start_with?("@@")
          owner.class_variable_get(to)
        else
          RZ_DELEGATE_IVAR_GET.bind_call(self, to)
        end
        # Rails still calls a method nil itself answers (`to_s` is ""). It
        # asks `nil?` only under allow_nil, and calls the target's public
        # method directly, so a BasicObject target, or one defining its
        # own `send`, is called as it is in Rails.
        if allow_nil && target.nil? && !nil.respond_to?(method)
          nil
        else
          RZ_DELEGATE_PUBLIC_SEND.bind_call(target, method, *args, **kwargs, &block)
        end
      end
      send(:private, name) if private
    end
  end
end
