# frozen_string_literal: true

# Ported from globalid 1.5.0 (MIT, Copyright (c) 2014-2023 David Heinemeier Hansson).
# Not in runtime/rails.rb: the class a gid names is looked up from its text, which no strict target can do.
require "uri"
require "cgi/escape"
require "time"

module URI
  class GID < Generic
    alias app host
    attr_reader :model_name, :model_id, :params

    class MissingModelIdError < URI::InvalidComponentError; end
    class InvalidModelIdError < URI::InvalidComponentError; end

    COMPONENT = [:scheme, :app, :model_name, :model_id, :params].freeze
    COMPOSITE_MODEL_ID_MAX_SIZE = 20
    COMPOSITE_MODEL_ID_DELIMITER = "/"
    URI_PARSER = URI::RFC3986_Parser.new

    class << self
      def validate_app(app)
        parse("gid://#{app}/Model/1").app
      rescue URI::Error
        raise ArgumentError, "Invalid app name. " \
          "App names must be valid URI hostnames: alphanumeric, hyphen and underscore characters only."
      end

      def parse(uri)
        new(*URI.split(uri), URI_PARSER, true)
      end

      def create(app, model, params = nil)
        # Not `id` on a record: this runtime keeps a key of another name apart from it.
        id = model.respond_to?(:_primary_key_value) ? model._primary_key_value : model.id
        build app: app, model_name: model_name_for(class_of(model)), model_id: id, params: params
      end

      def model_name_for(model_class)
        if GlobalID.use_polymorphic_name && model_class.respond_to?(:polymorphic_name) && base_class?(model_class)
          model_class.polymorphic_name
        else
          model_class.name
        end
      end

      def build(args)
        parts = Util.make_components_hash(self, args)
        parts[:host] = parts[:app]
        model_id = Array(parts[:model_id]).map { |part| CGI.escape(part.to_s) }.join(COMPOSITE_MODEL_ID_DELIMITER)
        parts[:path] = "/#{parts[:model_name]}/#{model_id}"
        parts[:query] = URI.encode_www_form(parts[:params]) if parts[:params] && !parts[:params].empty?
        super(parts)
      end

      private

      def base_class?(model_class)
        !model_class.respond_to?(:base_class) || model_class.base_class == model_class
      end

      # Not `model.class` on a record: a subclass's row loads here as its base class, and `to_gid_uri` names it by `type`.
      def class_of(model)
        return model.class unless model.respond_to?(:to_gid_uri)
        Object.const_get(model.to_gid_uri.split("/", 5)[3])
      end
    end

    def to_s
      "gid://#{app}#{path}#{"?" + query if query}"
    end

    def deconstruct_keys(_keys)
      { app: app, model_name: model_name, model_id: model_id, params: params }
    end

    protected

    def set_path(path)
      set_model_components(path) unless defined?(@model_name) && @model_id
      super
    end

    def query=(query)
      set_params(parse_query_params(query))
      super
    end

    def set_query(query)
      set_params(parse_query_params(query))
      super
    end

    def set_params(params)
      @params = params
    end

    private

    def check_host(host)
      validate_component(host)
      super
    end

    def check_path(path)
      validate_component(path)
      set_model_components(path, true)
    end

    def check_scheme(scheme)
      raise URI::BadURIError, "Not a gid:// URI scheme: #{inspect}" unless scheme == "gid"
      true
    end

    def set_model_components(path, validate = false)
      _, model_name, model_id = path.split("/", 3)
      validate_component(model_name) && validate_model_id_section(model_id, model_name) if validate
      @model_name = model_name
      return unless model_id

      parts = model_id.split(COMPOSITE_MODEL_ID_DELIMITER, COMPOSITE_MODEL_ID_MAX_SIZE).reject { |part| blank_text?(part) }
      parts.map! do |part|
        validate_model_id(part)
        CGI.unescape(part)
      end
      @model_id = parts.length == 1 ? parts.first : parts
    end

    def validate_component(component)
      return component unless blank_text?(component)
      raise URI::InvalidComponentError, "Expected a URI like gid://app/Person/1234: #{inspect}"
    end

    def validate_model_id_section(model_id, model_name)
      return model_id unless blank_text?(model_id)
      raise MissingModelIdError, "Unable to create a Global ID for #{model_name} without a model id."
    end

    def validate_model_id(part)
      return unless part.include?("/")
      raise InvalidModelIdError, "Unable to create a Global ID for #{model_name} with a malformed model id."
    end

    def parse_query_params(query)
      ActiveSupport::HashWithIndifferentAccess.new(URI.decode_www_form(query).to_h) if query
    end

    def blank_text?(text)
      text.nil? || text.strip.empty?
    end
  end

  register_scheme("GID", GID)
end

class GlobalID
  SIGNING_OPTIONS = [:app, :verifier, :for, :expires_in, :expires_at].freeze

  class << self
    attr_accessor :use_polymorphic_name

    def app
      @app || Rails.application.global_id_app
    end

    def app=(app)
      @app = URI::GID.validate_app(app)
    end

    def create(model, options = {})
      app = options.fetch(:app) { GlobalID.app }
      unless app
        raise ArgumentError, "An app is required to create a GlobalID. " \
          "Pass the :app option or set the default GlobalID.app."
      end
      new(URI::GID.create(app, model, options.except(*SIGNING_OPTIONS)), options)
    end

    def find(gid, options = {})
      parse(gid, options)&.find(options)
    end

    def parse(gid, options = {})
      gid.is_a?(self) ? gid : new(gid, options)
    rescue URI::Error
      parse_unescaped_key(gid, options) || parse_encoded_gid(gid, options)
    end

    def default_locator(default_locator)
      Locator.default_locator = default_locator
    end

    def deprecator
      @deprecator ||= ActiveSupport::Deprecation.new("2.1", "GlobalID")
    end

    # Not the shared one, which writes the key as it is: "a+b" would then be read back as "a b".
    remove_method :uri if method_defined?(:uri, false)
    def uri(model_name, id)
      "gid://#{app}/#{model_name}/#{Array(id).map { |key| CGI.escape(key.to_s) }.join("/")}"
    end

    private

    def parse_encoded_gid(gid, options)
      text = Base64.urlsafe_decode64(gid).force_encoding(Encoding::UTF_8)
      begin
        new(text, options)
      rescue URI::Error
        parse_unescaped_key(text, options)
      end
    rescue StandardError
      nil
    end

    # The gem answers nil here. The shared `GlobalID.uri` wrote a String key as it is, and its tokens are still about.
    def parse_unescaped_key(gid, options)
      parts = %r{\A(gid://[^/]+/[^/?]+/)([^/?]+)(\?.*)?\z}.match(gid.to_s)
      parts && new("#{parts[1]}#{CGI.escape(parts[2])}#{parts[3]}", options)
    rescue URI::Error
      nil
    end
  end
  self.use_polymorphic_name = false

  attr_reader :uri

  def initialize(gid, _options = {})
    @uri = gid.is_a?(URI::GID) ? gid : URI::GID.parse(gid)
  end

  def app = uri.app
  def model_name = uri.model_name
  def model_id = uri.model_id
  def params = uri.params
  def to_s = uri.to_s
  def deconstruct_keys(keys) = uri.deconstruct_keys(keys)

  def find(options = {})
    Locator.locate(self, options)
  end

  def model_class
    @model_class ||= begin
      model = located_class
      raise ArgumentError, "GlobalID and SignedGlobalID cannot be used as model_class." if model <= GlobalID
      model
    end
  end

  def ==(other)
    other.is_a?(GlobalID) && @uri == other.uri
  end
  alias eql? ==

  def hash
    self.class.hash | @uri.hash
  end

  def to_param
    Base64.urlsafe_encode64_nopad(to_s)
  end

  def as_json(*)
    to_s
  end

  private

  def located_class
    locator = Locator.locator_for(self)
    return locator.model_class(self) if locator.respond_to?(:model_class)
    GlobalID.deprecator.warn "Your locator #{locator.class.name} does not implement the `model_class` method. " \
      "Please add a `model_class(gid)` method to your locator or inherit from `GlobalID::Locator::BaseLocator`."
    model_name.constantize
  end

  class Verifier < ActiveSupport::MessageVerifier
    private

    def encode(text)
      Base64.urlsafe_encode64(text)
    end
  end

  module Identification
    # Not `self.included`: the emit audit takes that hook to add any method, and would stop reporting those a model lacks.
    def self.append_features(base)
      super
      base.extend(ClassMethods)
    end

    module ClassMethods
      def global_id_app
        return @_global_id_app if defined?(@_global_id_app)
        superclass.global_id_app if superclass.respond_to?(:global_id_app)
      end

      def global_id_app=(app)
        @_global_id_app = URI::GID.validate_app(app)
      end
    end

    def to_global_id(options = {})
      GlobalID.create(self, global_id_options(options))
    end

    def to_gid(...)
      to_global_id(...)
    end

    def to_gid_param(...)
      to_global_id(...).to_param
    end

    def to_signed_global_id(options = {})
      SignedGlobalID.create(self, global_id_options(options))
    end

    def to_sgid(...)
      to_signed_global_id(...)
    end

    def to_sgid_param(...)
      to_signed_global_id(...).to_param
    end

    private

    def global_id_options(options)
      return options if options.key?(:app)
      app = self.class.global_id_app
      app ? options.merge(app: app) : options
    end
  end

  module FixtureSet
    def global_id(fixture_set_name, label, column_type: :integer, **options)
      create_global_id(fixture_set_name, label, column_type: column_type, klass: GlobalID, **options)
    end

    def signed_global_id(fixture_set_name, label, column_type: :integer, **options)
      create_global_id(fixture_set_name, label, column_type: column_type, klass: SignedGlobalID, **options)
    end

    private

    def create_global_id(fixture_set_name, label, klass:, column_type: :integer, **options)
      identifier = identify(label, column_type)
      model_name = default_fixture_model_name(fixture_set_name)
      if GlobalID.use_polymorphic_name && (model_class = model_name.safe_constantize)
        model_name = URI::GID.model_name_for(model_class)
      end
      klass.new(URI::GID.build([GlobalID.app, model_name, identifier, {}]), **options)
    end
  end

  module Locator
    # The readers compiled for one model take the key from here, and `GlobalID.uri` above escapes it.
    module UnescapedKey
      def parts_from_uri(uri)
        parts = super
        parts && [parts[0], parts[1], CGI.unescape(parts[2])]
      end
    end
    singleton_class.prepend(UnescapedKey)

    class InvalidModelIdError < StandardError; end
    class Error < StandardError; end
    class RecordNotFound < Error; end
    class RecordUnavailable < Error; end

    class BaseLocator
      def model_class(gid)
        gid.model_name.constantize
      end

      def locate(gid, options = {})
        return unless model_id_is_valid?(gid)
        model_class = gid.model_class
        model_class = model_class.includes(options[:includes]) if options[:includes]
        model_class.find(gid.model_id)
      end

      def locate_many(gids, options = {})
        ids_by_model = Hash.new { |ids, model| ids[model] = [] }
        gids.each { |gid| ids_by_model[gid.model_class] << gid.model_id if model_id_is_valid?(gid) }

        records = ids_by_model.to_h do |model, ids|
          found = find_records(model, ids, ignore_missing: options[:ignore_missing], includes: options[:includes])
          [model, found.to_h { |record| [key_of(record), record] }]
        end

        gids.filter_map { |gid| records.dig(gid.model_class, gid.model_id) }
      end

      private

      # Not `record.id` on a model: its primary key may be another column, and the gid carries that one.
      def key_of(record)
        key = record.respond_to?(:_primary_key_value) ? record._primary_key_value : record.id
        key.is_a?(Array) ? key.map(&:to_s) : key.to_s
      end

      def find_records(model_class, ids, options)
        model_class = model_class.includes(options[:includes]) if options[:includes]
        if options[:ignore_missing] && model_class.respond_to?(:where)
          model_class.where(primary_key(model_class) => ids)
        else
          # Not the class's own `find` on a model: that one takes a single key here, and the relation's takes a list.
          model_class = model_class.all if model_class.is_a?(Class) && model_class < ActiveRecord::Base
          model_class.find(ids)
        end
      end

      def model_id_is_valid?(gid)
        Array(gid.model_id).size == Array(primary_key(gid.model_class)).size
      end

      def primary_key(model_class)
        model_class.respond_to?(:primary_key) ? model_class.primary_key : :id
      end
    end

    class UnscopedLocator < BaseLocator
      def locate(gid, options = {})
        unscoped(gid.model_class) { super }
      end

      private

      def find_records(model_class, ids, options)
        # Not the relation itself: it would read its rows after the block, with the default scope back on.
        unscoped(model_class) { super.to_a }
      end

      def unscoped(model_class, &block)
        model_class.respond_to?(:unscoped) ? model_class.unscoped(&block) : yield
      end
    end

    class BlockLocator
      def initialize(block)
        @locator = block
      end

      def model_class(gid)
        gid.model_name.constantize
      end

      def locate(gid, options = {})
        @locator.call(gid, options)
      end

      def locate_many(gids, options = {})
        gids.map { |gid| locate(gid, options) }
      end
    end

    # Not reopened methods: the shared module's own `locate` and `use` answer for the trees without this file.
    module Registry
      attr_accessor :default_locator

      def locate(gid, options = {})
        gid = GlobalID.parse(gid)
        return unless gid && find_allowed?(gid, options[:only])

        locator = locator_for(gid)
        if locator.method(:locate).arity == 1
          GlobalID.deprecator.warn "It seems your locator is defining the `locate` method only with one argument. " \
            "Please make sure your locator is receiving the options argument as well, like `locate(gid, options = {})`."
          locator.locate(gid)
        else
          locator.locate(gid, options.except(:only))
        end
      end

      def fetch(gid, options = {})
        gid = GlobalID.parse(gid)
        return unless gid && find_allowed?(gid, options[:only])
        fetch_record(gid, options.except(:only)) or raise RecordNotFound, "Couldn't find record for #{gid}"
      end

      def locate_many(gids, options = {})
        allowed = parse_allowed(gids, options[:only])
        allowed.empty? ? [] : locator_for(allowed.first).locate_many(allowed, options)
      end

      def locate_signed(sgid, options = {})
        SignedGlobalID.find(sgid, options)
      end

      def locate_many_signed(sgids, options = {})
        locate_many(sgids.filter_map { |sgid| SignedGlobalID.parse(sgid, options.slice(:for)) }, options)
      end

      def use(app, locator = nil, &block)
        unless locator || block
          raise ArgumentError, "No locator provided. Pass a block or an object that responds to #locate."
        end
        URI::GID.validate_app(app)
        locators[app.to_s.downcase] = locator || BlockLocator.new(block)
      end

      def locators
        @locators ||= {}
      end

      def find_locator(app)
        locators[app.to_s.downcase]
      end

      def locator_for(gid)
        find_locator(gid.app) || default_locator
      end

      private

      def find_allowed?(gid, only)
        only ? Array(only).any? { |allowed| gid.model_class <= allowed } : true
      end

      def fetch_record(gid, options)
        locator_for(gid).locate_many([gid], options.merge(ignore_missing: true)).first
      rescue => error
        raise RecordUnavailable, "Couldn't fetch record for #{gid}: #{error.message}"
      end

      def parse_allowed(gids, only)
        gids.filter_map { |gid| GlobalID.parse(gid) }.select { |gid| find_allowed?(gid, only) }
      end
    end
    singleton_class.prepend(Registry)

    singleton_class.alias_method :_shared_verified_signed_uri, :verified_signed_uri
    # Not SignedGlobalID alone: the shared reader takes back a key this runtime signed as it was, with a "+" or "%" in it.
    def self.verified_signed_uri(sgid, purpose)
      uri = _shared_verified_signed_uri(sgid, purpose)
      return uri unless uri == ""
      SignedGlobalID.parse(sgid, for: purpose)&.uri.to_s
    end
    self.default_locator = UnscopedLocator.new
  end
end

class SignedGlobalID < GlobalID
  class ExpiredMessage < StandardError; end

  DEFAULT_PURPOSE = "default"

  class << self
    attr_accessor :expires_in
    attr_writer :verifier

    # Not kept across a change of secret: Rails builds the verifier once the app has booted, and a test sets the key later.
    def verifier
      return @verifier if @verifier
      key = ActionController::MessageVerifier.derive_key(Rails.application.secret_key_base, "signed_global_ids")
      @default_verifier = [key, GlobalID::Verifier.new(key)] unless @default_verifier && @default_verifier[0] == key
      @default_verifier[1]
    end

    def parse(sgid, options = {})
      super(verify(sgid.to_s, options), options)
    end

    def pick_verifier(options)
      options.fetch(:verifier) { verifier }
    end

    def pick_purpose(options)
      options.fetch(:for, DEFAULT_PURPOSE)
    end

    private

    def verify(sgid, options)
      verify_with_verifier_validated_metadata(sgid, options) || verify_with_legacy_self_validated_metadata(sgid, options)
    # Not left to raise as the gem does: a Marshal message Rails 7.0 signed is one this runtime does not read.
    rescue JSON::ParserError
      nil
    end

    def verify_with_verifier_validated_metadata(sgid, options)
      pick_verifier(options).verify(sgid, purpose: pick_purpose(options))
    rescue ActiveSupport::MessageVerifier::InvalidSignature
      nil
    end

    def verify_with_legacy_self_validated_metadata(sgid, options)
      metadata = pick_verifier(options).verify(sgid)
      raise_if_expired(metadata["expires_at"])
      metadata["gid"] if pick_purpose(options)&.to_s == metadata["purpose"]&.to_s
    rescue ActiveSupport::MessageVerifier::InvalidSignature, ExpiredMessage
      nil
    end

    def raise_if_expired(expires_at)
      return unless expires_at && Time.now.utc > Time.iso8601(expires_at)
      raise ExpiredMessage, "This signed global id has expired."
    end
  end

  # Not nil, the class's own default: globalid's Railtie gives an app one month, and an sgid without a word on expiry takes it.
  self.expires_in = ActiveSupport::Duration.months(1)

  attr_reader :verifier, :purpose, :expires_at

  def initialize(gid, options = {})
    super
    @verifier = self.class.pick_verifier(options)
    @purpose = self.class.pick_purpose(options)
    @expires_at = pick_expiration(options)
  end

  def to_s
    @sgid ||= @verifier.generate(@uri.to_s, purpose: purpose, expires_at: expires_at)
  end
  alias to_param to_s

  def ==(other)
    super && @purpose == other.purpose
  end

  def inspect
    "#<#{self.class.name}:#{"%#016x" % (object_id << 1)}>"
  end

  private

  def pick_expiration(options)
    return options[:expires_at] if options.key?(:expires_at)
    expires_in = options.fetch(:expires_in) { self.class.expires_in }
    expires_in&.from_now
  end
end

module ActiveRecord
  class Base
    include GlobalID::Identification
    # Not left to the hook above, which the emit audit does not read.
    extend GlobalID::Identification::ClassMethods
  end
end
