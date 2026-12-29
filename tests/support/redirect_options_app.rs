//! `redirect_to` as Rails lets it be written: options that name the site, the response's options in a Hash of their own, a
//! proc, a String in an ivar. The answers are Rails 8.1.4's.

use super::emit_and_run;

/// path, status, location
pub const ANSWERS: &[(&str, u16, &str)] = &[
    ("/by_protocol", 302, "https://x/here"),
    ("/by_host", 302, "http://other.test/here?q=1"),
    ("/by_port", 302, "http://x:8080/here"),
    ("/by_strings", 302, "https://other.test/here"),
    ("/over_defaults", 302, "https://other.test:8443/defaulted"),
    ("/no_host", 500, ""),
    ("/nothing_given", 302, "http://x/nothing_given"),
    ("/whole", 302, "http://x/here"),
    ("/status_hash", 301, "http://x/here"),
    ("/by_proc", 302, "http://x/here"),
    ("/proc_options", 302, "http://x/here"),
    ("/by_ivar", 302, "http://x/plain"),
    ("/ivar_abroad", 303, "https://other.test/a"),
];

pub fn app() -> emit_and_run::Overlay {
    let mut routes = String::from("  get \"/here\", to: \"moves#here\"\n  get \"/defaulted\", to: \"defaulted#here\"\n  get \"/over_defaults\", to: \"defaulted#over_defaults\"\n");
    for (path, ..) in ANSWERS.iter().filter(|(path, ..)| *path != "/over_defaults") {
        routes.push_str(&format!("  get \"{path}\", to: \"moves#{}\"\n", &path[1..]));
    }
    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write(
            "app/controllers/moves_controller.rb",
            r##"class MovesController < ApplicationController
  def here
    head :ok
  end

  def by_protocol
    redirect_to action: "here", protocol: "https"
  end

  def by_host
    redirect_to({ action: :here, host: "other.test", q: 1 }, allow_other_host: true)
  end

  def by_port
    redirect_to action: "here", port: 8080
  end

  def by_strings
    redirect_to({ "action" => "here", "host" => "other.test", "protocol" => "https" }, allow_other_host: true)
  end

  def no_host
    redirect_to({ action: "here", host: nil })
  rescue ArgumentError => e
    raise unless e.message.start_with?("Missing host to link to!")
    head :internal_server_error
  end

  def nothing_given
    redirect_to()
  end

  def whole
    redirect_to action: "here", only_path: false
  end

  def status_hash
    redirect_to({ action: "here" }, { status: 301 })
  end

  def by_proc
    redirect_to proc { here_url }
  end

  def proc_options
    redirect_to proc { { action: "here" } }
  end

  def by_ivar
    @url = "/plain"
    redirect_to @url
  end

  def ivar_abroad
    @url = params[:to] || "https://other.test/a"
    redirect_to @url, allow_other_host: true, status: :see_other
  end
end
"##,
        )
        .write(
            "app/controllers/defaulted_controller.rb",
            r##"class DefaultedController < ApplicationController
  def default_url_options
    { protocol: "https", port: 8443 }
  end

  def here
    head :ok
  end

  def over_defaults
    redirect_to({ action: "here", host: "other.test" }, allow_other_host: true)
  end
end
"##,
        )
        .write("config/routes.rb", &format!("Rails.application.routes.draw do\n{routes}end\n"))
}
