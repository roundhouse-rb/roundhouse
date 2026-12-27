# frozen_string_literal: true

# Pure-Ruby PaperTrail runtime package for Roundhouse's ActiveRecord::Base.
# Implements configuration, per-request state, VersionConcern, RecordTrail,
# ModelConfig, and `has_paper_trail` with create/update/destroy auditing.
module PaperTrail
  class Error < StandardError; end

  class Config
    attr_accessor :enabled, :version_error_behavior, :has_paper_trail_defaults,
                  :serializer, :object_changes_adapter, :association_reify_error_behaviour

    def initialize
      @enabled = true
      @version_error_behavior = :legacy
      @has_paper_trail_defaults = { on: %i[create update destroy] }
      @serializer = nil
      @object_changes_adapter = nil
      @association_reify_error_behaviour = :error
    end
  end

  module Request
    module_function

    def store
      Thread.current[:paper_trail] ||= { enabled: true, whodunnit: nil, controller_info: {}, disabled_models: {} }
    end

    def enabled?
      store[:enabled] != false
    end

    def enabled=(value)
      store[:enabled] = !!value
    end

    def whodunnit
      store[:whodunnit]
    end

    def whodunnit=(value)
      store[:whodunnit] = value
    end

    def controller_info
      store[:controller_info] ||= {}
    end

    def controller_info=(value)
      store[:controller_info] = value || {}
    end

    def disable_model(model_class)
      (store[:disabled_models] ||= {})[model_class.name] = true
    end

    def enable_model(model_class)
      (store[:disabled_models] ||= {}).delete(model_class.name)
    end

    def enabled_for_model?(model_class)
      disabled = store[:disabled_models]
      return true unless disabled

      !disabled[model_class.name]
    end

    def with(options = {})
      prev = store.dup
      prev[:controller_info] = (store[:controller_info] || {}).dup
      prev[:disabled_models] = (store[:disabled_models] || {}).dup
      options.each do |k, v|
        case k.to_sym
        when :enabled then self.enabled = v
        when :whodunnit then self.whodunnit = v
        when :controller_info then self.controller_info = v
        end
      end
      yield
    ensure
      Thread.current[:paper_trail] = prev
    end
  end

  class ModelConfig
    def initialize(model_class)
      @model_class = model_class
    end

    def setup(options = {})
      @model_class.has_paper_trail(options)
    end

    def enabled?
      @model_class.respond_to?(:paper_trail_options) && !@model_class.paper_trail_options.nil?
    end

    def disable
      PaperTrail.request.disable_model(@model_class)
    end

    def enable
      PaperTrail.request.enable_model(@model_class)
    end

    def version_class
      opts = @model_class.paper_trail_options || {}
      versions_opt = opts[:versions]
      class_name = versions_opt.is_a?(Hash) ? (versions_opt[:class_name] || versions_opt["class_name"]) : nil
      class_name ||= opts[:class_name] || opts["class_name"]
      if class_name
        Object.const_get(class_name.to_s)
      elsif defined?(::PaperTrail::Version)
        ::PaperTrail::Version
      elsif defined?(::Version) && ::Version.is_a?(Class) && ::Version < ::ActiveRecord::Base
        ::Version
      elsif ::PaperTrail.registered_version_classes.length == 1
        ::PaperTrail.registered_version_classes[0]
      else
        raise ::PaperTrail::Error,
          "PaperTrail version class is not defined for #{@model_class.name} " \
          "(configure versions: { class_name: ... } or define PaperTrail::Version)"
      end
    end
  end

  class RecordTrail
    def initialize(record)
      @record = record
    end

    def enabled?
      PaperTrail.enabled? &&
        PaperTrail.request.enabled? &&
        PaperTrail.request.enabled_for_model?(@record.class)
    end

    def save_version?
      return false unless enabled?

      opts = @record.class.paper_trail_options
      return false unless opts.is_a?(Hash)

      if_cond = opts[:if]
      unless_cond = opts[:unless]
      return false if if_cond && !eval_conditions(if_cond)
      return false if unless_cond && eval_conditions(unless_cond)

      true
    end

    def live?
      true
    end

    def originator
      return nil unless @record.respond_to?(:versions)

      last = @record.versions.last
      last && last.whodunnit
    end

    def previous_version
      nil
    end

    def next_version
      nil
    end

    def record_create
      record_event("create")
    end

    def record_update
      record_event("update")
    end

    def record_destroy
      record_event("destroy")
    end

    private

    def eval_conditions(conds)
      Array(conds).all? do |cond|
        if cond.respond_to?(:call)
          !!cond.call(@record)
        elsif cond.is_a?(Symbol) || cond.is_a?(String)
          !!@record.send(cond)
        else
          !!cond
        end
      end
    end

    def record_event(event)
      return unless save_version?

      opts = @record.class.paper_trail_options || {}
      on = Array(opts[:on] || %i[create update destroy]).map(&:to_sym)
      return unless on.include?(event.to_sym)

      version_klass = @record.class.paper_trail.version_class
      return unless version_klass

      only_cols = opts[:only] ? Array(opts[:only]).map(&:to_s) : nil
      skip_cols = Array(opts[:skip]).map(&:to_s)
      ignore_cols = Array(opts[:ignore]).map(&:to_s)

      before_attrs = @record.instance_variable_get(:@__paper_trail_object_before)
      current_attrs = @record.attributes.transform_keys(&:to_s)

      raw_changes =
        case event
        when "create"
          sc = @record.respond_to?(:saved_changes) ? @record.saved_changes.transform_keys(&:to_s) : {}
          sc.empty? ? current_attrs.each_with_object({}) { |(k, v), h| h[k] = [nil, v] unless v.nil? } : sc
        when "update"
          (@record.respond_to?(:saved_changes) ? @record.saved_changes : {}).transform_keys(&:to_s)
        when "destroy"
          {}
        else
          {}
        end

      filtered_changes = raw_changes.each_with_object({}) do |(k, v), h|
        next if skip_cols.include?(k) || ignore_cols.include?(k)
        next if only_cols && !only_cols.include?(k)

        h[k] = v
      end

      return if event == "update" && filtered_changes.empty?

      object_snapshot =
        if event == "create"
          nil
        elsif event == "update"
          base = current_attrs.dup
          raw_changes.each { |k, pair| base[k] = pair.first if pair.is_a?(Array) }
          skip_cols.empty? ? base : base.reject { |k, _| skip_cols.include?(k) }
        else
          base = (before_attrs || current_attrs).transform_keys(&:to_s)
          skip_cols.empty? ? base : base.reject { |k, _| skip_cols.include?(k) }
        end

      attrs = {
        item_type: @record.class.base_class.name,
        item_id: @record.id,
        event: event,
        object: object_snapshot
      }
      if !version_klass.respond_to?(:column_names) || version_klass.column_names.include?("object_changes")
        attrs[:object_changes] = filtered_changes.empty? ? nil : filtered_changes
      end

      if PaperTrail.request.whodunnit
        attrs[:whodunnit] = PaperTrail.request.whodunnit
      end

      meta = opts[:meta]
      if meta.is_a?(Hash)
        meta.each do |k, v|
          attrs[k.to_sym] =
            if v.respond_to?(:call)
              v.call(@record)
            elsif v.is_a?(Symbol) && @record.respond_to?(v, true)
              @record.send(v)
            else
              v
            end
        end
      end

      if PaperTrail.request.controller_info.is_a?(Hash)
        PaperTrail.request.controller_info.each do |k, v|
          attrs[k.to_sym] = v unless attrs.key?(k.to_sym)
        end
      end

      version_klass.create!(attrs)
    rescue ::PaperTrail::Error
      raise
    rescue StandardError
      behavior = PaperTrail.config.version_error_behavior
      raise if behavior == :exception || (behavior == :legacy && event == "create")
    end
  end

  module VersionConcern
    def self.included(base)
      # Version models in Roundhouse apps inherit ApplicationRecord and declare
      # their own table_name/columns; register the class so bare `has_paper_trail`
      # can resolve a unique app version model if no `::PaperTrail::Version` exists.
      ::PaperTrail.register_version_class(base) if base.is_a?(Class)
    end

    def changeset
      return {} unless respond_to?(:object_changes)

      val = object_changes
      val.is_a?(Hash) ? val : {}
    end

    def item
      return nil unless respond_to?(:item_type) && respond_to?(:item_id)
      return nil if item_type.nil? || item_id.nil?

      klass = Object.const_get(item_type.to_s)
      klass.find_by(id: item_id)
    rescue NameError
      nil
    end
  end

  def self.config
    @config ||= Config.new
  end

  def self.configuration
    config
  end

  def self.configure
    yield config if block_given?
  end

  def self.enabled?
    config.enabled != false
  end

  def self.enabled=(value)
    config.enabled = !!value
  end

  def self.registered_version_classes
    @registered_version_classes ||= []
  end

  def self.register_version_class(klass)
    classes = registered_version_classes
    classes << klass unless classes.include?(klass)
  end

  def self.request(options = nil, &block)
    if block_given?
      Request.with(options || {}, &block)
    elsif !options.nil?
      raise ArgumentError, "PaperTrail.request with options requires a block"
    else
      Request
    end
  end
end

module ActiveRecord
  class Base
    def self.paper_trail_options
      return @paper_trail_options if defined?(@paper_trail_options) && !@paper_trail_options.nil?

      superclass.respond_to?(:paper_trail_options) ? superclass.paper_trail_options : nil
    end

    def self.paper_trail
      ::PaperTrail::ModelConfig.new(self)
    end

    def self.has_paper_trail(options = {})
      defaults = ::PaperTrail.config.has_paper_trail_defaults || {}
      merged = defaults.merge(options || {})
      @paper_trail_options = merged

      unless method_defined?(:versions, false)
        define_method(:versions) do
          version_klass = self.class.paper_trail.version_class
          return [] unless version_klass

          version_klass.where(item_type: self.class.base_class.name, item_id: id)
        end
      end

      before_save(:__paper_trail_capture_before_save)
      before_destroy(:__paper_trail_record_destroy)
      after_create(:__paper_trail_record_create)
      after_update(:__paper_trail_record_update)
    end

    def paper_trail
      @__paper_trail ||= ::PaperTrail::RecordTrail.new(self)
    end

    def __paper_trail_capture_before_save
      @__paper_trail_object_before = attributes.dup
    end

    def __paper_trail_record_create
      paper_trail.record_create
    end

    def __paper_trail_record_update
      paper_trail.record_update
    end

    def __paper_trail_record_destroy
      @__paper_trail_object_before = attributes.dup
      paper_trail.record_destroy
    end
  end
end
