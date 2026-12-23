# frozen_string_literal: true

# Upstream runs railtie_test.rb beside files that load the helper; it names no helper itself.
require "helper"

# scripts/upstream-suite already runs each file in a fork of its own.
module ActiveSupport
  module Testing
    module Isolation
    end
  end
end
