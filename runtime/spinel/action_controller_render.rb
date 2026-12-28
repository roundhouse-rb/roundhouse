# frozen_string_literal: true
# Rails 8.1.4 response charset inheritance, shared by Ruby, JRuby and Spinel.
module ActionController
  class Base
    RENDER_UNSET = Object.new.freeze

    def json_render_escape
      Rails.application.action_controller_escape_json_responses
    end

    # `response.status = 201`, and the controller's own `self.status =`: `response` is the controller here.
    def status=(value)
      @_status = resolve_status(value)
    end

    def render(body, status: nil, content_type: nil, location: nil)
      # `render plain: 5`: the response is its text, and the ETag asks a String.
      # Not a Hash's: options the source does not name reach here as one, and its text is no response.
      raise ArgumentError, "render was given a Hash of options known only at the run" if body.is_a?(Hash)
      @_body = body.is_a?(String) ? body : body.to_s
      # Not `:ok` when the call names none: the response may have been given one by `response.status =`.
      @_status = resolve_status(status) unless status.nil?
      @_performed = true
      unless content_type.nil?
        incoming = render_content_type_parts(head_option_content_type(content_type))
        previous = render_content_type_parts(@_content_type.to_s)
        charset = incoming[1].to_s
        charset = previous[1].to_s if charset.empty?
        charset = "utf-8" if charset.empty?
        @_content_type = incoming[0].to_s
        unless @_content_type.empty?
          @_content_type = @_content_type + "; charset=" + charset.downcase
        end
      end
      @_location = ActionController.sanitize_location(location) unless location.nil?
      apply_vary_header
      nil
    end

    # Not the shared one: this family's request answers `format` itself.
    def pin_request_format(value)
      name = ActionDispatch::MimeNegotiation.registered_name(value.to_s)
      @request_format = name.to_sym
      @pinned_format = name
      @vary_on_accept = false
      asked = request
      asked.format = name unless asked.nil?
      value
    end

    # The type of a render whose call names none: `type`, unless the action has set one.
    def rendered_content_type(type)
      @_content_type_explicit && !@_content_type.to_s.empty? ? @_content_type.to_s : type
    end

    def render_keyword_options(body = nil, status: nil, content_type: nil, location: nil, json: RENDER_UNSET, plain: RENDER_UNSET, html: RENDER_UNSET, layout: RENDER_UNSET, callback: RENDER_UNSET)
      unless layout.equal?(RENDER_UNSET) || layout == false
        raise ArgumentError, "unknown keyword: :layout"
      end
      if !json.equal?(RENDER_UNSET)
        has_callback = !callback.equal?(RENDER_UNSET) && !callback.nil? && callback != false
        callback_str = has_callback ? callback.to_s : ""
        if !callback_str.strip.empty?
          body_text = JsonBuilder.jsonp(ActionController::JsonRender.body_for_callback(json), callback_str)
          if content_type.nil?
            content_type = "text/javascript"
          else
            ct_str = head_option_content_type(content_type)
            if ct_str == "application/json"
              content_type = "text/javascript"
            elsif ct_str.start_with?("application/json;")
              suffix = ct_str[16, ct_str.length - 16].to_s
              params_after = ct_str[17, ct_str.length - 17].to_s.lstrip
              if params_after.start_with?("charset=")
                content_type = "text/javascript" + suffix
              end
            end
          end
        else
          body_text = ActionController::JsonRender.body(json, json_render_escape)
          content_type = rendered_content_type("application/json; charset=utf-8") if content_type.nil?
        end
      else
        unless callback.equal?(RENDER_UNSET)
          raise ArgumentError, "unknown keyword: :callback"
        end
        if !plain.equal?(RENDER_UNSET)
          body_text = plain.to_s
          content_type = rendered_content_type("text/plain") if content_type.nil?
        elsif !html.equal?(RENDER_UNSET)
          body_text = ActionView::ViewHelpers.html_escape(html.to_s)
          content_type = "text/html" if content_type.nil?
        else
          body_text = body.nil? ? "" : body
        end
      end
      # Rails' `_set_html_content_type`, which a truthy `html:` gets whichever option is sent.
      content_type = "text/html" if !html.equal?(RENDER_UNSET) && html
      render(body_text, status: status, content_type: content_type, location: location)
    end

    # ActionDispatch::Response::CONTENT_TYPE_PARSER, with numbered captures
    # for Spinel's MatchData API. Keep Rails' quoting and case semantics.
    def render_content_type_parts(value)
      match = value.match(/\A([^;\s]+\s*(?:;\s*(?:(?!charset)[^;\s])+)*)?(?:;\s*charset=("?)([^;\s]+)\2)?/)
      return ["", ""] if match.nil?
      [match[1].to_s, match[3].to_s]
    end
  end
end
