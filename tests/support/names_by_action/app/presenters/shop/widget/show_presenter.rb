module Shop
  module Widget
    class ShowPresenter < ApplicationPresenter
      def widget_id
        "widget-#{@params[:id]}"
      end
    end
  end
end
