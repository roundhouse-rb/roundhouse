# frozen_string_literal: true

# Action View's text and media helpers that no shared runtime answers, as Rails 8.1.4 defines them.
module ActionView
  module ViewHelpers
    class Cycle
      attr_reader :values

      def initialize(values)
        @values = values
        reset
      end

      def reset = @index = 0
      def current_value = @values[(@index - 1) % @values.size].to_s

      def to_s
        value = @values[@index].to_s
        @index = (@index + 1) % @values.size
        value
      end
    end

    class << self
      # Not an ivar: Rails keeps the cycles on the view, one per request, as the slots are kept here.
      def __cycles = __slots[:__rh_cycles] ||= {}
      private :__cycles

      def cycle(first_value, *values)
        options = values.last.is_a?(Hash) ? values.pop : {}
        name = options.fetch(:name, "default")
        values.unshift(*first_value)
        held = __cycles[name]
        held = __cycles[name] = Cycle.new(values) unless held && held.values == values
        held.to_s
      end

      def current_cycle(name = "default") = __cycles[name]&.current_value
      def reset_cycle(name = "default") = __cycles[name]&.reset

      # Not `truncate`, the shared name for `String#truncate`, which knows no `escape:` and no block.
      def truncate_text(text, options = {}, &block)
        return unless text
        length = options.fetch(:length, 30)
        short = truncate(text, length: length, omission: options[:omission] || "...", separator: options[:separator])
        short = options[:escape] == false ? SafeString.new(short) : h(short)
        block && text.length > length ? SafeString.new("#{short}#{shown(block.call)}") : short
      end

      # What Rails' `capture` keeps of a block's value: a String, escaped unless it is html_safe.
      def shown(value) = value.is_a?(String) ? h(value) : SafeString.new("")
      private :shown

      def excerpt(text, phrase, options = {})
        return unless text && phrase
        separator = options[:separator] || ""
        regex = phrase.is_a?(Regexp) ? phrase : /#{Regexp.escape(phrase)}/i
        return unless (matches = text.match(regex))
        phrase = matches[0]
        phrase = text.split(separator).find { |part| part.match?(regex) } || phrase unless separator.empty?
        first, second = text.split(phrase, 2)
        prefix, first = excerpt_part(:last, first, separator, options)
        postfix, second = excerpt_part(:first, second, separator, options)
        affix = [first, first.empty? ? "" : separator, phrase, second.empty? ? "" : separator, second].join.strip
        [prefix, affix, postfix].join
      end

      def excerpt_part(side, part, separator, options)
        return "", "" unless part
        radius = options.fetch(:radius, 100)
        pieces = separator == "" ? part.chars : part.split(separator).reject(&:empty?)
        [pieces.length > radius ? options.fetch(:omission, "...") : "", pieces.public_send(side, radius).join(separator)]
      end
      private :excerpt_part

      # Not `simple_format`, the shared name the template lowering calls with the wrapper's tag second.
      def simple_format_text(text, html_options = {}, options = {})
        tag = options[:wrapper_tag] || "p"
        text = sanitize(text, options.fetch(:sanitize_options, {})) if options.fetch(:sanitize, true)
        return SafeString.new(content_tag(tag, nil, html_options)) if text.blank?
        paragraphs = text.to_str.gsub(/\r\n?/, "\n").split(/\n\n+/).map { |t| t.gsub(/([^\n]\n)(?=[^\n])/, '\1<br />') }
        SafeString.new(paragraphs.map { |t| content_tag_html(tag, t, html_options || {}) }.join("\n\n"))
      end

      def to_sentence(array, options = {})
        locale = options[:locale]
        i18n_conn = lambda do |key, fallback|
          if defined?(::I18n) && ::I18n.respond_to?(:runtime_lookup)
            loc = locale.nil? ? (::I18n.respond_to?(:locale) ? ::I18n.locale : nil) : locale
            loc_str = ::I18n.respond_to?(:locale_name) ? ::I18n.locale_name(loc) : loc.to_s
            val = ::I18n.runtime_lookup(loc_str, "support.array.#{key}", nil)
            val.nil? ? fallback : val
          else
            fallback
          end
        end
        defaults = {
          words_connector: i18n_conn.call("words_connector", ", "),
          two_words_connector: i18n_conn.call("two_words_connector", " and "),
          last_word_connector: i18n_conn.call("last_word_connector", ", and "),
        }
        options = defaults.merge(options)
        case array.length
        when 0 then SafeString.new("")
        when 1 then h(array[0])
        when 2 then safe_join([array[0], array[1]], options[:two_words_connector])
        else safe_join([safe_join(array[0...-1], options[:words_connector]), options[:last_word_connector], array[-1]])
        end
      end

      def escape_once(html)
        SafeString.new(html.to_s.gsub(/["><']|&(?!([a-zA-Z]+|(#\d+)|(#[xX][\dA-Fa-f]+));)/) { |c| CGI.escapeHTML(c) })
      end

      def cdata_section(content)
        SafeString.new("<![CDATA[#{content.to_s.gsub("]]>", "]]]]><![CDATA[>")}]]>")
      end

      # Not marked safe: Rails leaves this one for the page to escape.
      def strip_links(html)
        return nil if html.nil?
        raise NotImplementedError, "strip_links needs the rails-html-sanitizer gem" if RH_SANITIZER_VENDOR.nil?
        RH_SANITIZER_VENDOR.link_sanitizer.new.sanitize(html.to_s)
      end

      def link_to_unless(condition, name, options = {}, html_options = {}, &block)
        return shown(block.arity <= 1 ? block.call(name) : block.call(name, options, html_options)) if condition && block
        # Not escaped here for a name left bare: `link_to_if` has done it.
        SafeString.new(link_to_if(!condition, name, options, html_options, &block))
      end

      def favicon_link_tag(source = "favicon.ico", options = {})
        options = options.transform_keys(&:to_sym)
        href = media_path("image", source, options.delete(:skip_pipeline))
        SafeString.new(tag("link", { rel: "icon", type: "image/x-icon", href: href }.merge(options)))
      end

      def auto_discovery_link_tag(type = :rss, url = {}, tag_options = {})
        mime = tag_options[:type] || { rss: "application/rss+xml", atom: "application/atom+xml", json: "application/json" }[type]
        raise ArgumentError, "auto_discovery_link_tag takes a path or URL here, not url_for options" if url.is_a?(Hash)
        raise ArgumentError, "You should pass :type tag_option key explicitly, because you have passed #{type} type other than :rss, :atom, or :json." if mime.nil?
        SafeString.new(tag("link", rel: tag_options[:rel] || "alternate", type: mime, title: tag_options[:title] || type.to_s.upcase, href: url))
      end

      def field_set_tag(legend = nil, options = nil, &block)
        content = legend.blank? ? "" : content_tag("legend", legend)
        SafeString.new(content_tag_html("fieldset", "#{content}#{h(capture(&block)) if block}", options || {}))
      end

      def option_groups_from_collection_for_select(collection, group_method, group_label_method, key_method, value_method, selected_key = nil)
        SafeString.new(collection.map do |group|
          options = options_from_collection_for_select(group.public_send(group_method), key_method, value_method, selected_key)
          content_tag_html("optgroup", options, label: group.public_send(group_label_method))
        end.join)
      end

      def audio_tag(*sources) = media_tag("audio", sources)

      def video_tag(*sources)
        media_tag("video", sources) do |options|
          public_poster = options.delete(:poster_skip_pipeline)
          options[:poster] = media_path("image", options[:poster], public_poster) if options[:poster]
          options[:width], options[:height] = dimensions(options.delete(:size)) if options[:size]
        end
      end

      def dimensions(size)
        return size.to_s.split("x") if /\A\d+(?:\.\d+)?x\d+(?:\.\d+)?\z/.match?(size.to_s)
        [size, size] if /\A\d+(?:\.\d+)?\z/.match?(size.to_s)
      end
      private :dimensions

      # An attachment is its route, and past the pipeline a name is a file of its kind's public folder.
      def media_path(type, source, skip_pipeline)
        return source.route_url if source.respond_to?(:route_url)
        source = source.to_s
        return asset_path(source) unless skip_pipeline
        source.start_with?("/") || source.include?("://") ? source : "/#{type}s/#{source}"
      end
      private :media_path

      def media_tag(type, sources)
        options = sources.last.is_a?(Hash) ? sources.pop.transform_keys(&:to_sym) : {}
        sources = sources.flatten
        skip_pipeline = options.delete(:skip_pipeline)
        yield options if block_given?
        if sources.size > 1
          inner = sources.map { |source| tag("source", { src: media_path(type, source, skip_pipeline) }) }.join
          return SafeString.new(content_tag_html(type, inner, options))
        end
        SafeString.new(content_tag(type, nil, options.merge(src: media_path(type, sources.first, skip_pipeline))))
      end
      private :media_tag
    end
  end
end
