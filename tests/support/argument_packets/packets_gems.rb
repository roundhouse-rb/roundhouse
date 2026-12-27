# phlex 2.4.3's, phlex-rails 2.4.0's and sorbet-runtime 0.6.13715's forwarding calls, as the gems write them.
module Px
end

class Px::SGML
  class << self
    def call(...)
      new(...).call
    end

    def new(*a, **k, &block)
      if block
        object = super(*a, **k, &nil)
        object.instance_exec { @_content_block = block }
        object
      else
        super
      end
    end
  end

  def call = [view_template, @_content_block&.call]

  def low_level_cache(key, **options, &content) = [key, options, content.call]

  def cache(*key, **, &content)
    low_level_cache(key, **, &content)
  end

  def capture(*args, &block) = block.call(*args)

  def fragment(...)
    capture(...)
  end
end

module Px::Kit
  def method_missing(name, ...)
    if name[0] == name[0].upcase && methods.include?(name)
      public_send(name, ...)
    else
      super
    end
  end

  def respond_to_missing?(name, include_private = false) = super
end

class Px::CSV
  def around_row(...)
    row_template(...)
  end

  def respond_to_missing?(method_name, include_private)
    (method_name == :row_template && respond_to?(:view_template)) || super
  end

  def method_missing(method_name, ...)
    if method_name == :row_template && respond_to?(:view_template)
      view_template(...)
    else
      super
    end
  end
end

class Px::Buffered < BasicObject
  def initialize(object, component:)
    @object = object
    @component = component
  end

  def respond_to_missing?(...)
    @object.respond_to?(...)
  end

  def method_missing(*, **, &block)
    if block
      @component.raw(@object.public_send(*, **) { |*a| @component.capture(*a, &block) })
    else
      @component.raw(@object.public_send(*, **))
    end
  end
end

class Px::Never
  def initialize(&block)
    @block = block
  end

  def method_missing(method_name, *, **)
    @block.call(method_name, *, **)
  end

  def respond_to_missing?(...) = true
end

module Px::Helpers
  def tag(...)
    view_context.tag(...)
  end

  def select_tag(name, *, **, &block)
    if block
      view_context.select_tag(name, block.call, *, **)
    else
      view_context.select_tag(name, *, **)
    end
  end
end

class Px::View
  def tag(name, text = nil, **attributes) = "<#{name} #{attributes}>#{text}#{yield if block_given?}"
  def select_tag(name, options = "", multiple: false) = [name, options, multiple]
end

class Px::Card < Px::SGML
  include Px::Helpers
  attr_reader :view_context
  def initialize(title, size: 1)
    @title = title
    @size = size
    @view_context = Px::View.new
  end

  def view_template = "#{@title}/#{@size}"
  def raw(value) = "raw(#{value})"
end

class Px::Rows < Px::CSV
  def view_template(record, sep: ",") = [record, sep, (yield if block_given?)]
end

module Tx
  module Array
  end
end

module Tx::Types
  class TypedArray
    def new(...)
      Array.new(...)
    end
  end
end
