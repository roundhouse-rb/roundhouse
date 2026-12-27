# Shapes the negotiating lowering REFUSES with a compile-time error (it cannot
# run them); oracle.rb still measures what Rails answers for each.
class RefusedProbesController < ApplicationController
  skip_forgery_protection
  layout false

  # a format only the run knows
  def force_param
    request.format = params[:f]
    respond_to do |format|
      format.html { render html: "h" }
      format.json { render json: { a: 1 } }
    end
  end

  # an arm that assigns to the block parameter
  def assign_param
    @who = "assign_param"
    respond_to do |f|
      f.html { f = "hello"; render html: f }
      f.json { render json: { a: 1 } }
    end
  end

  # respond_to in a private helper, bare arms
  def helper_resp
    @who = "helper_resp"
    render_it
  end

  private

  def render_it
    respond_to do |format|
      format.html
      format.turbo_stream
    end
  end
end
