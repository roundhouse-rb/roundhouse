# frozen_string_literal: true
# The requests remote_ip_test.rb asks about. remote_ip.txt holds RAILS' answers:
#
#     gem install actionpack -v 8.1.4.1
#     ruby -r./remote_ip_questions -e 'puts RemoteIpQuestions.rails_rows' > remote_ip.txt
#
# Do not hand-write an answer. Not asked: what remote_ip.rb's header lists as different from Rails.
module RemoteIpQuestions
  PROXIES = %w[
    127.0.0.0 127.255.255.255 10.0.0.0 10.255.255.255 172.16.0.0 172.31.255.255 192.168.0.0 192.168.255.255
    169.254.0.0 169.254.255.255 ::1 fc00:: fdff:ffff::1 fe80:: febf:ffff:: fe80::1%eth0 FE80::1
  ].freeze
  CLIENTS = %w[
    8.8.8.8 126.255.255.255 128.0.0.0 9.255.255.255 11.0.0.0 172.15.255.255 172.32.0.0 192.167.255.255 192.169.0.0
    169.253.255.255 169.255.0.0 100.64.0.1 0.0.0.0 255.255.255.255 :: ::2 fbff:: fe00:: fe7f:: fec0:: 2606:4700::1111
    2001:db8:1:2:3:ffff:a00:1 2001:db8:1:2:3:ffff:7f00:1 64:ff9b::a00:1 1:2:3:4:5:6:1.2.3.4
  ].freeze
  JUNK = %w[
    unknown _hidden nope 1.2.3 1.2.3.4.5 256.1.1.1 01.2.3.4 010.0.0.1 127.0.0.01 0x7f.0.0.1 10.0.0.0/8 ::/0 1..2.3
    1::2::3 ::: 1:2:3:4:5:6:7:8:9 12345:: g:: fe80::1%
  ].freeze

  def self.pairs
    rng = Random.new(20261226)
    all = PROXIES + CLIENTS + JUNK
    pairs = PROXIES.product([""]) + CLIENTS.product([""]) + all.map { |text| ["10.0.0.1", text] }
    pairs += CLIENTS.map { |text| ["10.0.0.1", text.include?(":") ? "[#{text}]:443" : "#{text}:80"] }
    pairs + Array.new(300) do
      peer = (PROXIES + CLIENTS).sample(random: rng)
      [peer, Array.new(rng.rand(1..4)) { all.sample(random: rng) }.join([", ", ",", " "].sample(random: rng))]
    end
  end

  def self.rows
    pairs.map { |peer, header| "#{peer} | #{header} => #{yield(peer, header)}" }
  end

  def self.rails_rows
    require "action_dispatch"
    require "action_dispatch/middleware/remote_ip"
    rows do |peer, header|
      env = { "REMOTE_ADDR" => peer }
      env["HTTP_X_FORWARDED_FOR"] = header if !header.empty?
      ActionDispatch::RemoteIp::GetIp.new(ActionDispatch::Request.new(env), true, ActionDispatch::RemoteIp::TRUSTED_PROXIES).to_s
    end
  end
end
