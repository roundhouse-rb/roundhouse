    config.paths["config/routes.rb"].concat(Dir[Rails.root.join("config/routes/**/*.rb")])
    config.paths["config/routes.rb"].unshift("config/priority.rb")
    config.paths["config/routes.rb"].concat(['config/listed.rb'])
    config.paths["config/routes.rb"] << "config/never.rb" if false
    # config.paths["config/routes.rb"] << "config/never.rb"
