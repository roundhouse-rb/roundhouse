# frozen_string_literal: true
# Rails' production exceptions app: what a request is answered with for an
# error no handler of the app's rescued.
module ActionDispatch
  module PublicExceptions
    def self.body(status, reason, json)
      return "{\"status\":#{status},\"error\":\"#{reason}\"}" if json
      page(status)
    end

    def self.content_type(json)
      json ? "application/json; charset=UTF-8" : "text/html; charset=UTF-8"
    end

    # Empty without the app's own page, as Rails answers it.
    def self.page(status)
      path = "public/#{status}.html"
      File.file?(path) ? File.read(path) : ""
    rescue SystemCallError
      # Not raised: the request's own error is what the caller answers, with or without its page.
      ""
    end
  end
end
