#!/usr/bin/env bash
# The gems CI's unit jobs run their tests with.
set -euo pipefail
gem install --no-document rails-html-sanitizer sqlite3 bcrypt rack ruby-vips markly faraday faraday-multipart faraday-retry retryable jwt rest-client elastic-apm webauthn net-ssh ed25519 bcrypt_pbkdf
# surfguard: the emitted Ruby loads the gem (tests/emit_and_run/surfguard_policy.rs), at the version runtime/ruby/surfguard.rb ports.
gem install --no-document surfguard -v 0.3.0
# net-smtp: the emitted ActionMailer's `:smtp` delivery (tests/emit_and_run/action_mailer_smtp.rs); a bundled gem the hosted Ruby leaves out.
gem install --no-document net-smtp
# mocha: an emitted RSpec suite's rspec-mocks chains run through it (tests/emit_and_run/rspec_specs.rs).
gem install --no-document mocha
# rspec: gems' own specs (tests/upstream).
gem install --no-document rspec -v 3.13.2
# The Rails the fixture locks (see generate-fixture), whole: the native Rails controls need
# actionpack, actionview, actioncable and railties too, and skip without them.
gem install --no-document rails -v 8.1.4
# factory_bot: an emitted RSpec suite's factories are built by it (tests/emit_and_run/rspec_specs.rs). Not above Rails: it
# would bring in a newer Active Support than that Rails takes.
gem install --no-document factory_bot
# jbuilder for the Jbuilder oracle (tests/jbuilder_dynamic_partial_forms.rs), at the release it
# renders with; its actionview and activesupport are the Rails above.
gem install --no-document jbuilder -v 2.15.1
gem install --no-document sequel -v 5.99.0
# solid_queue's record models, at the fixture's locked version (tests/support/solid_queue_worker.rs).
gem install --no-document --ignore-dependencies solid_queue -v "$(sed -n 's/^    solid_queue (\(.*\))$/\1/p' fixtures/real-blog/Gemfile.lock)"
# turbo-rails' tag builder, at the fixture's locked version (tests/emit_and_run/turbo_streams_tag_builder.rs).
gem install --no-document --ignore-dependencies turbo-rails -v "$(sed -n 's/^    turbo-rails (\(.*\))$/\1/p' fixtures/real-blog/Gemfile.lock)"
# audited, whose answers the emitted program is compared with (tests/emit_and_run/audited.rs).
gem install --no-document --ignore-dependencies audited -v 5.8.0
# delayed_job, whose worker runs the rows the emitted program writes (tests/emit_and_run/delayed_job.rs).
gem install --no-document --ignore-dependencies delayed_job -v 4.2.0
gem install --no-document --ignore-dependencies delayed_job_active_record -v 4.1.11
# sitemap_generator, which the compiled config/sitemap.rb drives on this lane (tests/emit_and_run/sitemap_generator.rs).
gem install --no-document sitemap_generator -v 6.3.0
# rack-attack, compiled from its source (tests/emit_and_run/rack_attack.rs).
gem install --no-document --ignore-dependencies rack-attack -v 6.7.0
# addressable and its public_suffix, compiled from source (tests/emit_and_run/addressable.rs).
gem install --no-document --ignore-dependencies public_suffix -v 7.0.5
gem install --no-document --ignore-dependencies addressable -v 2.9.0
# rqrcode with its core and its PNG writer, compiled from source (tests/emit_and_run/source_gem_forms.rs).
gem install --no-document --ignore-dependencies rqrcode_core -v 2.1.0
gem install --no-document --ignore-dependencies chunky_png -v 1.4.0
gem install --no-document --ignore-dependencies rqrcode -v 3.2.0
# The same test's, each with no gem under it.
gem install --no-document rotp -v 6.4.0
gem install --no-document htmlentities -v 4.4.2
gem install --no-document public_suffix -v 7.0.5
gem install --no-document http_accept_language -v 2.1.1
gem install --no-document --ignore-dependencies request_store -v 1.7.0
gem install --no-document mini_mime -v 1.1.5
gem install --no-document liquid -v 5.4.0
# jwt's two majors, compiled from source (tests/emit_and_run/jwt.rs).
gem install --no-document --ignore-dependencies jwt -v 2.10.3
gem install --no-document --ignore-dependencies jwt -v 3.3.1
# webmock, over that addressable: what an emitted RSpec suite's stub_request runs through (tests/emit_and_run/rspec_specs.rs).
gem install --no-document webmock
# faker, over the emitted I18n (tests/emit_and_run/rspec_specs.rs).
gem install --no-document faker -v 3.8.0
# devise and what it requires, compiled from source (tests/emit_and_run/devise.rs).
gem install --no-document --ignore-dependencies devise -v 4.9.4
gem install --no-document --ignore-dependencies devise -v 5.0.4
gem install --no-document --ignore-dependencies warden -v 1.2.9
gem install --no-document --ignore-dependencies orm_adapter -v 0.5.0
gem install --no-document --ignore-dependencies responders -v 3.1.1
# doorkeeper, compiled from source (tests/emit_and_run/doorkeeper.rs).
gem install --no-document --ignore-dependencies doorkeeper -v 5.8.2
# message_bus, compiled from source (tests/emit_and_run/message_bus.rs).
gem install --no-document --ignore-dependencies message_bus -v 5.0.0
# view_component, compiled from source (tests/emit_and_run/view_component.rs).
gem install --no-document --ignore-dependencies view_component -v 3.23.2
gem install --no-document --ignore-dependencies method_source -v 1.1.0
# aasm, compiled from source (tests/emit_and_run/aasm_source.rs).
gem install --no-document --ignore-dependencies aasm -v 5.5.1
# rails-settings-cached, compiled from source (tests/emit_and_run/rails_settings_cached.rs).
gem install --no-document --ignore-dependencies rails-settings-cached -v 2.9.6
# simple_form, compiled from source (tests/emit_and_run/simple_form.rs).
gem install --no-document --ignore-dependencies simple_form -v 5.4.1
# OmniAuth for devise's :omniauthable, installed as the Ruby family loads it (tests/emit_and_run/devise.rs).
gem install --no-document --ignore-dependencies omniauth -v 2.1.4
gem install --no-document --ignore-dependencies hashie -v 5.1.0
gem install --no-document --ignore-dependencies rack-protection -v 4.2.1
# Gem extensions whose finders the native controls run (tests/finder_ownership_and_form_keys.rs).
gem install --no-document friendly_id -v 5.5.1
gem install --no-document sorbet-runtime -v 0.5.11934
# Digest::BLAKE3, which the digest Ruby bundles (3.2.1) lacks (tests/binary_digest.rs).
gem install --no-document digest -v 3.3.0
