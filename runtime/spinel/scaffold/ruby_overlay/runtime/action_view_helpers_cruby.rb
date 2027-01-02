# frozen_string_literal: true
# CRuby-only spellings of shared ViewHelpers hot paths.
#
# The shared bodies are written in the one shape every target emitter
# lowers (see the comments on `boolean_attr?` and `needs_url_escape?`
# in action_view/view_helpers.rb): `||` chains of `==` / `include?`, and
# `out = out + ...` concatenation. Under CRuby those are 45 comparisons
# per attribute, 32 scans per URL value, and a new String per attribute
# appended; every sidebar room link goes through them all. Same output.
require "cgi/escape"
require "date"

module ActionView
  module ViewHelpers
    # Rails' BOOLEAN_ATTRIBUTES — the shared `boolean_attr?` chain, as a set.
    BOOLEAN_ATTRIBUTE_SET = %w[
      allowfullscreen allowpaymentrequest async autofocus autoplay checked
      compact controls declare default defaultchecked defaultmuted
      defaultselected defer disabled enabled formnovalidate hidden
      indeterminate inert ismap itemscope loop multiple muted nohref
      nomodule noresize noshade novalidate nowrap open pauseonexit
      playsinline pubdate readonly required reversed scoped seamless
      selected sortable truespeed typemustmatch visible
    ].to_h { |name| [name, true] }.freeze

    def self.boolean_attr?(name)
      BOOLEAN_ATTRIBUTE_SET.key?(name)
    end

    # One scan with the pattern the gsub that follows uses.
    def self.needs_url_escape?(s)
      # Rails escapes the bytes of an invalid String too, where `match?` raises.
      !s.valid_encoding? || s.match?(URL_RESERVED_CHAR)
    end

    # Skip redundant `include?("\"")` after `CGI.escapeHTML` for ordinary
    # (non-html_safe) strings since `CGI.escapeHTML` already encodes `"`.
    def self.attr_escape(s)
      s = s.to_s unless s.is_a?(String)
      return CGI.escapeHTML(s) if s.instance_of?(String)
      if s.respond_to?(:html_safe?) && s.html_safe?
        return s unless s.include?("\"")
        return s.gsub("\"", "&quot;")
      end
      CGI.escapeHTML(s)
    end

    # The shared `xml_name_escape`'s rule, with anchored regexps the
    # shared body cannot use (its patterns are the shared constants): a
    # valid name answers after one `match?` and no new String.
    XML_NAME_SAFE = /\A[@:A-Z_a-z][@:A-Z_a-z.0-9-]*\z/
    XML_NAME_BLANK = /\A[\t\n\x0b\f\r ]*\z/

    def self.xml_name_escape(name)
      return name if name.match?(XML_NAME_SAFE)
      return "" if name.match?(XML_NAME_BLANK)
      name[0].gsub(XML_NAME_INVALID_START, "_") + name[1..].gsub(XML_NAME_INVALID_CHAR, "_")
    end

    # The shared `escape_segment`'s bytes: the unreserved ones, the
    # sub-delims, `:` and `@` as they are, every other byte as `%XX`.
    # A segment with nothing to escape (an id, a signed id) is one copy;
    # the rest is one `gsub` over the bytes, where the shared body adds two
    # new Strings per byte.
    SEGMENT_PLAIN = /\A[0-9A-Za-z\-._~!$&'()*+,;=:@]*\z/
    SEGMENT_ESCAPED_BYTE = /[^0-9A-Za-z\-._~!$&'()*+,;=:@]/n
    SEGMENT_PERCENT = (0..255).map { |b| format("%%%02X", b).freeze }.freeze

    def self.escape_segment(s)
      return "" if s.empty?
      # A plain String copy, as the shared body answers, even for a subclass in (an html_safe buffer stays unsafe).
      return String.new(s).force_encoding(Encoding::UTF_8) if s.ascii_only? && s.match?(SEGMENT_PLAIN)
      s.b.gsub(SEGMENT_ESCAPED_BYTE) { |byte| SEGMENT_PERCENT[byte.ord] }.force_encoding(Encoding::UTF_8)
    end

    # An attribute's escaped name depends on its key alone, and an app writes
    # the same few names on every row: each is kept, per key, in a frozen Hash
    # that a miss replaces whole (a lost race only recomputes), up to
    # ATTRIBUTE_NAMES_CAP keys. Only Symbols and UTF-8 or ASCII Strings are
    # kept; a String key is copied frozen, so a caller changing its own
    # String afterwards meets a miss, not the old name. Only such a key is
    # looked up: a String subclass equal to a kept key is a Hash hit by
    # content, and its own `to_s` names it.
    ATTRIBUTE_NAMES_CAP = 512

    def self.attribute_name_key?(k)
      k.instance_of?(Symbol) || (k.instance_of?(String) && (k.encoding == Encoding::UTF_8 || k.ascii_only?))
    end

    def self.attribute_name(k)
      kept = attribute_name_key?(k)
      names = @rh_attribute_names
      if kept
        name = names && names[k]
        return name unless name.nil?
      end
      name = xml_name_escape(k.to_s)
      if kept && (names.nil? || names.size < ATTRIBUTE_NAMES_CAP)
        name = name.frozen? ? name : name.dup.freeze
        @rh_attribute_names = (names || {}).merge((k.is_a?(String) ? k.dup.freeze : k) => name).freeze
      end
      name
    end

    # A nested `data:` / `aria:` name, kept the same way per outer and inner key.
    def self.nested_attribute_name(k, inner_k)
      kept = attribute_name_key?(k) && attribute_name_key?(inner_k)
      names = @rh_nested_attribute_names
      if kept
        inner = names && names[k]
        name = inner && inner[inner_k]
        return name unless name.nil?
      end
      name = xml_name_escape(k.to_s + "-" + inner_k.to_s.tr("_", "-"))
      if kept &&
         (names.nil? || names.size < ATTRIBUTE_NAMES_CAP) && (inner.nil? || inner.size < ATTRIBUTE_NAMES_CAP)
        name = name.frozen? ? name : name.dup.freeze
        kept_inner = (inner || {}).merge((inner_k.is_a?(String) ? inner_k.dup.freeze : inner_k) => name).freeze
        @rh_nested_attribute_names = (names || {}).merge((k.is_a?(String) ? k.dup.freeze : k) => kept_inner).freeze
      end
      name
    end

    def self.render_attrs(attrs)
      return "" if attrs.empty?
      out = +""
      attrs.each do |k, v|
        next if v.nil?
        name = attribute_name(k)
        # A blank name is no attribute, as in the shared body.
        next if name.empty?
        if v.is_a?(Hash) && name == "class"
          out << " class=\"" << attr_escape(v.filter_map { |ck, cv| ck.to_s if cv && !ck.to_s.empty? }.join(" ")) << "\""
        elsif v.is_a?(Hash)
          v.each do |inner_k, inner_v|
            next if inner_v.nil?
            inner_name = nested_attribute_name(k, inner_k)
            next if inner_name.empty?
            out << " " << inner_name << "=\"" << attr_escape(nested_attr_text(inner_name, inner_v)) << "\""
          end
        elsif boolean_attr?(name)
          out << " " << name << "=\"" << name << "\"" unless v == false
        else
          out << " " << name << "=\"" << attr_escape(attr_value_text(name, v)) << "\""
        end
      end
      out
    end

    DYNAMIC_INPUT_TYPES = {
      "text_field" => "text",
      "url_field" => "url",
      "email_field" => "email",
      "number_field" => "number",
      "range_field" => "range",
      "search_field" => "search",
      "telephone_field" => "tel",
      "color_field" => "color",
      "datetime_local_field" => "datetime-local",
      "date_field" => "date",
      "hidden_field" => "hidden",
      "password_field" => "password",
      "file_field" => "file"
    }.freeze

    def self.form_field_name(model_name, field_str, multiple: false)
      field_str = field_str.delete_suffix("?")
      base = model_name.empty? ? field_str : "#{model_name}[#{field_str}]"
      multiple ? "#{base}[]" : base
    end

    def self.form_field_id(id_prefix, model_name, field_str, *suffixes)
      sanitized_obj = model_name.to_s.gsub(/\]\[|[^-a-zA-Z0-9:.]/, "_").sub(/_$/, "")
      parts = []
      parts << id_prefix.to_s unless id_prefix.nil? || id_prefix.to_s.empty?
      parts << sanitized_obj unless sanitized_obj.empty?
      # Not sanitized as the object's name is: Rails keeps `tier[a]` whole.
      parts << field_str.to_s.delete_suffix("?")
      suffixes.each do |suffix|
        next if suffix.nil?
        text = suffix.to_s
        parts << text unless text.empty?
      end
      parts.join("_")
    end

    def self.form_opt_key?(opts, sym_key)
      opts.key?(sym_key) || opts.key?(sym_key.to_s)
    end

    def self.form_opt_pop(opts, sym_key)
      return opts.delete(sym_key) if opts.key?(sym_key)
      opts.delete(sym_key.to_s)
    end

    def self.form_read_record_value(record, field_str)
      # Never read from a Hash (e.g. `fields_for :credentials` where the nested
      # object is a stored credentials Hash — Rails keeps those fields write-only
      # and Hash methods like `#key`/`#size` are not form attributes).
      return nil if record.nil? || record.is_a?(Hash)
      sym = field_str.to_sym
      return nil unless record.respond_to?(sym)
      m = record.method(sym)
      return nil unless m.arity == 0 || m.arity == -1
      record.public_send(sym)
    end

    def self.form_builder_label_open(model_name, id_prefix, field, opts = {}, extra_opts = nil)
      field_str = field.to_s
      attrs = opts.is_a?(Hash) ? opts.dup : {}
      attrs.merge!(extra_opts) if extra_opts.is_a?(Hash)
      unless form_opt_key?(attrs, :for)
        attrs[:for] = form_field_id(id_prefix, model_name, field_str)
      end
      "<label#{render_attrs(attrs)}>"
    end

    def self.form_builder_field(method_name, model_name, id_prefix, record, field, rest_args = [], errors = false)
      html = form_builder_field_tag(method_name, model_name, id_prefix, record, field, rest_args)
      return html unless errors && !record.nil? && record.error_messages_for(field.to_s).any?
      # Not one wrapper around both: Rails leaves out the hidden input ahead of a check box or a file field, and gives a
      # select's its own. A value's `>` is escaped.
      hidden = %w[check_box file_field select].include?(method_name) ? html[/\A<input[^>]*type="hidden"[^>]*>/].to_s : ""
      wrapped = ->(tag) { "<div class=\"field_with_errors\">#{tag}</div>" }
      "#{method_name == "select" && !hidden.empty? ? wrapped.(hidden) : hidden}#{wrapped.(html[hidden.length..])}"
    end

    def self.form_builder_field_tag(method_name, model_name, id_prefix, record, field, rest_args)
      field_str = field.to_s
      case method_name
      when "label"
        text = nil
        opts = {}
        if rest_args.length >= 2 && rest_args[1].is_a?(Hash)
          text = rest_args[0]
          opts = rest_args[1].dup
        elsif rest_args.length == 1
          if rest_args[0].is_a?(Hash)
            opts = rest_args[0].dup
          else
            text = rest_args[0]
          end
        end
        unless form_opt_key?(opts, :for)
          opts[:for] = form_field_id(id_prefix, model_name, field_str)
        end
        label_text = text.nil? ? ActiveSupport.humanize(field_str) : text.to_s
        rendered_text = (text.respond_to?(:html_safe?) && text.html_safe?) ? label_text : html_escape(label_text)
        "<label#{render_attrs(opts)}>#{rendered_text}</label>"
      when "text_area"
        opts = rest_args.last.is_a?(Hash) ? rest_args.last.dup : {}
        has_val = form_opt_key?(opts, :value)
        val = has_val ? form_opt_pop(opts, :value) : form_read_record_value(record, field_str)
        opts[:name] = form_field_name(model_name, field_str) unless form_opt_key?(opts, :name)
        opts[:id] = form_field_id(id_prefix, model_name, field_str) unless form_opt_key?(opts, :id)
        body = val.nil? ? "" : html_escape(val.to_s)
        "<textarea#{render_attrs(opts)}>\n#{body}</textarea>"
      when "select"
        choices = rest_args[0]
        options = rest_args[1].is_a?(Hash) ? rest_args[1].dup : {}
        html_opts = rest_args[2].is_a?(Hash) ? rest_args[2].dup : {}
        selected = form_opt_key?(options, :selected) ? form_opt_pop(options, :selected) : form_read_record_value(record, field_str)
        disabled_opt = form_opt_pop(options, :disabled)
        has_include_blank = form_opt_key?(options, :include_blank)
        include_blank = form_opt_pop(options, :include_blank)
        prompt = form_opt_pop(options, :prompt)
        include_hidden = form_opt_key?(options, :include_hidden) ? form_opt_pop(options, :include_hidden) : true
        form_opt_pop(options, :object)
        form_opt_pop(options, :index)
        form_opt_pop(options, :namespace)
        # Remaining non-behavioral keys passed in the 2nd hash (e.g. `f.select f, choices, required: true`)
        # flow into HTML attributes without overriding explicit `html_opts`.
        options.each do |k, v|
          html_opts[k] = v unless form_opt_key?(html_opts, k.to_sym)
        end
        multiple = !!(html_opts[:multiple] || html_opts["multiple"])
        html_opts[:name] = form_field_name(model_name, field_str, multiple: multiple) unless form_opt_key?(html_opts, :name)
        html_opts[:id] = form_field_id(id_prefix, model_name, field_str) unless form_opt_key?(html_opts, :id)
        out = +""
        if multiple && include_hidden
          name_val = html_opts[:name] || html_opts["name"]
          hidden_attrs = { name: name_val.to_s, type: "hidden", value: "", autocomplete: "off" }
          disabled_attr = html_opts[:disabled] || html_opts["disabled"]
          hidden_attrs[:disabled] = disabled_attr if disabled_attr
          out << "<input" << render_attrs(hidden_attrs) << " />"
        end
        out << "<select" << render_attrs(html_opts) << ">"
        if prompt && (selected.nil? || selected.to_s.empty?)
          prompt_text = prompt == true ? "Please select" : prompt.to_s
          out << "<option value=\"\">" << html_escape(prompt_text) << "</option>"
        end
        required_attr = !!(html_opts[:required] || html_opts["required"])
        size_attr = html_opts[:size] || html_opts["size"]
        single_row = size_attr.nil? || size_attr.to_i <= 1
        effective_blank = if has_include_blank
          include_blank
        elsif required_attr && !multiple && single_row && !prompt
          true
        else
          false
        end
        if effective_blank
          blank_text = effective_blank == true ? "" : html_escape(effective_blank.to_s)
          out << "<option value=\"\" label=\" \">" << blank_text << "</option>"
        end
        if choices.is_a?(String)
          out << choices
        elsif choices.respond_to?(:each)
          selected_list = selected.is_a?(Array) ? selected.map(&:to_s) : nil
          disabled_list = disabled_opt.is_a?(Array) ? disabled_opt.map(&:to_s) : nil
          choices.each do |item|
            if item.is_a?(Array)
              opt_text = item[0]
              opt_val = item.length > 1 ? item[1] : item[0]
              opt_attrs = item[2].is_a?(Hash) ? item[2].dup : {}
            else
              opt_text = item
              opt_val = item
              opt_attrs = {}
            end
            val_str = opt_val.to_s
            is_selected = selected_list ? selected_list.include?(val_str) : (!selected.nil? && val_str == selected.to_s)
            is_disabled = disabled_list ? disabled_list.include?(val_str) : (!disabled_opt.nil? && val_str == disabled_opt.to_s)
            out << "<option"
            out << " selected=\"selected\"" if is_selected
            out << " disabled=\"disabled\"" if is_disabled
            out << " value=\"" << html_escape(val_str) << "\""
            out << render_attrs(opt_attrs) unless opt_attrs.empty?
            out << ">" << html_escape(opt_text.to_s) << "</option>"
          end
        end
        out << "</select>"
        out
      when "check_box"
        opts = rest_args[0].is_a?(Hash) ? rest_args[0].dup : {}
        checked_value = (rest_args.length > 1 ? rest_args[1] : "1").to_s
        unchecked_value = rest_args.length > 2 ? rest_args[2] : "0"
        include_hidden = form_opt_key?(opts, :include_hidden) ? form_opt_pop(opts, :include_hidden) : true
        name = form_opt_key?(opts, :name) ? (opts[:name] || opts["name"]) : form_field_name(model_name, field_str)
        opts[:name] = name unless form_opt_key?(opts, :name)
        opts[:id] = form_field_id(id_prefix, model_name, field_str) unless form_opt_key?(opts, :id)
        opts[:type] = "checkbox"
        opts[:value] = checked_value
        unless form_opt_key?(opts, :checked)
          v = form_read_record_value(record, field_str)
          is_checked = if v == true
            true
          elsif v.is_a?(Integer)
            v == checked_value.to_i && checked_value.match?(/\A-?\d+\z/)
          elsif !v.nil? && v != false
            v.to_s == checked_value
          else
            false
          end
          opts[:checked] = "checked" if is_checked
        end
        out = +""
        if include_hidden && !unchecked_value.nil?
          hidden_attrs = { name: name.to_s, type: "hidden", value: unchecked_value.to_s, autocomplete: "off" }
          disabled_attr = opts[:disabled] || opts["disabled"]
          hidden_attrs[:disabled] = disabled_attr if disabled_attr
          form_attr = opts[:form] || opts["form"]
          hidden_attrs[:form] = form_attr if form_attr
          out << "<input" << render_attrs(hidden_attrs) << " />"
        end
        out << "<input" << render_attrs(opts) << " />"
        out
      when "radio_button"
        tag_value = rest_args[0].to_s
        opts = rest_args[1].is_a?(Hash) ? rest_args[1].dup : {}
        opts[:type] = "radio"
        opts[:value] = tag_value
        opts[:name] = form_field_name(model_name, field_str) unless form_opt_key?(opts, :name)
        unless form_opt_key?(opts, :id)
          sanitized_val = tag_value.downcase.gsub(/\s/, "_").gsub(/[^-\w]/, "")
          opts[:id] = "#{form_field_id(id_prefix, model_name, field_str)}_#{sanitized_val}"
        end
        unless form_opt_key?(opts, :checked)
          v = form_read_record_value(record, field_str)
          opts[:checked] = "checked" if !v.nil? && v.to_s == tag_value
        end
        "<input#{render_attrs(opts)} />"
      else
        input_type = DYNAMIC_INPUT_TYPES[method_name]
        return "" unless input_type
        opts = rest_args.last.is_a?(Hash) ? rest_args.last.dup : {}
        valueless = (method_name == "password_field" || method_name == "file_field")
        has_val = form_opt_key?(opts, :value)
        val = has_val ? form_opt_pop(opts, :value) : (valueless ? nil : form_read_record_value(record, field_str))
        opts[:type] = input_type unless form_opt_key?(opts, :type)
        opts[:value] = val.to_s unless val.nil?
        multiple = !!(opts[:multiple] || opts["multiple"]) && method_name == "file_field"
        include_hidden = method_name == "file_field" && form_opt_key?(opts, :include_hidden) ? !!form_opt_pop(opts, :include_hidden) : false
        opts[:name] = form_field_name(model_name, field_str, multiple: multiple) unless form_opt_key?(opts, :name)
        opts[:id] = form_field_id(id_prefix, model_name, field_str) unless form_opt_key?(opts, :id)
        out = +""
        if multiple && include_hidden
          name_val = opts[:name] || opts["name"]
          hidden_attrs = { name: name_val.to_s, type: "hidden", value: "", autocomplete: "off" }
          disabled_attr = opts[:disabled] || opts["disabled"]
          hidden_attrs[:disabled] = disabled_attr if disabled_attr
          out << "<input" << render_attrs(hidden_attrs) << " />"
        end
        out << "<input" << render_attrs(opts) << " />"
        out
      end
    end

    # Evaluate a lazy CRuby `render layout:` block (or pass a pre-rendered
    # String / nil through) when a layout partial actually reaches `<%= yield %>`.
    def self.render_yield(value)
      value.is_a?(Proc) ? value.call.to_s : value.to_s
    end

    def self.render_yield_into(io, value)
      if value.is_a?(Proc)
        if value.arity == 0
          io << value.call.to_s
        else
          mark = io.respond_to?(:length) ? io.length : nil
          begin
            value.call(io)
          rescue Exception
            io.slice!(mark, io.length - mark) if mark && io.respond_to?(:slice!) && io.length > mark
            raise
          end
        end
      elsif !value.nil?
        io << value.to_s
      end
      nil
    end

    # Rails' `tag_options` for a single dynamic attribute: expand nested Hash
    # values (`data: { fact: "save" }`, `aria: { label: "x" }`, `class: { a: true }`)
    # through `render_attrs`, honor boolean attributes (`disabled: true/false`),
    # and coerce array/token values with `attr_value_text`.
    def self.tag_attr(key, value)
      return "" if value.nil?
      return render_attrs({ key => value }) if value.is_a?(Hash)
      name = attribute_name(key)
      return "" if name.empty?
      if boolean_attr?(name)
        value == false ? "" : " #{name}=\"#{name}\""
      else
        " #{name}=\"#{attr_escape(attr_value_text(name, value))}\""
      end
    end

    # turbo-rails drive & frame helpers for templates/helpers that reach
    # `ActionView::ViewHelpers` dynamically (including `turbo_frame_tag` with
    # splatted `**attributes` and `turbo_refreshes_with` inside `content_for`).
    def self.turbo_refresh_method_tag(method = :replace)
      m = method.to_s
      raise ArgumentError, "Invalid refresh method: #{m}" unless m == "replace" || m == "morph"
      SafeString.new(%(<meta name="turbo-refresh-method" content="#{html_escape(m)}">))
    end

    def self.turbo_refresh_scroll_tag(scroll = :reset)
      s = scroll.to_s
      raise ArgumentError, "Invalid refresh scroll: #{s}" unless s == "reset" || s == "preserve"
      SafeString.new(%(<meta name="turbo-refresh-scroll" content="#{html_escape(s)}">))
    end

    def self.turbo_refreshes_with(method: :replace, scroll: :reset)
      content_for_set(:head, turbo_refresh_method_tag(method).to_s)
      content_for_set(:head, turbo_refresh_scroll_tag(scroll).to_s)
      nil
    end

    def self.turbo_page_requires_reload
      content_for_set(:head, '<meta name="turbo-visit-control" content="reload">')
      nil
    end

    def self.turbo_exempts_page_from_cache
      content_for_set(:head, '<meta name="turbo-cache-control" content="no-cache">')
      nil
    end

    def self.turbo_exempts_page_from_preview
      content_for_set(:head, '<meta name="turbo-cache-control" content="no-preview">')
      nil
    end

    def self.turbo_frame_tag(*ids, src: nil, target: nil, **attributes, &block)
      attrs = {}
      attributes.each { |k, v| attrs[k] = v }
      unless ids.empty?
        id = if ids.first.is_a?(Class) || ids.first.respond_to?(:to_key)
          ids.length > 1 ? dom_id(ids[0], ids[1]) : dom_id(ids[0])
        else
          ids.map(&:to_s).join("_")
        end
        attrs.delete("id")
        attrs[:id] = id
      end
      unless src.nil?
        attrs.delete("src")
        resolved_src = if !src.is_a?(String) && (src.respond_to?(:to_model) || src.class.respond_to?(:table_name))
          url_for(src)
        else
          src
        end
        attrs[:src] = resolved_src
      end
      unless target.nil?
        attrs.delete("target")
        attrs[:target] = target
      end
      body = if block
        captured = block.call
        if captured.is_a?(SafeString)
          captured.html_safe? ? captured.to_s : html_escape(captured.to_s)
        elsif captured.is_a?(String)
          html_escape(captured)
        else
          ""
        end
      else
        ""
      end
      SafeString.new("<turbo-frame#{render_attrs(attrs)}>#{body}</turbo-frame>")
    end

    # Rails' `text_area_tag`: omit default `:name`/`:id` when `opts` supplies
    # an explicit override so rendered `<textarea>` elements never carry
    # duplicate `id=` or `name=` attributes.
    def self.text_area_tag(name, content = nil, opts = {})
      size = opts[:size] || opts["size"]
      if size.is_a?(String)
        cols, rows = size.split("x")
        opts = opts.reject { |option, _| option.to_s == "size" }
        opts = opts.merge(cols: cols, rows: rows) unless rows.nil?
      end
      name_s = name.to_s
      head = {}
      unless opts.is_a?(Hash) && (opts.key?(:name) || opts.key?("name"))
        head[:name] = name_s
      end
      unless opts.is_a?(Hash) && (opts.key?(:id) || opts.key?("id"))
        head[:id] = sanitize_to_id(name_s)
      end
      "<textarea#{render_attrs(head)}#{render_attrs(opts)}>\n#{html_escape(content.to_s)}</textarea>"
    end

    # Rails' `ActionView::Helpers::TextHelper#highlight`: highlight matching
    # phrases inside `text` (sanitized by default unless `sanitize: false`).
    def self.highlight(text, phrases, options = {}, &block)
      raw_text = text.to_s
      do_sanitize = options.is_a?(Hash) && options.key?(:sanitize) ? options[:sanitize] : true
      highlighter = (options.is_a?(Hash) && options[:highlighter]) || '<mark>\1</mark>'
      source = do_sanitize ? sanitize(raw_text).to_s : raw_text
      list = Array(phrases).compact.reject { |p| p.respond_to?(:empty?) && p.empty? }
      return SafeString.new(source) if source.empty? || list.empty?
      union = Regexp.union(list.map { |p| p.is_a?(Regexp) ? p : /#{Regexp.escape(p.to_s)}/i })
      re = /(#{union})/
      # Walk HTML tags vs text segments so plain `>` in text is never mistaken
      # for a tag boundary while markup tags remain untouched.
      highlighted = source.gsub(/(<[^>]*>)|([^<]+)/) do |seg|
        if Regexp.last_match(1)
          seg
        elsif block
          seg.gsub(re) { |match| block.call(match).to_s }
        else
          seg.gsub(re, highlighter.to_s)
        end
      end
      SafeString.new(highlighted)
    end

    def self.form_input_tag(ty, name, id, value_attr, opts)
      out = {}
      if opts.is_a?(Hash)
        opts.each do |k, v|
          out[k.to_s] = v
        end
      end
      if out.key?("type") && (out["type"].nil? || out["type"] == false)
        out.delete("type")
      end
      maxlength = out["maxlength"]
      size_attr = (!out.key?("size") && !maxlength.nil? && !maxlength.to_s.empty?) ? %( size="#{html_escape(maxlength.to_s)}") : ""
      type_attr = out.key?("type") ? "" : %( type="#{html_escape(ty)}")
      val_part = out.key?("value") ? "" : value_attr
      name_attr = (out.key?("name") || name.empty?) ? "" : %( name="#{html_escape(name)}")
      id_attr = (out.key?("id") || id.empty?) ? "" : %( id="#{html_escape(id)}")
      "<input#{render_attrs(out)}#{size_attr}#{type_attr}#{val_part}#{name_attr}#{id_attr} />"
    end

    def self.form_text_area_tag(name, id, escaped_body, opts)
      out = {}
      if opts.is_a?(Hash)
        opts.each do |k, v|
          out[k.to_s] = v
        end
      end
      body = if out.key?("value")
        raw_val = out.delete("value")
        raw_val.nil? ? "" : html_escape(raw_val.to_s)
      else
        escaped_body
      end
      if out.key?("size")
        size = out.delete("size")
        unless size.nil?
          parts = size.to_s.split("x", 2)
          out["cols"] = parts[0] unless out.key?("cols")
          out["rows"] = parts[1] if parts.length > 1 && !out.key?("rows")
        end
      end
      name_attr = (out.key?("name") || name.empty?) ? "" : %( name="#{html_escape(name)}")
      id_attr = (out.key?("id") || id.empty?) ? "" : %( id="#{html_escape(id)}")
      "<textarea#{render_attrs(out)}#{name_attr}#{id_attr}>\n#{body}</textarea>"
    end

    # Dynamic partial/layout/inline rendering on CRuby for runtime `render`
    # calls that static view lowering could not resolve (e.g. splatted locals
    # `render("cards/dataset_spot", **{ card: card }.merge(spot))`, controller
    # `turbo_stream.replace(..., partial: ...)`, or `ActionView::TestCase#render`).
    def self.render_view_dynamic(options = nil, locals_arg = nil, caller_dir: nil, controller: nil, context: nil, **kwargs, &block)
      ctrl = controller || (defined?(ActionController::Current) ? ActionController::Current.controller : nil)
      if options.is_a?(Hash)
        opts = options.merge(kwargs)
        options = nil
      else
        opts = kwargs.dup
      end

      if opts.key?(:inline)
        return render_erb_inline(opts[:inline].to_s, locals: opts[:locals] || {}, context: context, controller: ctrl)
      end

      if options.respond_to?(:render_in)
        view_ctx = context || (defined?(ActionView::Base) ? ActionView::Base.new : self)
        return SafeString.new(options.render_in(view_ctx, &block).to_s)
      end

      path = nil
      locals = {}
      collection = nil
      has_collection = false
      has_object = false
      object_val = nil
      as_name = nil
      spacer_template = nil
      partial_layout = nil
      if options.is_a?(String) || options.is_a?(Symbol)
        path = options.to_s
        locals.merge!(locals_arg) if locals_arg.is_a?(Hash)
        if opts.key?(:locals) && opts[:locals].is_a?(Hash)
          locals.merge!(opts[:locals])
        else
          opts.each { |k, v| locals[k] = v unless k == :formats || k == :variants }
        end
      elsif opts.key?(:partial)
        path = opts[:partial].to_s
        locals.merge!(opts[:locals]) if opts[:locals].is_a?(Hash)
        if opts.key?(:collection)
          has_collection = true
          collection = opts[:collection]
        elsif opts.key?(:object)
          has_object = true
          object_val = opts[:object]
        end
        as_name = opts[:as].to_s if opts.key?(:as) && !opts[:as].nil?
        spacer_template = opts[:spacer_template].to_s if opts.key?(:spacer_template) && !opts[:spacer_template].nil?
        partial_layout = opts[:layout].to_s if opts.key?(:layout) && opts[:layout] && !opts[:layout].to_s.empty?
        opts.each { |k, v| locals[k] = v unless %i[partial locals formats variants object collection as spacer_template layout].include?(k) }
      elsif opts.key?(:template)
        path = opts[:template].to_s
        locals.merge!(opts[:locals]) if opts[:locals].is_a?(Hash)
        partial_layout = opts[:layout].to_s if opts.key?(:layout) && opts[:layout] && !opts[:layout].to_s.empty?
      elsif opts.key?(:layout) && opts[:layout]
        path = opts[:layout].to_s
        locals.merge!(opts[:locals]) if opts[:locals].is_a?(Hash)
        opts.each { |k, v| locals[k] = v unless %i[layout locals formats variants].include?(k) }
      elsif opts.key?(:plain)
        return opts[:plain].to_s
      elsif opts.key?(:html)
        return SafeString.new(erb_escape(opts[:html]))
      else
        raise ArgumentError, "render: unsupported dynamic render options #{opts.keys.inspect}"
      end

      path = "#{caller_dir}/#{path}" if caller_dir && !caller_dir.empty? && !path.include?("/")
      mod, meth = resolve_view_method(path, formats: opts[:formats])
      local_name = (as_name && !as_name.empty?) ? as_name : path.to_s.split("/").last.to_s.sub(/\A_/, "")
      wrap_layout = if partial_layout
        layout_path = (caller_dir && !caller_dir.empty? && !partial_layout.include?("/")) ? "#{caller_dir}/#{partial_layout}" : partial_layout
        l_mod, l_meth = resolve_view_method(layout_path)
        lambda { |rendered, item_locals| invoke_view_method(l_mod, l_meth, item_locals, ctrl) { SafeString.new(rendered.to_s) } }
      end
      if has_collection
        return SafeString.new("") if collection.nil?
        items = collection.respond_to?(:to_a) ? collection.to_a : Array(collection)
        return SafeString.new("") if items.empty?
        spacer_html = if spacer_template
          sp_path = (caller_dir && !caller_dir.empty? && !spacer_template.include?("/")) ? "#{caller_dir}/#{spacer_template}" : spacer_template
          sp_mod, sp_meth = resolve_view_method(sp_path)
          invoke_view_method(sp_mod, sp_meth, locals, ctrl).to_s
        end
        parts = []
        items.each_with_index do |item, idx|
          item_locals = locals.merge(local_name.to_sym => item, :"#{local_name}_counter" => idx)
          rendered = invoke_view_method(mod, meth, item_locals, ctrl, &block)
          rendered = wrap_layout.call(rendered, item_locals) if wrap_layout
          parts << rendered.to_s
        end
        return SafeString.new(spacer_html ? parts.join(spacer_html) : parts.join)
      end
      if has_object
        locals = locals.merge(local_name.to_sym => object_val)
      end
      rendered = invoke_view_method(mod, meth, locals, ctrl, &block)
      wrap_layout ? wrap_layout.call(rendered, locals) : rendered
    end

    def self.resolve_view_method(path, formats: nil)
      raise NameError, "Views module is not defined" unless defined?(Views)
      segments = path.to_s.split("/").reject(&:empty?)
      leaf = segments.pop.to_s.sub(/\A_/, "")
      mod = Views
      segments.each do |seg|
        const_name = seg.split("_").map { |part| part.empty? ? "" : part[0].upcase + part[1..] }.join
        unless mod.const_defined?(const_name, false)
          raise NameError, "uninitialized constant #{mod}::#{const_name} for view #{path.inspect}"
        end
        mod = mod.const_get(const_name, false)
      end
      fmt_list = formats.nil? ? [] : Array(formats).map { |f| f.to_s }.reject(&:empty?)
      meth_name = nil
      fmt_list.each do |fmt|
        next if fmt == "html"
        if mod.respond_to?("#{leaf}_#{fmt}")
          meth_name = :"#{leaf}_#{fmt}"
          break
        elsif mod.respond_to?("_#{leaf}_#{fmt}")
          meth_name = :"_#{leaf}_#{fmt}"
          break
        end
      end
      if meth_name.nil?
        meth_name = if mod.respond_to?(leaf)
          leaf.to_sym
        elsif mod.respond_to?("_#{leaf}")
          :"_#{leaf}"
        else
          raise NoMethodError, "undefined view method #{leaf.inspect} on #{mod} for #{path.inspect}"
        end
      end
      [mod, mod.method(meth_name)]
    end

    def self.invoke_view_method(mod, meth, locals, ctrl, &block)
      str_locals = {}
      locals.each { |k, v| str_locals[k.to_s] = v }
      params = meth.parameters
      has_yield_body = params.any? { |_, n| n == :yield_body }
      yielded = (has_yield_body && block) ? block.call : nil

      lookup = lambda do |pname|
        key = pname.to_s
        if str_locals.key?(key)
          [true, str_locals[key]]
        elsif key == "yield_body" && block
          safe_yield = html_safe_value?(yielded) ?
            SafeString.new(yielded.to_s) :
            SafeString.new(html_escape(yielded))
          [true, safe_yield]
        elsif key == "flash" && ctrl && ctrl.respond_to?(:flash)
          [true, ctrl.flash]
        elsif key == "notice" && ctrl && ctrl.respond_to?(:flash)
          [true, ctrl.flash[:notice]]
        elsif key == "alert" && ctrl && ctrl.respond_to?(:flash)
          [true, ctrl.flash[:alert]]
        elsif ctrl && ctrl.instance_variable_defined?(:"@#{key}")
          [true, ctrl.instance_variable_get(:"@#{key}")]
        else
          [false, nil]
        end
      end

      pos_args = []
      pending_opts = []
      kw_args = {}
      has_keyrest = false
      params.each do |kind, pname|
        case kind
        when :req
          pending_opts.each { |_, v| pos_args << v }
          pending_opts.clear
          found, val = lookup.call(pname)
          pos_args << (found ? val : nil)
        when :opt
          pending_opts << lookup.call(pname)
        when :keyreq
          found, val = lookup.call(pname)
          kw_args[pname] = found ? val : nil
        when :key
          found, val = lookup.call(pname)
          kw_args[pname] = val if found
        when :keyrest
          has_keyrest = true
        end
      end
      pending_opts.pop while !pending_opts.empty? && !pending_opts.last[0]
      pending_opts.each { |_, v| pos_args << v }
      if has_keyrest
        known = params.map { |_, n| n.to_s }
        str_locals.each { |k, v| kw_args[k.to_sym] = v unless known.include?(k) }
      end

      result = if kw_args.empty?
        has_yield_body ? mod.public_send(meth.name, *pos_args) : mod.public_send(meth.name, *pos_args, &block)
      else
        has_yield_body ? mod.public_send(meth.name, *pos_args, **kw_args) : mod.public_send(meth.name, *pos_args, **kw_args, &block)
      end
      result.is_a?(SafeString) ? result : SafeString.new(result.to_s)
    end

    def self.html_safe_value?(value)
      value.respond_to?(:html_safe?) && !!value.html_safe?
    end

    def self.erb_escape(value)
      return "" if value.nil?
      return value.to_s if html_safe_value?(value)
      html_escape(value)
    end

    class InlineErbContext
      def initialize(controller = nil)
        @__rh_controller = controller
        if controller
          controller.instance_variables.each do |ivar|
            next if ivar == :@__rh_controller || ivar == :@_rh_erbout
            instance_variable_set(ivar, controller.instance_variable_get(ivar))
          end
        end
      end

      def flash
        @__rh_controller && @__rh_controller.respond_to?(:flash) ? @__rh_controller.flash : {}
      end

      def tag(*args, **kwargs, &block)
        if args.empty? && kwargs.empty? && block.nil?
          ActionView::TagBuilder.new
        else
          ActionView::ViewHelpers.tag(*args, **kwargs, &block)
        end
      end

      def content_tag(name, content_or_options = nil, options = nil, escape = true, &block)
        if block
          body = block.call
          opts = content_or_options.is_a?(Hash) ? content_or_options : {}
          if !escape || ActionView::ViewHelpers.html_safe_value?(body)
            SafeString.new(ActionView::ViewHelpers.content_tag_html(name, body.to_s, opts))
          else
            SafeString.new(ActionView::ViewHelpers.content_tag(name, body, opts))
          end
        else
          opts = options.is_a?(Hash) ? options : {}
          if !escape || ActionView::ViewHelpers.html_safe_value?(content_or_options)
            SafeString.new(ActionView::ViewHelpers.content_tag_html(name, content_or_options.to_s, opts))
          else
            SafeString.new(ActionView::ViewHelpers.content_tag(name, content_or_options, opts))
          end
        end
      end

      def raw(value)
        ActionView::ViewHelpers.raw(value)
      end

      def h(value)
        ActionView::ViewHelpers.html_escape(value)
      end

      def render(options = nil, locals_arg = nil, **kwargs, &block)
        ActionView::ViewHelpers.render_view_dynamic(
          options,
          locals_arg,
          controller: @__rh_controller,
          context: self,
          **kwargs,
          &block
        )
      end

      def method_missing(name, *args, **kwargs, &block)
        if ActionView::ViewHelpers.respond_to?(name)
          ActionView::ViewHelpers.public_send(name, *args, **kwargs, &block)
        elsif defined?(RouteHelpers) && RouteHelpers.respond_to?(name)
          RouteHelpers.public_send(name, *args, **kwargs, &block)
        else
          super
        end
      end

      def respond_to_missing?(name, include_private = false)
        ActionView::ViewHelpers.respond_to?(name) ||
          (defined?(RouteHelpers) && RouteHelpers.respond_to?(name)) ||
          super
      end
    end

    # Build the ERB binding in a helper whose only local is `target` so
    # caller-provided `locals:` cannot shadow `compiled` or `target` inside
    # `render_erb_inline`.
    def self.erb_binding_for(target)
      target.instance_eval { binding }
    end

    def self.render_erb_inline(template, locals: {}, context: nil, controller: nil)
      require "erb"
      rewritten = rewrite_erb_capture_blocks(template)
      compiled = ERB.new(rewritten, trim_mode: "-", eoutvar: "@_rh_erbout").src
      target = context || InlineErbContext.new(controller)
      b = erb_binding_for(target)
      locals.each { |k, v| b.local_variable_set(k.to_sym, v) }
      b.local_variable_set(:_rh_erb_stack, [])
      had_prev = target.instance_variable_defined?(:@_rh_erbout)
      prev_buf = had_prev ? target.instance_variable_get(:@_rh_erbout) : nil
      result = begin
        eval(compiled, b, "(inline erb)")
      ensure
        if had_prev
          target.instance_variable_set(:@_rh_erbout, prev_buf)
        elsif target.instance_variable_defined?(:@_rh_erbout)
          target.remove_instance_variable(:@_rh_erbout)
        end
      end
      SafeString.new(result.to_s)
    end

    # Translate Rails-style `<%= helper ... do %>...<% end %>` into buffer
    # capture blocks and HTML-escape ordinary `<%= expr %>` interpolations
    # (preserving `<%== expr %>` raw output and `SafeString` values) so
    # stdlib `ERB` compiles inline view templates safely.
    def self.rewrite_erb_capture_blocks(src)
      tokens = src.scan(/<%==.*?%>|<%=.*?%>|<%.*?%>|[^<]+|</m)
      out = +""
      stack = []
      tokens.each do |tok|
        trim = tok.end_with?("-%>")
        close_tag = trim ? "-%>" : "%>"
        end_idx = trim ? -4 : -3
        if tok.start_with?("<%==") && tok.end_with?("%>")
          inner = tok[4..end_idx].strip
          out << "<%= (#{inner}).to_s #{close_tag}"
        elsif tok.start_with?("<%=") && tok.end_with?("%>")
          inner = tok[3..end_idx].strip
          if inner.match?(/\bdo(?:\s*\|[^|]*\|)?\z/)
            stack << :capture
            out << "<% @_rh_erbout << ActionView::ViewHelpers.erb_escape((#{inner} _rh_erb_stack.push(@_rh_erbout); @_rh_erbout = +\"\" #{close_tag}"
          else
            out << "<%= ActionView::ViewHelpers.erb_escape((#{inner})) #{close_tag}"
          end
        elsif tok.start_with?("<%") && tok.end_with?("%>") && !tok.start_with?("<%#")
          inner = tok[2..end_idx].strip
          if inner == "end" && !stack.empty?
            kind = stack.pop
            if kind == :capture
              out << "<% _rh_cap = @_rh_erbout; @_rh_erbout = _rh_erb_stack.pop; SafeString.new(_rh_cap); end)) #{close_tag}"
            else
              out << tok
            end
          else
            # Strip quoted literals and collapse optional loop `do`
            # (`for x in y do`, `while cond do`, `until cond do`) before
            # counting openers/closers so a single loop or self-contained
            # statement (`<% if true; n = 1; end %>`) is counted accurately.
            cleaned = inner.gsub(/"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/, "")
                           .gsub(/\b(?:for|while|until)\b[^\n;]*?\bdo\b/, "for")
            opens = cleaned.scan(/\b(?:do|if|unless|case|while|until|for|begin)\b/).length
            closes = cleaned.scan(/\bend\b/).length
            if opens > closes && inner.match?(/\bdo(?:\s*\|[^|]*\|)?\z|\A(?:if|unless|case|while|until|for|begin)\b/)
              (opens - closes).times { stack << :plain }
            end
            out << tok
          end
        else
          out << tok
        end
      end
      out
    end

    # Block-form `link_to(url, html_options = {}) { ... }` parity on CRuby:
    # when a block is passed, the first argument is the href and the second
    # is the html_options hash; the block's result becomes the link body.
    class << self
      alias_method :_rh_shared_link_to, :link_to
    end

    def self._resolve_polymorphic_route(parts)
      return nil unless defined?(RouteHelpers) && parts.is_a?(Array) && !parts.empty?
      names = []
      args = []
      last_idx = parts.length - 1
      parts.each_with_index do |part, idx|
        if part.is_a?(Symbol) || part.is_a?(String)
          s = part.to_s.sub(/\A\/+/, "")
          return nil if s.empty?
          names << s
        elsif part.is_a?(Class) && part.respond_to?(:model_name)
          rk = part.model_name.route_key.to_s
          return nil if rk.empty?
          names << rk
        elsif part.respond_to?(:model_name)
          persisted = part.respond_to?(:persisted?) ? !!part.persisted? : true
          if idx == last_idx && !persisted
            rk = part.model_name.route_key.to_s
            return nil if rk.empty?
            names << rk
          else
            sk = part.model_name.singular_route_key.to_s
            return nil if sk.empty?
            names << sk
            param = part.respond_to?(:to_param) ? part.to_param : (part.respond_to?(:id) ? part.id : nil)
            return nil if param.nil? || param.to_s.empty?
            args << param
          end
        else
          return nil
        end
      end
      helper = :"#{names.join('_')}_path"
      return nil unless RouteHelpers.respond_to?(helper)
      begin
        res = RouteHelpers.public_send(helper, *args).to_s
        res.empty? ? nil : res
      rescue ArgumentError
        nil
      end
    end

    def self.url_for(target)
      return "" if target.nil?
      return target if target.is_a?(String)
      return back_url if target == :back
      if target.respond_to?(:model_name) && target.respond_to?(:to_param) && defined?(RouteHelpers)
        key = target.model_name.singular_route_key
        helper = :"#{key}_path"
        return RouteHelpers.public_send(helper, target.to_param) if RouteHelpers.respond_to?(helper)
      end
      if target.is_a?(Array) && !target.empty? && defined?(RouteHelpers)
        parts = target.compact
        if parts.length == 1
          return url_for(parts[0])
        elsif (resolved = _resolve_polymorphic_route(parts))
          return resolved
        end
      end
      # Not `to_s`: a Hash held in a variable would answer its own text as the link.
      raise NotImplementedError, "url_for with a Hash the compiler did not see is not carried" if target.is_a?(Hash)
      target.to_s
    end

    def self.link_to(text_or_href = nil, href_or_opts = nil, opts = EMPTY_HTML_OPTS, **kwargs, &block)
      if block_given?
        href = url_for(text_or_href).to_s
        given = href_or_opts.is_a?(Hash) ? href_or_opts : {}
        given = given.merge(kwargs) unless kwargs.empty?
        out = +"<a"
        out << render_attrs(given) unless given.empty?
        unless given.key?(:href) || given.key?("href")
          out << " href=\"" << attr_escape(href) << "\""
        end
        out << ">" << html_escape(yield.to_s) << "</a>"
        return SafeString.new(out)
      end
      if href_or_opts.nil? && !text_or_href.nil?
        href_val = url_for(text_or_href).to_s
        text_val = href_val
      else
        text_val = text_or_href
        href_val = url_for(href_or_opts).to_s
      end
      given = opts.is_a?(Hash) ? opts : opts.to_h
      given = given.merge(kwargs) unless kwargs.empty?
      if given.empty?
        return "<a href=\"#{html_escape(href_val)}\">#{html_escape(text_val)}</a>"
      end
      out = +"<a"
      out << render_attrs(given)
      unless given.key?(:href) || given.key?("href")
        out << " href=\"" << html_escape(href_val) << "\""
      end
      out << ">" << html_escape(text_val) << "</a>"
      out
    end

    def self.link_to_raw(text, href, opts = EMPTY_HTML_OPTS, **kwargs)
      href_val = url_for(href).to_s
      given = opts.is_a?(Hash) ? opts : opts.to_h
      given = given.merge(kwargs) unless kwargs.empty?
      out = +"<a"
      out << render_attrs(given) unless given.empty?
      unless given.key?(:href) || given.key?("href")
        out << " href=\"" << html_escape(href_val) << "\""
      end
      out << ">" << text.to_s << "</a>"
      out
    end

    def self.button_to_raw(text, href, opts = EMPTY_HTML_OPTS, **kwargs)
      merged = opts.is_a?(Hash) ? opts.dup : opts.to_h.dup
      merged.merge!(kwargs) unless kwargs.empty?
      href_val = url_for(href).to_s
      method = merged.delete(:method)
      form_class = merged.delete(:form_class)
      params_opt = merged.delete(:params)
      form_opts = merged.delete(:form)
      form_opts = form_opts.is_a?(Hash) ? form_opts.dup : {}
      form_class_val = form_opts.delete(:class) || form_opts.delete("class") || form_class || "button_to"
      method_text = method.nil? ? "post" : method.to_s
      form_method = method_text == "get" ? "get" : "post"
      form_extra = form_opts.empty? ? "" : render_attrs(form_opts)
      button_attrs = render_attrs({ type: "submit" }.merge(merged))
      auth_token_input = form_method == "get" ? "" : csrf_token_hidden_input_for(href_val, method_text)
      params_inputs = params_opt.nil? ? "" : button_to_params(params_opt)
      %(<form class="#{html_escape(form_class_val.to_s)}" method="#{form_method}" action="#{html_escape(href_val)}"#{form_extra}>#{method_override_input(method_text)}<button#{button_attrs}>#{text}</button>#{auth_token_input}#{params_inputs}</form>)
    end

    def self.button_to_params(params)
      return "" unless params.is_a?(Hash)
      entries = []
      _collect_button_to_params(nil, params, entries)
      entries.sort.map { |entry| entry.split("\u0000", 3).last.to_s }.join
    end

    def self._collect_button_to_params(prefix, value, entries)
      if value.is_a?(Hash)
        value.each do |k, v|
          next_name = prefix.nil? ? k.to_s : "#{prefix}[#{k}]"
          _collect_button_to_params(next_name, v, entries)
        end
      elsif value.is_a?(Array)
        arr_name = "#{prefix}[]"
        value.each { |el| _collect_button_to_params(arr_name, el, entries) }
      else
        entries << button_to_param_entry(prefix.to_s, entries.length, value)
      end
    end
    # CRuby capture buffer stack so `concat(...)` called inside `capture`
    # (including ViewComponent blocks lowered to `ActionView::ViewHelpers.concat`)
    # appends to the active capture buffer while outside-capture calls keep
    # raising the shared runtime's error.
    def self._rh_with_capture_buffer(buf)
      stack = (Thread.current[:__rh_capture_buffers] ||= [])
      stack.push(buf)
      begin
        yield
      ensure
        stack.pop
      end
    end

    module ViewHelpersCaptureBuffer
      def capture(&block)
        stack = Thread.current[:__rh_capture_buffers]
        return super if stack.nil? || stack.empty?
        # Push a nil boundary so `concat` inside shared `ViewHelpers.capture`
        # does not leak into an enclosing `ActionView::Base#capture` /
        # `ViewComponent#capture` buffer while preserving shared `capture`
        # return semantics.
        stack.push(nil)
        begin
          super
        ensure
          stack.pop
        end
      end

      def concat(value)
        stack = Thread.current[:__rh_capture_buffers]
        buf = stack && stack.last
        if buf
          buf << value
          buf
        else
          super
        end
      end
    end
    ActionView::ViewHelpers.singleton_class.prepend(ViewHelpersCaptureBuffer) if defined?(ActionView::ViewHelpers)
  end

  # Mixed into every `Views::*` module on CRuby so runtime `render(...)`
  # calls inside lowered templates dispatch to `ActionView::ViewHelpers.render_view_dynamic`.
  module ViewDynamicRender
    def render(options = nil, locals_arg = nil, **kwargs, &block)
      caller_dir = if name && name.start_with?("Views::")
        name.delete_prefix("Views::").split("::").map { |seg|
          seg.gsub(/([A-Z]+)([A-Z][a-z])/, '\1_\2').gsub(/([a-z\d])([A-Z])/, '\1_\2').downcase
        }.join("/")
      end
      ActionView::ViewHelpers.render_view_dynamic(options, locals_arg, caller_dir: caller_dir, **kwargs, &block)
    end

    def self.install_on(mod)
      return unless mod.is_a?(Module)
      mod.constants(false).each do |const_name|
        child = mod.const_get(const_name, false)
        next unless child.is_a?(Module) && !child.is_a?(Class)
        child.extend(self) unless child.is_a?(self)
        install_on(child)
      end
    end
  end

  # Rails' `tag.<element>(content, **attrs) { ... }` builder for zero-arg `tag`
  # calls in CRuby helpers and `ActionView::TestCase`.
  class TagBuilder
    VOID_ELEMENTS = %w[area base br col embed hr img input link meta param source track wbr].freeze

    def attributes(attrs = nil)
      return SafeString.new("") unless attrs.is_a?(Hash) && !attrs.empty?
      SafeString.new(ActionView::ViewHelpers.render_attrs(attrs).lstrip)
    end

    def method_missing(name, content = nil, **attrs, &block)
      tag_name = ActionView::ViewHelpers.content_tag_name(name.to_s)
      attr_html = attrs.empty? ? "" : ActionView::ViewHelpers.render_attrs(attrs)
      if block
        inner = block.call
        body = ActionView::ViewHelpers.html_safe_value?(inner) ? inner.to_s : ActionView::ViewHelpers.html_escape(inner.to_s)
        SafeString.new("<#{tag_name}#{attr_html}>#{ActionView::ViewHelpers.content_tag_pre(tag_name)}#{body}</#{tag_name}>")
      elsif content.nil? && VOID_ELEMENTS.include?(tag_name)
        SafeString.new("<#{tag_name}#{attr_html}>")
      else
        body = content.nil? ? "" : (ActionView::ViewHelpers.html_safe_value?(content) ? content.to_s : ActionView::ViewHelpers.html_escape(content.to_s))
        SafeString.new("<#{tag_name}#{attr_html}>#{ActionView::ViewHelpers.content_tag_pre(tag_name)}#{body}</#{tag_name}>")
      end
    end

    def respond_to_missing?(_name, _include_private = false)
      true
    end
  end

  if defined?(ActionView::ViewHelpers) && ActionView::ViewHelpers.respond_to?(:tag)
    module ViewHelpersZeroArgTag
      def tag(*args, **kwargs, &block)
        return ActionView::TagBuilder.new if args.empty? && kwargs.empty? && block.nil?
        kwargs.empty? ? super(*args, &block) : super(*args, **kwargs, &block)
      end
    end
    ActionView::ViewHelpers.singleton_class.prepend(ViewHelpersZeroArgTag)
  end
end

module ActiveSupport
  if const_defined?(:TimeZone)
    module TimeZoneLocalNameTag
      def local(*args)
        out = super
        if out.is_a?(Time) && @name && @name != "UTC" && ActiveSupport.const_defined?(:RH_TIME_ZONES)
          retained = ActiveSupport.respond_to?(:retain_time_zone_name) ? ActiveSupport.retain_time_zone_name(@name) : @name
          ActiveSupport.respond_to?(:_rh_tag_time_zone) ? ActiveSupport._rh_tag_time_zone(out, retained) : (ActiveSupport::RH_TIME_ZONES[out] = retained)
        end
        out
      end
    end

    class TimeZone
      # Rails' `ActiveSupport::TimeZone#local(year, month = 1, day = 1, hour = 0, min = 0, sec = 0, usec = 0)`:
      # resolves a civil wall-clock tuple in this zone and records the zone in
      # `ActiveSupport::RH_TIME_ZONES` so `t.time_zone` round-trips without
      # mutating `Time` ivars (`FL_EXIVAR`).
      def local(year, month = 1, day = 1, hour = 0, min = 0, sec = 0, usec = 0)
        whole_sec = sec.to_i
        nsec = (((sec - whole_sec) * 1_000_000_000) + (usec.to_f * 1_000)).round
        out = ActiveSupport.use_zone(@name) do
          ActiveSupport.local_time(year, month, day, hour, min, whole_sec, nsec)
        end
        if out.is_a?(Time) && @name && @name != "UTC" && ActiveSupport.const_defined?(:RH_TIME_ZONES)
          retained = ActiveSupport.respond_to?(:retain_time_zone_name) ? ActiveSupport.retain_time_zone_name(@name) : @name
          ActiveSupport.respond_to?(:_rh_tag_time_zone) ? ActiveSupport._rh_tag_time_zone(out, retained) : (ActiveSupport::RH_TIME_ZONES[out] = retained)
        end
        out
      end unless method_defined?(:local)
    end

    TimeZone.prepend(TimeZoneLocalNameTag)
  end

  if const_defined?(:Inflector) && Inflector.respond_to?(:transliterate)
    module Inflector
      class << self
        alias_method :_rh_shared_transliterate, :transliterate

        # Normalize NFD combining marks (e.g. "c\u0327") to NFC ("ç") before
        # ASCII transliteration so decomposed diacritics map cleanly instead of
        # leaving "?" placeholders.
        def transliterate(string, replacement = "?")
          normalized = string.to_s
          normalized = normalized.unicode_normalize(:nfc) if normalized.encoding == Encoding::UTF_8 && normalized.valid_encoding?
          _rh_shared_transliterate(normalized, replacement)
        end
      end
    end
  end
end

module ActionView
  # Dynamic helper fallback for `Views::*` modules on CRuby when a template
  # calls `send(helper_name, ...)` (e.g. `send(:check_box_tag, ...)` or
  # `send(:radio_button_tag, ...)`). Consults the app-helper proxy first so app
  # overrides take precedence over framework helpers, matching static dispatch.
  module ViewDynamicDispatch
    def method_missing(name, *args, **kwargs, &block)
      if defined?(ActionController::Base) && ActionController::Base.respond_to?(:rh_app_helpers_proxy)
        proxy = ActionController::Base.rh_app_helpers_proxy
        return proxy.public_send(name, *args, **kwargs, &block) if proxy.respond_to?(name)
      end
      if ActionView::ViewHelpers.respond_to?(name)
        return ActionView::ViewHelpers.public_send(name, *args, **kwargs, &block)
      end
      super
    end

    def respond_to_missing?(name, include_private = false)
      (defined?(ActionController::Base) && ActionController::Base.respond_to?(:rh_app_helpers_proxy) && ActionController::Base.rh_app_helpers_proxy.respond_to?(name)) ||
        ActionView::ViewHelpers.respond_to?(name) ||
        super
    end

    def self.install_on(mod)
      return unless mod.is_a?(Module)
      mod.constants(false).each do |const_name|
        child = mod.const_get(const_name, false)
        next unless child.is_a?(Module) && !child.is_a?(Class)
        child.extend(self) unless child.is_a?(self)
        install_on(child)
      end
    end
  end
end

# Rails' `ApplicationController.helpers` class-level proxy: exposes registered
# `app/helpers/*` (and included lib helper owner) module functions according to
# the compiler's `helper_method_index`, falling back to `ActionView::ViewHelpers`
# and `RouteHelpers` for callers that hold a reference
# (`helpers = ApplicationController.helpers; helpers.foo(...)`).
# `ActionController::Base.helpers` itself returns `ActionView::ViewHelpers`,
# matching Rails where app helpers are mounted on `ApplicationController`.
module ActionView
  module ViewHelpers
    def self.current_page?(options = nil, check_parameters: false, method: nil)
      req = defined?(ActionController::Current) ? ActionController::Current.request : nil
      return false if req.nil?
      target = if options.is_a?(String)
        options
      elsif !options.nil? && !options.is_a?(Hash) && respond_to?(:url_for)
        url_for(options).to_s
      elsif options.is_a?(Hash)
        return false
      elsif options.respond_to?(:to_s)
        options.to_s
      else
        ""
      end
      return false if target.empty?
      req_method = req.respond_to?(:request_method) ? req.request_method.to_s : "GET"
      if method
        return false unless req_method.casecmp?(method.to_s)
        req_method = "GET"
      end
      req_path = req.respond_to?(:path) ? req.path.to_s : "/"
      req_fullpath = req.respond_to?(:fullpath) ? req.fullpath.to_s : req_path
      req_origin = if req.respond_to?(:base_url)
        req.base_url.to_s
      elsif req.respond_to?(:protocol) && req.respond_to?(:host_with_port)
        "#{req.protocol}#{req.host_with_port}"
      else
        "http://www.example.com"
      end
      compared_path = check_parameters ? req_fullpath : req_path
      current_page_match?(req_method, compared_path, req_fullpath, req_origin, target)
    end

    def self.t(key, **options)
      translate(key, **options)
    end

    def self.translate(key, **options)
      unless defined?(::I18n) && ::I18n.respond_to?(:translate_runtime)
        i18n_path = File.expand_path("i18n_locale.rb", __dir__)
        require i18n_path if File.file?(i18n_path)
      end
      raises = if options.key?(:raise)
        !!options[:raise]
      elsif defined?(::I18n) && ::I18n.respond_to?(:app_missing_raises?)
        !!::I18n.app_missing_raises?
      else
        false
      end
      if defined?(::I18n) && ::I18n.respond_to?(:translate_runtime)
        ::I18n.translate_runtime(key, options, "", true, raises)
      elsif defined?(::I18n) && ::I18n.respond_to?(:t)
        ::I18n.t(key, **options)
      else
        key.to_s
      end
    end

    def self._form_model_leaf(model)
      model.is_a?(Array) ? model.compact.last : model
    end

    def self._form_model_url(model, format = nil)
      return "" if model.nil?
      parts = model.is_a?(Array) ? model.compact : [model]
      return "" if parts.empty?
      fmt = format.to_s
      if defined?(RouteHelpers)
        resolved = _resolve_polymorphic_route(parts)
        if resolved && !resolved.empty?
          return fmt.empty? ? resolved : "#{resolved}.#{escape_segment(fmt)}"
        end
      end
      segs = []
      parts.each do |part|
        if part.is_a?(Symbol) || part.is_a?(String)
          s = part.to_s.sub(/\A\/+/, "")
          segs << s unless s.empty?
        elsif part.is_a?(Class) && part.respond_to?(:model_name)
          segs << part.model_name.route_key.to_s
        elsif part.respond_to?(:model_name)
          rk = part.model_name.route_key.to_s
          segs << rk unless rk.empty?
          if part.respond_to?(:persisted?) && part.persisted?
            param = part.respond_to?(:to_param) ? part.to_param : (part.respond_to?(:id) ? part.id : nil)
            segs << escape_segment(param.to_s) unless param.nil? || param.to_s.empty?
          end
        end
      end
      return "" if segs.empty?
      path = "/#{segs.join('/')}"
      path = "#{path}.#{escape_segment(fmt)}" unless fmt.empty?
      path
    end

    # Runtime `<form ...>` opener + method override + CSRF hidden input for
    # dynamic `form_with(**opts) do ... end` calls whose options Hash is only
    # known at runtime.
    def self.form_with_open_tag(opts, default_multipart = false)
      opts = opts.is_a?(Hash) ? opts : {}
      model = opts.key?(:model) ? opts[:model] : opts["model"]
      leaf = _form_model_leaf(model)
      persisted = !leaf.nil? && !leaf.is_a?(Class) && !leaf.is_a?(Symbol) && !leaf.is_a?(String) &&
                  leaf.respond_to?(:persisted?) && !!leaf.persisted?
      has_url = opts.key?(:url) || opts.key?("url")
      raw_url = opts.key?(:url) ? opts[:url] : opts["url"]
      raw_format = opts.key?(:format) ? opts[:format] : opts["format"]
      action = if has_url && !raw_url.nil?
        if !raw_url.is_a?(String) && !raw_url.is_a?(Symbol) &&
            (raw_url.is_a?(Array) || raw_url.respond_to?(:to_param) || raw_url.respond_to?(:model_name))
          _form_model_url(raw_url, raw_format)
        else
          raw_url.to_s
        end
      elsif !model.nil?
        _form_model_url(model, raw_format)
      else
        ""
      end
      raw_method = opts.key?(:method) ? opts[:method] : opts["method"]
      verb = if raw_method.nil? || raw_method.to_s.empty?
        persisted ? "patch" : "post"
      else
        raw_method.to_s.downcase
      end
      form_method = verb == "get" ? "get" : "post"
      html_opts = {}
      opts.each do |k, v|
        ks = k.to_s
        next if %w[model scope url format local remote method authenticity_token enforce_utf8 skip_enforcing_utf8 builder namespace html multipart].include?(ks)
        html_opts[k.to_sym] = v
      end
      nested_html = opts[:html] || opts["html"]
      nested_token_present = false
      nested_token = nil
      if nested_html.is_a?(Hash)
        nested_html.each do |k, v|
          if k.to_s == "authenticity_token"
            nested_token_present = true
            nested_token = v
            next
          end
          html_opts[k.to_sym] = v
        end
      end
      explicit_mp = if nested_html.is_a?(Hash) && (nested_html.key?(:multipart) || nested_html.key?("multipart"))
        nested_html.key?(:multipart) ? nested_html[:multipart] : nested_html["multipart"]
      elsif opts.key?(:multipart) || opts.key?("multipart")
        opts.key?(:multipart) ? opts[:multipart] : opts["multipart"]
      end
      # Not the option alone: Rails turns a form with a file field multipart even beside `multipart: false`.
      if explicit_mp || default_multipart
        html_opts[:enctype] ||= "multipart/form-data"
      end
      html_opts[:action] = action
      html_opts[:"accept-charset"] = "UTF-8"
      html_opts[:method] = form_method
      out = +"<form#{render_attrs(html_opts)}>"
      if verb != "get"
        out << method_override_input(verb).to_s
        token_opt = if nested_token_present
          nested_token
        elsif opts.key?(:authenticity_token)
          opts[:authenticity_token]
        elsif opts.key?("authenticity_token")
          opts["authenticity_token"]
        else
          true
        end
        if token_opt.nil? || token_opt == true
          out << csrf_token_hidden_input_for(action, verb).to_s
        elsif token_opt != false
          out << csrf_token_hidden_input_with(token_opt).to_s
        end
      end
      out
    end

    def self.form_with_builder(opts)
      opts = opts.is_a?(Hash) ? opts : {}
      model = _form_model_leaf(opts.key?(:model) ? opts[:model] : opts["model"])
      scope = opts[:scope] || opts["scope"]
      object_name = if !scope.nil? && !scope.to_s.empty?
        scope.to_s
      elsif model && model.respond_to?(:model_name)
        model.model_name.param_key.to_s
      else
        ""
      end
      ActionView::Helpers::FormBuilder.new(object_name, model, ActionView::Base.new, opts.merge(allow_method_names_outside_object: true))
    end

    # Rails' own reader, where the shared body raises for a form it does not read.
    def self.temporal_bound_text(_kind, value)
      DateTime.parse(value).strftime("%Y-%m-%d %H:%M:%S.%L")
    rescue StandardError
      ""
    end

    # Not every `_tag` helper: one listed here escapes each of its own arguments (`MARKUP_OUTSIDE_A_VIEW` in the emitter too).
    MARKUP_OUTSIDE_A_VIEW = %i[
      audio_tag auto_discovery_link_tag button_to check_box_tag color_field_tag content_tag csp_meta_tag
      date_field_tag datetime_local_field_tag email_field_tag favicon_link_tag field_set_tag file_field_tag form_tag
      hidden_field_tag image_tag javascript_include_tag javascript_tag label_tag link_to link_to_if link_to_unless
      mail_to month_field_tag number_field_tag password_field_tag radio_button_tag range_field_tag search_field_tag
      select_tag stylesheet_link_tag submit_tag telephone_field_tag text_area_tag text_field_tag time_field_tag
      url_field_tag video_tag week_field_tag
    ].freeze

    BLOCK_IS_THE_CONTENT = %i[button_to content_tag label_tag link_to_if link_to_unless mail_to].freeze

    # Not the helpers' own block: a template's is captured as it is lowered, so these take none.
    def self._around_a_block(name, args, kwargs, inside)
      if name == :link_to_if || name == :link_to_unless
        linked = name == :link_to_if ? args[0] : !args[0]
        return linked ? link_to(*args.drop(1), **kwargs) : inside.call(args[1])
      end
      opts = (args.find { |arg| arg.is_a?(Hash) } || {}).merge(kwargs)
      case name
      when :content_tag then content_tag_html(args[0], inside.call, opts)
      when :label_tag
        target = args[0].to_s.delete("]").gsub(/[^-a-zA-Z0-9:.]/, "_")
        content_tag_html(:label, inside.call, target.empty? ? opts : { for: target }.merge(opts))
      when :button_to then button_to_html(url_for(args[0]), inside.call, opts)
      else mail_to(args[0], inside.call, opts)
      end
    end

    # Not marked in the helpers themselves: a lowered view knows their markup is safe and appends the plain String.
    def self.answer_outside_a_view(name, args, kwargs = {}, &block)
      return truncate_text(*args, **kwargs, &block) if name == :truncate
      return simple_format_text(*args, **kwargs) if name == :simple_format
      marked = MARKUP_OUTSIDE_A_VIEW.include?(name)
      # Not the block's own value, which a lowered view has escaped by here: Rails' `capture` escapes it.
      inside = marked && block ? proc { |*yielded| (value = block.call(*yielded)).is_a?(String) ? SafeString.new(html_escape(value)) : "" } : block
      if inside && BLOCK_IS_THE_CONTENT.include?(name)
        value = _around_a_block(name, args, kwargs, inside)
      else
        value = kwargs.empty? ? public_send(name, *args, &inside) : public_send(name, *args, **kwargs, &inside)
      end
      marked && value.instance_of?(String) ? SafeString.new(value) : value
    end
  end
end

module ActionController
  class HelperProxy
    def initialize(modules, method_owners = {})
      @modules = modules
      @method_owners = method_owners
    end

    def _find_registered_owner(name)
      owner = @method_owners[name.to_s]
      return owner if owner && owner.respond_to?(name)
      @modules.find { |mod| mod.respond_to?(name) }
    end

    def t(*args, **kwargs, &block)
      if (owner = _find_registered_owner(:t))
        return kwargs.empty? ? owner.public_send(:t, *args, &block) : owner.public_send(:t, *args, **kwargs, &block)
      end
      ActionView::ViewHelpers.translate(*args, **kwargs)
    end

    def translate(*args, **kwargs, &block)
      if (owner = _find_registered_owner(:translate))
        return kwargs.empty? ? owner.public_send(:translate, *args, &block) : owner.public_send(:translate, *args, **kwargs, &block)
      end
      ActionView::ViewHelpers.translate(*args, **kwargs)
    end

    def l(*args, **kwargs, &block)
      if (owner = _find_registered_owner(:l))
        return kwargs.empty? ? owner.public_send(:l, *args, &block) : owner.public_send(:l, *args, **kwargs, &block)
      end
      ActionView::ViewHelpers.localize(*args, **kwargs)
    end

    def localize(*args, **kwargs, &block)
      if (owner = _find_registered_owner(:localize))
        return kwargs.empty? ? owner.public_send(:localize, *args, &block) : owner.public_send(:localize, *args, **kwargs, &block)
      end
      ActionView::ViewHelpers.localize(*args, **kwargs)
    end

    def method_missing(name, *args, **kwargs, &block)
      owner = @method_owners[name.to_s]
      if owner && owner.respond_to?(name)
        return owner.public_send(name, *args, **kwargs, &block)
      end
      @modules.each do |mod|
        return mod.public_send(name, *args, **kwargs, &block) if mod.respond_to?(name)
      end
      if ActionView::ViewHelpers.respond_to?(name)
        return ActionView::ViewHelpers.answer_outside_a_view(name, args, kwargs, &block)
      end
      if defined?(RouteHelpers) && RouteHelpers.respond_to?(name)
        return RouteHelpers.public_send(name, *args, **kwargs, &block)
      end
      super
    end

    def respond_to_missing?(name, include_private = false)
      owner = @method_owners[name.to_s]
      (owner && owner.respond_to?(name)) ||
        @modules.any? { |mod| mod.respond_to?(name) } ||
        ActionView::ViewHelpers.respond_to?(name) ||
        (defined?(RouteHelpers) && RouteHelpers.respond_to?(name)) ||
        super
    end
  end

  class Base
    def self.rh_helper_modules
      @rh_helper_modules ||= []
    end

    def self.rh_helper_method_owners
      @rh_helper_method_owners ||= {}
    end

    def self.rh_controller_helper_methods
      @rh_controller_helper_methods ||= {}
    end

    def self.register_helpers(*mods, method_owners: nil, controller_methods: nil)
      list = ActionController::Base.rh_helper_modules
      mods.each { |m| list << m if m && !list.include?(m) }
      if method_owners.is_a?(Hash)
        owners = ActionController::Base.rh_helper_method_owners
        method_owners.each { |k, v| owners[k.to_s] = v if v }
      end
      if controller_methods.is_a?(Hash)
        cm = ActionController::Base.rh_controller_helper_methods
        controller_methods.each do |m, declarers|
          next unless m
          key = m.to_s
          list = declarers.is_a?(Array) ? declarers.compact : []
          existing = cm[key]
          if existing.is_a?(Array)
            list.each { |d| existing << d unless existing.include?(d) }
          else
            cm[key] = list.empty? ? true : list
          end
        end
      elsif controller_methods.is_a?(Array)
        cm = ActionController::Base.rh_controller_helper_methods
        controller_methods.each { |m| cm[m.to_s] = true if m }
      end
      ActionController::Base.instance_variable_set(:@rh_helpers_proxy, nil)
    end

    def view_context
      vc = ActionView::Base.new
      vc.controller = self if vc.respond_to?(:controller=)
      vc
    end

    def self.rh_app_helpers_proxy
      proxy = ActionController::Base.instance_variable_get(:@rh_helpers_proxy)
      if proxy.nil?
        proxy = HelperProxy.new(
          ActionController::Base.rh_helper_modules,
          ActionController::Base.rh_helper_method_owners
        )
        ActionController::Base.instance_variable_set(:@rh_helpers_proxy, proxy)
      end
      proxy
    end

    def self.helpers
      return ActionView::ViewHelpers if equal?(ActionController::Base)
      ActionController::Base.rh_app_helpers_proxy
    end
  end
end

module ActionView
  module ViewHelpers
    # `BasicObject`, or `xml.id` and `xml.display` would answer as an Object's own.
    class AtomXml < BasicObject
      def initialize(buffer)
        @buffer = buffer
        @level = 0
      end

      def instruct!(target = :xml, attrs = nil)
        attrs ||= { version: "1.0", encoding: "UTF-8" } if target.to_s == "xml"
        @buffer << "<?#{target}#{_attributes(attrs || {})}?>\n"
      end

      def tag!(name, *args, **attrs, &block)
        text = nil
        name = "#{name}:#{args.shift}" if ::Symbol === args.first
        args.each { |arg| ::Hash === arg ? attrs = arg.merge(attrs) : text = "#{text}#{arg}" unless arg.nil? }
        pad = "  " * @level
        if block
          @buffer << "#{pad}<#{name}#{_attributes(attrs)}>\n"
          @level += 1
          begin
            block.call(self)
          ensure
            @level -= 1
          end
          @buffer << "#{pad}</#{name}>\n"
        elsif text.nil?
          @buffer << "#{pad}<#{name}#{_attributes(attrs)}/>\n"
        else
          @buffer << "#{pad}<#{name}#{_attributes(attrs)}>#{::ActionView::ViewHelpers.builder_text(text)}</#{name}>\n"
        end
      end

      def <<(markup)
        @buffer << markup.to_s
        self
      end

      def text!(text)
        @buffer << ::ActionView::ViewHelpers.builder_text(text.to_s)
        self
      end

      def method_missing(name, *args, **attrs, &block)
        tag!(name, *args, **attrs, &block)
      end

      def respond_to_missing?(_name, _include_private = false) = true

      private

      def _attributes(attrs)
        attrs.map { |name, value| " #{name}=\"#{::ActionView::ViewHelpers.builder_attr(value.to_s)}\"" }.join
      end
    end

    class AtomBuilder < BasicObject
      XHTML_TAG_NAMES = %w[content rights title subtitle summary].freeze

      def initialize(xml)
        @xml = xml
      end

      def tag!(name, *args, **attrs, &block)
        @xml.tag!(name, *args, **attrs, &block)
      end

      def method_missing(name, *args, **attrs, &block)
        type = attrs[:type] || (::Hash === args.last ? args.last[:type] : nil)
        if block && XHTML_TAG_NAMES.include?(name.to_s) && type.to_s == "xhtml"
          @xml.tag!(name, *args, **attrs) { @xml.div(xmlns: "http://www.w3.org/1999/xhtml") { |xhtml| block.call(xhtml) } }
        else
          @xml.tag!(name, *args, **attrs, &block)
        end
      end

      def respond_to_missing?(_name, _include_private = false) = true
    end

    class AtomFeedBuilder < AtomBuilder
      def initialize(xml, request, schema_date)
        super(xml)
        @request = request
        @schema_date = schema_date
      end

      def updated(time = nil)
        @xml.updated((time || ::Time.now.utc).xmlschema)
      end

      def entry(record, options = {})
        @xml.entry do
          @xml.id(options[:id] || "tag:#{@request.host},#{@schema_date}:#{record.class}/#{record.id}")
          published = options[:published] || (record.respond_to?(:created_at) ? record.created_at : nil)
          @xml.published(published.xmlschema) if published
          updated = options[:updated] || (record.respond_to?(:updated_at) ? record.updated_at : nil)
          @xml.updated(updated.xmlschema) if updated
          url = options.fetch(:url) { "#{@request.protocol}#{@request.host_with_port}#{::ActionView::ViewHelpers.url_for(record)}" }
          @xml.link(rel: "alternate", type: options.fetch(:type, "text/html"), href: url) if url
          yield AtomBuilder.new(@xml)
        end
      end
    end

    def self.atom_feed(options = {}, **kwargs)
      options = options.merge(kwargs)
      request = ActionController::Current.request || ActionDispatch::Request.new({})
      schema_date = options[:schema_date] || "2005"
      schema_date = schema_date.strftime("%Y-%m-%d") if schema_date.respond_to?(:strftime)
      buffer = +""
      xml = AtomXml.new(buffer)
      xml.instruct!
      (options[:instruct] || {}).each do |target, attrs|
        (attrs.respond_to?(:keys) ? [attrs] : attrs).each { |group| xml.instruct!(target, group) }
      end
      feed_attributes = { "xml:lang" => options[:language] || "en-US", "xmlns" => "http://www.w3.org/2005/Atom" }
      feed_attributes.merge!(options).select! { |name, _| name.start_with?("xml") }
      xml.feed(feed_attributes) do
        xml.id(options[:id] || "tag:#{request.host},#{schema_date}:#{request.fullpath.split(".")[0]}")
        xml.link(rel: "alternate", type: "text/html", href: options[:root_url] || "#{request.protocol}#{request.host_with_port}")
        xml.link(rel: "self", type: "application/atom+xml", href: options[:url] || request.url)
        yield AtomFeedBuilder.new(xml, request, schema_date) if block_given?
      end
      buffer.html_safe
    end
  end
end

module I18n
  def self.localize(object, format: :default, locale: nil)
    ActionView::ViewHelpers.localize(object, format: format, locale: locale)
  end unless respond_to?(:localize)

  def self.l(object, format: :default, locale: nil)
    ActionView::ViewHelpers.localize(object, format: format, locale: locale)
  end unless respond_to?(:l)
end

if defined?(ActionView::Base)
  module ActionView
    class Base
      def self.annotate_rendered_view_with_filenames
        @annotate_rendered_view_with_filenames || false
      end

      def self.annotate_rendered_view_with_filenames=(val)
        @annotate_rendered_view_with_filenames = !!val
      end

      attr_writer :controller

      def controller
        @controller
      end

      def request
        @controller ? @controller.request : nil
      end

      def params
        @controller ? @controller.params : nil
      end

      def session
        @controller ? @controller.session : nil
      end

      def flash
        @controller ? @controller.flash : nil
      end

      def cookies
        @controller ? @controller.cookies : nil
      end

      def headers
        @controller ? @controller.headers : nil
      end

      def controller_name
        @controller ? @controller.controller_name : nil
      end

      def controller_path
        @controller ? @controller.controller_path : nil
      end

      def action_name
        @controller ? @controller.action_name : nil
      end

      def output_buffer
        @output_buffer ||= ActionView::OutputBuffer.new
      end

      def output_buffer=(buf)
        @output_buffer = buf
      end

      def render(options = nil, locals_arg = nil, **kwargs, &block)
        ActionView::ViewHelpers.render_view_dynamic(options, locals_arg, controller: @controller, context: self, **kwargs, &block)
      end

      def capture(*args, &block)
        return "" unless block_given?
        prev_buf = @output_buffer
        buf = ActionView::OutputBuffer.new
        @output_buffer = buf
        value = nil
        begin
          value = ActionView::ViewHelpers._rh_with_capture_buffer(buf) { yield(*args) }
        ensure
          @output_buffer = prev_buf
        end
        written = buf.to_s
        if !written.empty?
          SafeString.new(written)
        elsif value.is_a?(String)
          if value.respond_to?(:html_safe?) && value.html_safe?
            value.is_a?(SafeString) ? value : SafeString.new(value.to_s)
          else
            SafeString.new(ActionView::ViewHelpers.html_escape(value))
          end
        else
          SafeString.new("")
        end
      end

      def t(*args, **kwargs, &block)
        _rh_dispatch_view_helper(:t, args, kwargs, block) do
          ActionView::ViewHelpers.translate(*args, **kwargs)
        end
      end

      def translate(*args, **kwargs, &block)
        _rh_dispatch_view_helper(:translate, args, kwargs, block) do
          ActionView::ViewHelpers.translate(*args, **kwargs)
        end
      end

      def l(*args, **kwargs, &block)
        _rh_dispatch_view_helper(:l, args, kwargs, block) do
          ActionView::ViewHelpers.localize(*args, **kwargs)
        end
      end

      def localize(*args, **kwargs, &block)
        _rh_dispatch_view_helper(:localize, args, kwargs, block) do
          ActionView::ViewHelpers.localize(*args, **kwargs)
        end
      end

      def method_missing(name, *args, **kwargs, &block)
        _rh_dispatch_view_helper(name, args, kwargs, block) { super }
      end

      def respond_to_missing?(name, include_private = false)
        key = name.to_s
        return true if _rh_controller_helper_allowed?(name)
        owner = ActionController::Base.rh_helper_method_owners[key]
        return true if owner && owner.respond_to?(name)
        return true if _rh_helper_module_for(name)
        return true if @controller && !ActionController::Base.rh_controller_helper_methods.key?(key) && @controller.respond_to?(name)
        return true if ActionView::ViewHelpers.respond_to?(name)
        _rh_ensure_route_helpers
        return true if defined?(RouteHelpers) && RouteHelpers.respond_to?(name)
        super
      end

      def _rh_helper_module_for(name)
        prev = Thread.current[:__rh_scanning_helper_modules]
        Thread.current[:__rh_scanning_helper_modules] = true
        begin
          ActionController::Base.rh_helper_modules.find { |mod| mod.respond_to?(name) }
        ensure
          Thread.current[:__rh_scanning_helper_modules] = prev
        end
      end

      def _rh_controller_helper_allowed?(name)
        return false unless @controller && @controller.respond_to?(name, true)
        declarers = ActionController::Base.rh_controller_helper_methods[name.to_s]
        return false unless declarers
        return true if declarers == true
        declarers.any? do |entry|
          if entry.is_a?(String)
            @controller.class.ancestors.any? { |a| a.name == entry }
          elsif entry.is_a?(Module)
            @controller.is_a?(entry)
          else
            false
          end
        end
      end

      def _rh_ensure_route_helpers
        return if ActionView::Base.instance_variable_get(:@_rh_route_helpers_loaded)
        ActionView::Base.instance_variable_set(:@_rh_route_helpers_loaded, true)
        return unless defined?(Rails) && Rails.respond_to?(:root) && Rails.root
        path = File.join(Rails.root.to_s, "app/route_helpers.rb")
        require path if File.file?(path)
      end

      def _rh_dispatch_view_helper(name, args, kwargs, block)
        key = name.to_s
        if _rh_controller_helper_allowed?(name)
          return _rh_with_current_controller { kwargs.empty? ? @controller.send(name, *args, &block) : @controller.send(name, *args, **kwargs, &block) }
        end
        owner = ActionController::Base.rh_helper_method_owners[key]
        if owner && owner.respond_to?(name)
          return _rh_with_current_controller { kwargs.empty? ? owner.public_send(name, *args, &block) : owner.public_send(name, *args, **kwargs, &block) }
        end
        mod = _rh_helper_module_for(name)
        if mod
          return _rh_with_current_controller { kwargs.empty? ? mod.public_send(name, *args, &block) : mod.public_send(name, *args, **kwargs, &block) }
        end
        if @controller && !ActionController::Base.rh_controller_helper_methods.key?(key) && @controller.respond_to?(name)
          return _rh_with_current_controller { kwargs.empty? ? @controller.public_send(name, *args, &block) : @controller.public_send(name, *args, **kwargs, &block) }
        end
        if ActionView::ViewHelpers.respond_to?(name)
          return _rh_with_current_controller { ActionView::ViewHelpers.answer_outside_a_view(name, args, kwargs, &block) }
        end
        _rh_ensure_route_helpers
        if defined?(RouteHelpers) && RouteHelpers.respond_to?(name)
          return kwargs.empty? ? RouteHelpers.public_send(name, *args, &block) : RouteHelpers.public_send(name, *args, **kwargs, &block)
        end
        yield
      end

      def _rh_with_current_controller
        if @controller && defined?(ActionController::Current) && ActionController::Current.respond_to?(:controller)
          prev_controller = ActionController::Current.controller
          has_req = ActionController::Current.respond_to?(:request) && @controller.respond_to?(:request)
          prev_request = has_req ? ActionController::Current.request : nil
          ActionController::Current.controller = @controller
          ActionController::Current.request = @controller.request if has_req
          begin
            yield
          ensure
            ActionController::Current.controller = prev_controller
            ActionController::Current.request = prev_request if has_req
          end
        else
          yield
        end
      end
      private :_rh_controller_helper_allowed?, :_rh_helper_module_for, :_rh_ensure_route_helpers, :_rh_dispatch_view_helper, :_rh_with_current_controller

      @_rh_form_with_observed = false

      def self._form_with_entry
        new.form_with if @_rh_form_with_observed
      end

      class << self
        def method_added(name)
          @_rh_form_with_observed = true if name == :form_with || name == :initialize
          super
        end

        def singleton_method_added(name)
          @_rh_form_with_observed = true if name == :new || name == :allocate
          super
        end

        def include(*mods)
          @_rh_form_with_observed = true unless mods.empty?
          super
        end

        def prepend(*mods)
          @_rh_form_with_observed = true unless mods.empty?
          super
        end

        def extend(*mods)
          @_rh_form_with_observed = true unless mods.empty?
          super
        end
      end

      singleton_class.define_singleton_method(:include) do |*mods|
        ActionView::Base.instance_variable_set(:@_rh_form_with_observed, true) unless mods.empty?
        super(*mods)
      end

      singleton_class.define_singleton_method(:prepend) do |*mods|
        ActionView::Base.instance_variable_set(:@_rh_form_with_observed, true) unless mods.empty?
        super(*mods)
      end
    end
  end
end

module ActionController
  module Current
    # Dispatch a controller `helper_method` invoked through `helpers.<name>`
    # only when the live controller belongs to one of the method's declaring
    # classes/modules (`ActionController::Base.rh_controller_helper_methods`);
    # otherwise fall back to `ActionView::ViewHelpers` so a controller-scoped
    # helper (e.g. `helper_method :sanitize` on ControllerA) does not break
    # unrelated controllers rendering the same component.
    def self.dispatch_helper(name, *args, **kwargs, &block)
      ctrl = controller
      if ctrl && ctrl.respond_to?(name, true)
        declarers = defined?(ActionController::Base) && ActionController::Base.respond_to?(:rh_controller_helper_methods) ?
                      ActionController::Base.rh_controller_helper_methods[name.to_s] : nil
        allowed = if declarers == true
          true
        elsif declarers.is_a?(Array)
          declarers.any? do |entry|
            if entry.is_a?(String)
              ctrl.class.ancestors.any? { |a| a.name == entry }
            elsif entry.is_a?(Module)
              ctrl.is_a?(entry)
            else
              false
            end
          end
        else
          false
        end
        if allowed
          return kwargs.empty? ? ctrl.send(name, *args, &block) : ctrl.send(name, *args, **kwargs, &block)
        end
      end
      if defined?(ActionController::Base)
        key = name.to_s
        owner = ActionController::Base.respond_to?(:rh_helper_method_owners) ? ActionController::Base.rh_helper_method_owners[key] : nil
        if owner && owner.respond_to?(name)
          return kwargs.empty? ? owner.public_send(name, *args, &block) : owner.public_send(name, *args, **kwargs, &block)
        end
        if ActionController::Base.respond_to?(:rh_helper_modules)
          prev_scan = Thread.current[:__rh_scanning_helper_modules]
          Thread.current[:__rh_scanning_helper_modules] = true
          matched_mod = begin
            ActionController::Base.rh_helper_modules.find { |mod| mod.respond_to?(name) }
          ensure
            Thread.current[:__rh_scanning_helper_modules] = prev_scan
          end
          if matched_mod
            return kwargs.empty? ? matched_mod.public_send(name, *args, &block) : matched_mod.public_send(name, *args, **kwargs, &block)
          end
        end
      end
      kwargs.empty? ? ActionView::ViewHelpers.public_send(name, *args, &block) : ActionView::ViewHelpers.public_send(name, *args, **kwargs, &block)
    end
  end
end

module ActionView
  class Resolver
  end unless const_defined?(:Resolver, false)

  class RenderParser
    def initialize(_name = nil, _code = nil)
    end

    def render_calls
      []
    end
  end unless const_defined?(:RenderParser, false)
end
