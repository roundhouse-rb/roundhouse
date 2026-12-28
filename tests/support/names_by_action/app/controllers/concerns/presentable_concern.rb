module PresentableConcern
  private

  def action = params[:action].camelize
  def controller_name = params[:controller].camelize

  def presenter
    @presenter ||= presenter_klass.new(presenter_params)
  end

  def presenter_params
    params
  end

  def presenter_klass
    "#{controller_name}::#{action}Presenter".constantize
  rescue NameError => _e
    ApplicationPresenter
  end
end
