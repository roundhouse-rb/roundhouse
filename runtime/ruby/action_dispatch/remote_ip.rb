# frozen_string_literal: true
# The client's address, as Rails' `ActionDispatch::RemoteIp` resolves it.
# Shared by both requests: `request.rb` (Spinel) and the ruby family's
# overlay. Every address is read by IPAddr, Ruby's own on the ruby family
# and `runtime/ruby/ipaddr.rb` on Spinel.
#
# WHAT DIFFERS FROM RAILS:
#
# * An IPv4-mapped address (`::ffff:10.0.0.1`) is judged as the IPv4 one it
#   holds: a dual-stack listener reports its IPv4 proxy that way.
# * A peer that is no address is answered as it is, where Rails answers nil.
# * `Client-Ip`, `Forwarded`, the spoofing check and
#   `config.action_dispatch.trusted_proxies` are not read.
require_relative "../ipaddr"

module ActionDispatch
  class RemoteIp
    # Rails' list, then the IPv4 ranges as a mapped address holds them. Not `private?` and its kin: ipaddr 1.2.8, which
    # Ruby 4.0 ships, takes any address ending in `ffff:a00:1` for a mapped 10.0.0.1, and a client picks its own ending.
    TRUSTED_PROXIES = [
      IPAddr.new("127.0.0.0/8"),
      IPAddr.new("::1"),
      IPAddr.new("fc00::/7"),
      IPAddr.new("10.0.0.0/8"),
      IPAddr.new("172.16.0.0/12"),
      IPAddr.new("192.168.0.0/16"),
      IPAddr.new("169.254.0.0/16"),
      IPAddr.new("fe80::/10"),
      IPAddr.new("::ffff:127.0.0.0/104"),
      IPAddr.new("::ffff:10.0.0.0/104"),
      IPAddr.new("::ffff:172.16.0.0/108"),
      IPAddr.new("::ffff:192.168.0.0/112"),
      IPAddr.new("::ffff:169.254.0.0/112")
    ].freeze

    # RFC 6598, which an overlay network's proxy connects from.
    CGNAT = IPAddr.new("100.64.0.0/10")
    CGNAT_MAPPED = IPAddr.new("::ffff:100.64.0.0/106")

    # The rightmost address of `X-Forwarded-For` that is no trusted proxy.
    # Whoever connects is believed, as Rails does: an app its clients reach
    # directly has to drop the header itself.
    def self.resolve(remote_addr, forwarded_for)
      peer = remote_addr.strip
      return peer if forwarded_for.empty?
      furthest = ""
      forwarded_addresses(forwarded_for).reverse_each do |text|
        ip = parse(text)
        next if ip.nil?
        return text if !trusted?(ip)
        furthest = text
      end
      address = parse(peer)
      return peer if !address.nil? && !trusted?(address)
      furthest.empty? ? peer : furthest
    end

    def self.trusted?(ip)
      TRUSTED_PROXIES.any? { |range| range.include?(ip) }
    end

    def self.trusted_proxy?(text)
      return true if text.casecmp?("localhost")
      ip = parse(text)
      # Not trusted: a UNIX-socket peer on Spinel has no address, and anyone may be behind it.
      return false if ip.nil?
      trusted?(ip)
    end

    # The peers whose `X-Forwarded-Host` is read.
    def self.forwarded_host_peer?(text)
      return true if trusted_proxy?(text)
      ip = parse(text)
      return false if ip.nil?
      CGNAT.include?(ip) || CGNAT_MAPPED.include?(ip)
    end

    # nil for anything that is not one address.
    def self.parse(text)
      # Not left to IPAddr: Ruby's reads a zone (`fe80::1%eth0`) and the port refuses one.
      zone = text.index("%")
      if !zone.nil?
        return nil if !text.include?(":") || !text[zone + 1, text.length].to_s.match?(/\A[A-Za-z0-9._-]+\z/)
        text = text[0, zone].to_s
      end
      ip = IPAddr.new(text)
      ip.prefix == (ip.ipv4? ? 32 : 128) ? ip : nil
    rescue IPAddr::Error
      nil
    end

    # The entries of the header without their ports. A byte that is no UTF-8 leaves its entry no address.
    def self.forwarded_addresses(header)
      header.scrub("?").split(/[,\s]+/).map { |entry| without_port(entry) }
    end

    def self.without_port(entry)
      if entry.start_with?("[")
        close = entry.index("]")
        return entry if close.nil?
        rest = entry[close + 1, entry.length].to_s
        return rest.empty? || rest.match?(/\A:[0-9]+\z/) ? entry[1, close - 1].to_s : entry
      end
      return entry if entry.count(":") != 1
      entry.match?(/:[0-9]+\z/) ? entry[0, entry.index(":").to_i].to_s : entry
    end
  end
end
