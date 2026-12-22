# frozen_string_literal: true

# Built-in Rails 8 PWA controller (`railties/lib/rails/pwa_controller.rb`).
# Inherits from ActionController::Base directly so app-level ApplicationController
# before_actions (such as authentication / SSO walls) do not block /manifest.json
# or /service-worker.js.
module Rails
  class PwaController < ActionController::Base
    def process_action(action_name)
      case action_name.to_sym
      when :manifest
        manifest
      when :service_worker
        service_worker
      else
        raise AbstractController::ActionNotFound, "The action '#{action_name}' could not be found for Rails::PwaController"
      end
    end

    def manifest
      if defined?(Views::Pwa) && Views::Pwa.respond_to?(:manifest_json)
        render(Views::Pwa.manifest_json(nil, nil).to_s, content_type: "application/manifest+json")
        return
      end

      path = File.join(Rails.root.to_s, "app/views/pwa/manifest.json.erb")
      if File.file?(path)
        require "erb"
        render(ERB.new(File.read(path)).result(binding), content_type: "application/manifest+json")
      else
        head(:not_found)
      end
    end

    def service_worker
      if defined?(Views::Pwa) && Views::Pwa.respond_to?(:service_worker_js)
        render(Views::Pwa.service_worker_js(nil, nil).to_s, content_type: "text/javascript")
        return
      end

      %w[
        app/views/pwa/service-worker.js
        app/views/pwa/service_worker.js
        app/views/pwa/service-worker.js.erb
        app/views/pwa/service_worker.js.erb
      ].each do |rel|
        path = File.join(Rails.root.to_s, rel)
        next unless File.file?(path)

        content = File.read(path)
        if rel.end_with?(".erb")
          require "erb"
          content = ERB.new(content).result(binding)
        end
        render(content, content_type: "text/javascript")
        return
      end

      head(:not_found)
    end
  end
end
