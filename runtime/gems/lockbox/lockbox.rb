# frozen_string_literal: true

# lockbox 2.2.0's encryption of a text attribute: AES-256-GCM under a key derived from the master key for the table and the
# column. What it writes the gem reads, and the other way.
require "openssl"

module Lockbox
  class Error < StandardError
  end

  class DecryptionError < Error
  end

  NONCE_BYTES = 12
  TAG_BYTES = 16

  def self.master_key=(key)
    @master_key = key
  end

  def self.master_key
    @master_key ||= ENV["LOCKBOX_MASTER_KEY"]
  end

  def self.master_bytes
    key = master_key
    raise ArgumentError, "Missing master key" if key.nil?
    return [key].pack("H*") if key.match?(/\A[0-9a-fA-F]{64}\z/)
    raise Error, "Master key must be 32 bytes (64 hex digits)" if key.bytesize != 32
    raise Error, "Master key must use binary encoding" if key.encoding != Encoding::BINARY
    key
  end

  def self.column_key(table, column)
    info = ("\xB4" * 32).b + column.b
    OpenSSL::KDF.hkdf(master_bytes, salt: table, info: info, length: 32, hash: "sha384")
  end

  def self.encrypt_text(table, column, text)
    return text if text.nil? || text.empty?
    cipher = OpenSSL::Cipher.new("aes-256-gcm")
    cipher.encrypt
    cipher.key = column_key(table, column)
    nonce = OpenSSL::Random.random_bytes(NONCE_BYTES)
    cipher.iv = nonce
    cipher.auth_data = ""
    sealed = cipher.update(text) + cipher.final
    [nonce + sealed + cipher.auth_tag].pack("m0")
  end

  def self.decrypt_text(table, column, stored)
    return stored if stored.nil? || stored.empty?
    bytes = stored.unpack1("m")
    length = bytes.bytesize - NONCE_BYTES - TAG_BYTES
    raise DecryptionError, "Decryption failed" if length < 0
    cipher = OpenSSL::Cipher.new("aes-256-gcm")
    cipher.decrypt
    cipher.key = column_key(table, column)
    cipher.iv = bytes.byteslice(0, NONCE_BYTES)
    cipher.auth_tag = bytes.byteslice(NONCE_BYTES + length, TAG_BYTES)
    cipher.auth_data = ""
    begin
      text = cipher.update(bytes.byteslice(NONCE_BYTES, length)) + cipher.final
    rescue OpenSSL::Cipher::CipherError
      raise DecryptionError, "Decryption failed"
    end
    text.force_encoding("UTF-8")
  end

  # A column in a record's `inspect`, a long text cut as Rails cuts it.
  def self.shown(value)
    return value.inspect unless value.is_a?(String)
    value.length > 50 ? (value[0, 50].to_s + "...").inspect : value.inspect
  end
end
