# frozen_string_literal: true
# CRuby-only value-dependent FormBuilder attribute helpers.
#
# The form_builder macro-inline emits static HTML, but three controls
# carry attributes that depend on the record's CURRENT value —
# check_box's checked, radio_button's checked, select's selected
# option. These resolve here at request time. Overlay, not shared
# runtime: untyped-value truthiness and pair-array walking are the
# shapes the typed runtime refuses; strict targets get their own when
# lobsters reaches them.
module ActionView
  module ViewHelpers
    # ` checked="checked"` when the value is truthy and not 0/"0"/"f"
    # (Rails' checked_value comparison for the default 0/1 box).
    def self.checked_box_attr(value)
      on = value && value != 0 && value != "0" && value != false
      on ? " checked=\"checked\"" : ""
    end

    # ` checked="checked"` when the record's value stringifies equal to
    # the radio's value (Rails compares on to_s).
    def self.radio_checked_attr(current, value)
      current.to_s == value.to_s ? " checked=\"checked\"" : ""
    end

    # `<label for="name">Text</label>` — the bare (builder-less) tag
    # helper. Text defaults to the humanized name.
    def self.label_tag(name = nil, content = nil, _options = {})
      for_attr = name ? " for=\"#{html_escape(name.to_s)}\"" : ""
      text = content || (name ? name.to_s.tr("_", " ").capitalize : "")
      "<label#{for_attr}>#{html_escape(text.to_s)}</label>"
    end

    # `<input type="submit" name="commit" value="X" data-disable-with="X"
    # <opts>>` — the bare (builder-less) submit. `data: {…}` fans out to
    # data-* attributes; nil values drop. Every name goes through
    # `xml_name_escape`, as Rails' `tag_option` does, and one that
    # escapes to "" is dropped (see `render_attrs`).
    def self.submit_tag(value = "Save changes", options = {})
      attrs = +""
      options.each do |k, v|
        if k == :data && v.is_a?(Hash)
          v.each do |dk, dv|
            name = xml_name_escape("data-#{dk}")
            attrs << " #{name}=\"#{html_escape(dv.to_s)}\"" unless dv.nil? || name.empty?
          end
        elsif !v.nil?
          name = xml_name_escape(k.to_s)
          attrs << " #{name}=\"#{html_escape(v.to_s)}\"" unless name.empty?
        end
      end
      "<input type=\"submit\" name=\"commit\" value=\"#{html_escape(value.to_s)}\"" \
        " data-disable-with=\"#{html_escape(value.to_s)}\"#{attrs}>"
    end

    # `hidden_field_tag` used to live here, CRuby-only. It is now in
    # `runtime/ruby/action_view/view_helpers_ext.rb`, which ships to
    # spinel/CRuby/JRuby alike, so both lanes render it from one body.
    # Keeping a copy here would be a second implementation of a measured
    # shape, and the two had already drifted: this one emitted the
    # derived `id` as a literal, so `hidden_field_tag "user_ids[]", v,
    # id: nil` could not suppress it the way Rails does.

    # `<form<opts> action="URL" accept-charset="UTF-8" method="post">` +
    # block content + `</form>` — the bare form_tag, in Rails'
    # html_options_for_form order: the caller's options as given, with
    # `multipart` turned into a trailing `enctype`, then `action` and
    # `accept-charset` (each written in place when the caller named it,
    # as assigning an existing Hash key keeps its slot), and `method`
    # last. A GET form carries no token; any other method rides `_method`
    # ahead of it. Option names go through `xml_name_escape`, as Rails'
    # `tag_option` does, and one that escapes to "" is dropped (see
    # `render_attrs`). The walker lowers the block to a capture that
    # returns its accumulated string.
    def self.form_tag(url, options = {})
      # Not the String url_for hands back: Rails fixes the action before the block runs, and the token reads that copy.
      action = url_for(url).to_s.dup
      method = (options[:method] || options["method"] || "post").to_s.downcase
      method = "post" if method.empty?
      multipart = options[:multipart] || options["multipart"]
      attrs = +""
      placed = {}
      options.each do |k, v|
        key = k.to_s
        next if key == "method" || key == "multipart" || key == "authenticity_token"
        value = key == "action" ? action : key == "accept-charset" ? "UTF-8" : key == "enctype" && multipart ? "multipart/form-data" : v
        placed[key] = true
        name = xml_name_escape(key)
        attrs << " #{name}=\"#{html_escape(value.to_s)}\"" unless value.nil? || name.empty?
      end
      attrs << " enctype=\"multipart/form-data\"" if multipart && !placed["enctype"]
      attrs << " action=\"#{html_escape(action)}\"" unless placed["action"]
      attrs << " accept-charset=\"UTF-8\"" unless placed["accept-charset"]
      body = block_given? ? yield.to_s : ""
      # Rails' form_tag embeds the CSRF hidden input for non-GET forms;
      # without it the logout/expire-cache forms diverge from the Rails
      # render and their POSTs would fail verification.
      extra = method == "get" ? "" : method_override_input(method) + csrf_token_hidden_input_for(action, method)
      "<form#{attrs} method=\"#{method == "get" ? "get" : "post"}\">#{extra}#{body}</form>"
    end

    # Rails' `grouped_options_for_select(grouped_options, selected_key = nil,
    # options = {})`: renders `<optgroup label="...">` around each group's
    # `options_for_select`, supporting both Hash and Array group lists plus
    # `prompt:` / `divider:` options (or a String 3rd-argument prompt).
    def self.grouped_options_for_select(grouped_options, selected_key = nil, options = {})
      if options.is_a?(String)
        prompt = options
        divider = nil
      elsif options.is_a?(Hash)
        prompt = options.key?(:prompt) ? options[:prompt] : options["prompt"]
        divider = options.key?(:divider) ? options[:divider] : options["divider"]
      else
        prompt = nil
        divider = nil
      end
      body = +""
      if prompt
        prompt_label = prompt.is_a?(String) ? prompt : "Please select"
        body << "<option value=\"\">#{html_escape(prompt_label)}</option>"
      end
      unless grouped_options.nil?
        grouped_options.each do |container|
          html_attrs = {}
          if divider
            label = divider
            items = container
          else
            label = container[0]
            items = container[1]
            if container.is_a?(Array) && container.length > 2 && container[2].is_a?(Hash)
              container[2].each { |k, v| html_attrs[k.is_a?(Symbol) ? k : k.to_s.to_sym] = v }
            end
          end
          html_attrs = { label: label.to_s }.merge(html_attrs)
          inner = options_for_select(items, selected_key).to_s
          body << "<optgroup#{render_attrs(html_attrs)}>#{inner}</optgroup>"
        end
      end
      mark_option_tags(body)
    end

    # Rails' `options_from_collection_for_select(collection, value_method,
    # text_method, selected = nil)`: extracts `[text, value]` pairs from each
    # element (accepting method names or callables) and delegates to
    # `options_for_select`, preserving `selected:`/`disabled:` hashes and
    # Proc matchers.
    def self.options_from_collection_for_select(collection, value_method, text_method, selected = nil)
      return mark_option_tags("") if collection.nil?

      options = collection.map do |element|
        text = text_method.respond_to?(:call) ? text_method.call(element) : element.public_send(text_method)
        value = value_method.respond_to?(:call) ? value_method.call(element) : element.public_send(value_method)
        [text, value]
      end
      if selected.is_a?(Hash)
        sel = selected.key?(:selected) ? selected[:selected] : selected["selected"]
        dis = selected.key?(:disabled) ? selected[:disabled] : selected["disabled"]
        extract = lambda do |matcher|
          if matcher.respond_to?(:call)
            collection.filter_map do |element|
              next unless matcher.call(element)
              value_method.respond_to?(:call) ? value_method.call(element) : element.public_send(value_method)
            end
          else
            matcher
          end
        end
        options_for_select(options, { selected: extract.call(sel), disabled: extract.call(dis) })
      elsif selected.respond_to?(:call)
        matched = collection.filter_map do |element|
          next unless selected.call(element)
          value_method.respond_to?(:call) ? value_method.call(element) : element.public_send(value_method)
        end
        options_for_select(options, matched)
      else
        options_for_select(options, selected)
      end
    end

    # `<option value="0">No e-mails</option>…` from `[[label, value],
    # …]` (or a flat list of strings), selecting the entry whose value
    # stringifies equal to the record's current value. Pre-rendered option
    # markup from `options_for_select` / `options_from_collection_for_select`
    # passes through directly; plain Strings are HTML-escaped.
    def self.select_options_for(choices, current)
      return choices.to_s if choices.is_a?(SafeOptionTags)
      return (choices.respond_to?(:html_safe?) && choices.html_safe?) ? choices.to_s : html_escape(choices) if choices.is_a?(String)
      return "" if choices.nil?

      out = +""
      choices.each do |choice|
        extra_attrs = nil
        if choice.is_a?(Array)
          if choice.length >= 3 && choice[2].is_a?(Hash)
            label, value, extra_attrs = choice[0], choice[1], choice[2]
          elsif choice.length >= 3 && choice[1].is_a?(Hash)
            label, extra_attrs, value = choice[0], choice[1], choice[2]
          elsif choice.length >= 2
            label, value = choice[0], choice[1]
          else
            label = value = choice[0]
          end
        else
          label = value = choice
        end
        value_s = value.to_s
        matched = current.is_a?(Array) ? current.any? { |c| c.to_s == value_s } : current.to_s == value_s
        selected = matched ? " selected=\"selected\"" : ""
        attrs_sql = extra_attrs ? render_attrs(extra_attrs) : ""
        out << "<option#{selected} value=\"#{html_escape(value_s)}\"#{attrs_sql}>#{html_escape(label.to_s)}</option>"
      end
      out
    end
  end
end
