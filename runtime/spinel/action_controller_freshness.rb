# frozen_string_literal: true
# Rails' `fresh_when` / `stale?` / `http_cache_forever` (actionpack 8.1.4,
# metal/conditional_get.rb) for the ruby family: what the action says of the
# response becomes its ETag and Last-Modified, and a request that holds the
# same ones is answered 304.
#
# The ETag is Rails' digest of the validator's cache key. Beside the key it
# holds the app's own `etag { … }` values, and VIEWS_DIGEST where Rails has the
# action's template digest: a deploy that changes a view must not leave a
# browser with the page it had.
module ActionController
  class Base
    # Written by `project::ship_freshness` from the app's views.
    VIEWS_DIGEST = ""

    def fresh_when(object = nil, etag: nil, weak_etag: nil, strong_etag: nil, last_modified: nil, public: false, cache_control: nil, template: nil)
      describe_freshness(object, etag, weak_etag, strong_etag, last_modified, public, cache_control, template)
      head(:not_modified) if request_fresh?
      nil
    end

    def stale?(object = nil, etag: nil, weak_etag: nil, strong_etag: nil, last_modified: nil, public: false, cache_control: nil, template: nil)
      describe_freshness(object, etag, weak_etag, strong_etag, last_modified, public, cache_control, template)
      return true unless request_fresh?
      head(:not_modified)
      false
    end

    # base.rb's, with the keys Rails passes on as they are (`"s-maxage": 60`). `private:` is one of its own that it drops.
    def expires_in(seconds, public: false, private: nil, must_revalidate: false, stale_while_revalidate: -1, stale_if_error: -1, immutable: false, **extras)
      store = response.cache_control
      store.no_store = false
      store.max_age = seconds
      store.public = public
      store.must_revalidate = must_revalidate
      stale_while_revalidate == -1 ? store.clear_stale_while_revalidate : store.stale_while_revalidate = stale_while_revalidate
      stale_if_error == -1 ? store.clear_stale_if_error : store.stale_if_error = stale_if_error
      store.immutable = immutable
      store.extras = extras.map { |key, value| "#{key}=#{value}" }
      nil
    end

    # 100.years, in seconds.
    def http_cache_forever(public: false)
      expires_in(3_155_695_200, public: public, immutable: true)
      yield if stale?(etag: request.fullpath, last_modified: Time.local(2011, 1, 1).utc, public: public)
    end

    def must_understand
      store = response.cache_control
      store.must_understand = true
      store.no_store = true
      nil
    end

    def describe_freshness(object, etag, weak_etag, strong_etag, last_modified, public, cache_control, template)
      store = response.cache_control
      store.no_store = false
      strong = !strong_etag.nil?
      validator = strong_etag
      validator = weak_etag if validator.nil?
      validator = etag if validator.nil?
      validator = object if validator.nil?
      modified = last_modified.nil? ? freshness_modified_at(object) : last_modified
      unless validator.nil? && !template
        options = { last_modified: modified, public: public, template: template }
        tag = "\"" + turbo_frame_etag_source(freshness_digest(validator, options)) + "\""
        response.headers["ETag"] = strong ? tag : "W/" + tag
      end
      response.headers["Last-Modified"] = modified.getutc.strftime("%a, %d %b %Y %H:%M:%S GMT") unless modified.nil?
      store.public = true if public
      cache_control.each { |key, value| store[key] = value } unless cache_control.nil?
      nil
    end

    def freshness_digest(validator, options)
      template = options[:template]
      key = +""
      key << ActiveSupport::Cache.retrieve_cache_key(validator)
      key << "/" << template.to_s if template
      key << "/" << VIEWS_DIGEST unless template == false || VIEWS_DIGEST.empty?
      _etaggers(options).each { |value| key << "/" << ActiveSupport::Cache.retrieve_cache_key(value) unless value.nil? }
      ActionController::Base.body_sha256_hex(key)[0, 32].to_s
    end

    # What the app's `etag { … }` blocks answer (`ingest::controller_etag`).
    def _etaggers(_options)
      []
    end

    def freshness_modified_at(object)
      return nil if object.nil?
      if object.is_a?(ActiveRecord::Base)
        return freshness_time(object.has_attribute?(:updated_at) ? object[:updated_at] : nil)
      end
      return freshness_time(object.maximum(:updated_at)) if object.is_a?(ActiveRecord::Relation)
      return freshness_modified_at_other(object) unless object.is_a?(Array)
      newest = nil
      object.each do |record|
        next unless record.is_a?(ActiveRecord::Base)
        at = freshness_modified_at(record)
        next if at.nil?
        newest = at if newest.nil? || at > newest
      end
      newest
    end

    # An object that is no model: the CRuby overlay asks it for `updated_at`, which Spinel cannot call where no class has one.
    def freshness_modified_at_other(_object)
      nil
    end

    def freshness_time(value)
      value.is_a?(String) ? ActiveSupport.parse_db_time(value) : value
    end

    # Rails' `Request#fresh?` under `strict_freshness` (RFC 9110 §13.2.2): If-Modified-Since counts only without an
    # If-None-Match, and a 304 only answers a GET or a HEAD.
    def request_fresh?
      return false unless conditional_get_verb_ok?
      given = request_if_none_match
      unless given.nil?
        tag = response.headers["ETag"]
        return !tag.nil? && if_none_match_matches?(given, tag)
      end
      since = request_header_value("If-Modified-Since")
      modified = response.headers["Last-Modified"]
      return false if since.nil? || modified.nil?
      conditional_get_unmodified?(since, modified)
    end
  end
end
