module Shop
  class KidsController < ApplicationController
    def show
      respond_to do |format|
        format.html { render plain: presenter.kid_note }
      end
    end

    private

    def presenter
      ("#{controller_path.classify}Page::#{action_name.classify}Presenter".constantize rescue ApplicationPresenter).new(params)
    end
  end
end
