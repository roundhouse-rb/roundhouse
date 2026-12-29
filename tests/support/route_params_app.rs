//! `params` holds the controller and the action the route named, as Rails' does. The answers are Rails 8.1.4's.

use super::emit_and_run;

/// path, body
pub const ANSWERS: &[(&str, &str)] = &[
    ("/things/7", r#"{"controller":"admin/things","action":"show","id":"7"}"#),
    ("/things/7?b=1&id=9", r#"{"b":"1","id":"7","controller":"admin/things","action":"show"}"#),
    ("/things/7?action=x&controller=y", r#"{"action":"show","controller":"admin/things","id":"7"}"#),
    ("/keys", "controller,action"),
    ("/captures/7", r#"{"id":"7"}"#),
    ("/request/7?b=1", "b,controller,action,id"),
];

/// A file sent under a name of the route's, and one under a name of its own.
pub const SENT: &str = "--b\r\nContent-Disposition: form-data; name=\"controller\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\na\r\n--b\r\nContent-Disposition: form-data; name=\"id\"; filename=\"b.txt\"\r\nContent-Type: text/plain\r\n\r\nb\r\n--b\r\nContent-Disposition: form-data; name=\"note\"; filename=\"c.txt\"\r\nContent-Type: text/plain\r\n\r\nc\r\n--b--\r\n";
pub const SENT_ANSWER: &str = "admin/things,7,ActionDispatch::Http::UploadedFile";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write(
            "app/controllers/admin/things_controller.rb",
            r##"class Admin::ThingsController < ApplicationController
  skip_forgery_protection

  def show
    render plain: params.to_unsafe_h.to_json
  end

  def keys
    render plain: params.keys.join(",")
  end

  def captures
    render plain: params.permit(:id).to_h.to_json
  end

  def sent
    render plain: [params[:controller], params[:id], params[:note].class.name].join(",")
  end

  def asked
    render plain: request.params.keys.join(",")
  end
end
"##,
        )
        .write(
            "config/routes.rb",
            r##"Rails.application.routes.draw do
  get "/things/:id", to: "admin/things#show"
  get "/keys", to: "admin/things#keys"
  get "/captures/:id", to: "admin/things#captures"
  get "/request/:id", to: "admin/things#asked"
  post "/sent/:id", to: "admin/things#sent"
end
"##,
        )
}
