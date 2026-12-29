# frozen_string_literal: true
# The module form of `Turbo::DriveHelper` (turbo-rails 2.0.23), whose helpers a view calls on `ActionView::ViewHelpers`.
module Turbo
  module DriveHelper
    %i[
      turbo_exempts_page_from_cache turbo_exempts_page_from_preview turbo_page_requires_reload
      turbo_refreshes_with turbo_refresh_method_tag turbo_refresh_scroll_tag
    ].each do |name|
      define_method(name) { |*args, **options| ActionView::ViewHelpers.public_send(name, *args, **options) }
    end
  end
end
