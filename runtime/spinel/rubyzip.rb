# frozen_string_literal: true
# Pure-Ruby ZIP reader and writer over Zlib (`Zip::File`, `Zip::Entry`,
# `Zip::InputStream`, `Zip::OutputStream`, `Zip::Error`) for Spinel.
#
# On CRuby/JRuby trees, `project::ruby_runtime_files` swaps this path for
# `require "zip"` (the real rubyzip gem). On Spinel, this provides the
# standard rubyzip API over Spinel's bundled `packages/zlib` (`Zlib.raw_inflate`,
# `Zlib.raw_deflate`, `Zlib.crc32`) without C extensions.
require "zlib"

module RoundhouseZipIO
  def self.read_bytes(path)
    File.open(path, "rb") { |f| f.read }.to_s
  end

  def self.open_write(path)
    File.open(path, "wb")
  end
end

module Zip
  class Error < StandardError
  end

  class CompressionMethodError < Error
  end

  class EntryNameError < Error
  end

  module Binary
    def self.u16(buf, pos)
      buf.getbyte(pos) | (buf.getbyte(pos + 1) << 8)
    end

    def self.u32(buf, pos)
      buf.getbyte(pos) |
        (buf.getbyte(pos + 1) << 8) |
        (buf.getbyte(pos + 2) << 16) |
        (buf.getbyte(pos + 3) << 24)
    end

    def self.u64(buf, pos)
      u32(buf, pos) | (u32(buf, pos + 4) << 32)
    end

    def self.pack_u16(n)
      out = +"".b
      out << (n & 0xFF).chr
      out << ((n >> 8) & 0xFF).chr
      out
    end

    def self.pack_u32(n)
      out = +"".b
      out << (n & 0xFF).chr
      out << ((n >> 8) & 0xFF).chr
      out << ((n >> 16) & 0xFF).chr
      out << ((n >> 24) & 0xFF).chr
      out
    end
  end

  class EntryInputStream
    def initialize(data)
      @data = data
      @pos = 0
      @closed = false
    end

    def read(length = nil)
      return nil if @closed
      total = @data.bytesize
      if length.nil?
        if @pos >= total
          return ""
        end
        chunk = @data.byteslice(@pos, total - @pos)
        @pos = total
        return chunk.nil? ? "" : chunk
      end
      return nil if @pos >= total
      n = length.to_i
      return +"" if n <= 0
      rem = total - @pos
      take = n < rem ? n : rem
      chunk = @data.byteslice(@pos, take)
      @pos += take
      chunk
    end

    def eof?
      @pos >= @data.bytesize
    end

    def close
      @closed = true
      nil
    end

    def closed?
      @closed
    end
  end

  class Entry
    S_IFMT  = 0xF000
    S_IFLNK = 0xA000
    S_IFREG = 0x8000
    S_IFDIR = 0x4000

    attr_reader :name, :size, :compressed_size, :crc, :compression_method,
                :local_header_offset, :version_made_by, :external_attrs

    def initialize(archive_data, name, compression_method, crc, compressed_size, size, local_header_offset, version_made_by, external_attrs)
      @archive_data = archive_data
      @name = name
      @compression_method = compression_method
      @crc = crc
      @compressed_size = compressed_size
      @size = size
      @local_header_offset = local_header_offset
      @version_made_by = version_made_by
      @external_attrs = external_attrs
    end

    def to_s
      @name
    end

    def ftype
      host_os = (@version_made_by >> 8) & 0xFF
      if host_os == 3 || host_os == 19
        mode = (@external_attrs >> 16) & S_IFMT
        if mode == S_IFLNK
          return :symlink
        elsif mode == S_IFDIR
          return :directory
        elsif mode == S_IFREG
          return :file
        elsif mode != 0
          return :unknown
        end
      end
      @name.end_with?("/") ? :directory : :file
    end

    def directory?
      ftype == :directory || @name.end_with?("/")
    end

    def file?
      ftype == :file
    end

    def symlink?
      ftype == :symlink
    end

    def get_input_stream
      raw = extract_bytes
      stream = EntryInputStream.new(raw)
      return stream unless block_given?
      begin
        yield(stream)
      ensure
        stream.close
      end
    end

    private

    def extract_bytes
      buf = @archive_data
      off = @local_header_offset
      if off < 0 || off + 30 > buf.bytesize
        raise Zip::Error, "truncated local file header for #{@name}"
      end
      sig = Binary.u32(buf, off)
      if sig != 0x04034B50
        raise Zip::Error, "invalid local file header signature for #{@name}"
      end
      name_len = Binary.u16(buf, off + 26)
      extra_len = Binary.u16(buf, off + 28)
      data_off = off + 30 + name_len + extra_len
      if data_off + @compressed_size > buf.bytesize
        raise Zip::Error, "truncated entry data for #{@name}"
      end
      compressed = @compressed_size == 0 ? "" : buf.byteslice(data_off, @compressed_size).to_s

      plain = ""
      if @compression_method == 0
        plain = compressed
      elsif @compression_method == 8
        begin
          infl = Zlib::Inflate.new(-Zlib::MAX_WBITS)
          begin
            plain = infl.inflate(compressed)
          ensure
            infl.close
          end
        rescue StandardError => e
          raise Zip::Error, "inflate failed for #{@name}: #{e.message}"
        end
      else
        raise Zip::CompressionMethodError, "unsupported compression method #{@compression_method} for #{@name}"
      end

      if plain.bytesize != @size
        raise Zip::Error, "size mismatch for #{@name}: expected #{@size}, got #{plain.bytesize}"
      end
      actual_crc = Zlib.crc32(plain, 0) & 0xFFFFFFFF
      if actual_crc != (@crc & 0xFFFFFFFF)
        raise Zip::Error, "CRC mismatch for #{@name}"
      end
      plain
    end
  end

  class File
    EOCD_SIG = 0x06054B50
    CD_SIG   = 0x02014B50

    def self.open(path)
      zf = new(path)
      return zf unless block_given?
      begin
        yield(zf)
      ensure
        zf.close
      end
    end

    def initialize(path)
      @path = path.to_s
      @closed = false
      begin
        @data = RoundhouseZipIO.read_bytes(@path).to_s
      rescue StandardError => e
        raise Zip::Error, "cannot read zip #{@path}: #{e.message}"
      end
      @entries = Zip::File.parse_entries(@data)
    end

    def entries
      @entries
    end

    def each
      i = 0
      n = @entries.length
      while i < n
        yield @entries[i]
        i += 1
      end
      self
    end

    def find_entry(name)
      target = name.to_s
      i = 0
      n = @entries.length
      while i < n
        return @entries[i] if @entries[i].name == target
        i += 1
      end
      nil
    end

    def read(name)
      entry = find_entry(name)
      raise Zip::Error, "entry not found: #{name}" if entry.nil?
      entry.get_input_stream { |io| io.read }
    end

    def close
      @closed = true
      nil
    end

    def self.parse_entries(buf)
      total = buf.bytesize
      if total < 22
        raise Zip::Error, "zip file too short"
      end
      min_pos = total - 22 - 65535
      min_pos = 0 if min_pos < 0
      eocd = -1
      pos = total - 22
      while pos >= min_pos
        if buf.getbyte(pos) == 0x50 && Binary.u32(buf, pos) == EOCD_SIG
          comment_len = Binary.u16(buf, pos + 20)
          if pos + 22 + comment_len == total
            eocd = pos
            break
          end
        end
        pos -= 1
      end
      if eocd < 0
        raise Zip::Error, "end of central directory signature not found"
      end

      disk_num = Binary.u16(buf, eocd + 4)
      cd_disk = Binary.u16(buf, eocd + 6)
      if disk_num != 0 || cd_disk != 0
        raise Zip::Error, "multi-disk zip archives are not supported"
      end
      entry_count = Binary.u16(buf, eocd + 10)
      cd_size = Binary.u32(buf, eocd + 12)
      cd_offset = Binary.u32(buf, eocd + 16)
      if entry_count == 0xFFFF || cd_size == 0xFFFFFFFF || cd_offset == 0xFFFFFFFF
        raise Zip::Error, "ZIP64 archives are not supported"
      end
      if cd_offset + cd_size > eocd
        raise Zip::Error, "central directory exceeds archive bounds"
      end

      out = []
      cur = cd_offset
      i = 0
      while i < entry_count
        if cur + 46 > cd_offset + cd_size
          raise Zip::Error, "truncated central directory header"
        end
        if Binary.u32(buf, cur) != CD_SIG
          raise Zip::Error, "invalid central directory signature"
        end
        version_made_by = Binary.u16(buf, cur + 4)
        method = Binary.u16(buf, cur + 10)
        crc = Binary.u32(buf, cur + 16)
        comp_size = Binary.u32(buf, cur + 20)
        uncomp_size = Binary.u32(buf, cur + 24)
        name_len = Binary.u16(buf, cur + 28)
        extra_len = Binary.u16(buf, cur + 30)
        comment_len = Binary.u16(buf, cur + 32)
        ext_attrs = Binary.u32(buf, cur + 38)
        local_off = Binary.u32(buf, cur + 42)
        if cur + 46 + name_len + extra_len + comment_len > cd_offset + cd_size
          raise Zip::Error, "truncated central directory entry metadata"
        end
        if uncomp_size == 0xFFFFFFFF || comp_size == 0xFFFFFFFF || local_off == 0xFFFFFFFF
          ep = cur + 46 + name_len
          extra_end = ep + extra_len
          while ep + 4 <= extra_end
            tag = Binary.u16(buf, ep)
            sz = Binary.u16(buf, ep + 2)
            ep += 4
            break if ep + sz > extra_end
            if tag == 0x0001
              fp = ep
              if uncomp_size == 0xFFFFFFFF && fp + 8 <= ep + sz
                uncomp_size = Binary.u64(buf, fp)
                fp += 8
              end
              if comp_size == 0xFFFFFFFF && fp + 8 <= ep + sz
                comp_size = Binary.u64(buf, fp)
                fp += 8
              end
              if local_off == 0xFFFFFFFF && fp + 8 <= ep + sz
                local_off = Binary.u64(buf, fp)
                fp += 8
              end
              break
            end
            ep += sz
          end
        end
        name = buf.byteslice(cur + 46, name_len).to_s.dup.force_encoding("UTF-8")
        out << Entry.new(buf, name, method, crc, comp_size, uncomp_size, local_off, version_made_by, ext_attrs)
        cur += 46 + name_len + extra_len + comment_len
        i += 1
      end
      out
    end
  end

  class BufferIO
    def initialize(initial = nil)
      @buf = initial.nil? ? (+"".b) : initial.to_s.dup.b
      @pos = 0
      @closed = false
    end

    def write(chunk)
      s = chunk.to_s.b
      if @pos >= @buf.bytesize
        @buf << s
      else
        tail_at = @pos + s.bytesize
        tail = tail_at < @buf.bytesize ? @buf.byteslice(tail_at, @buf.bytesize - tail_at).to_s : "".b
        @buf = @buf.byteslice(0, @pos).to_s + s + tail
      end
      @pos += s.bytesize
      s.bytesize
    end

    def <<(chunk)
      write(chunk)
      self
    end

    def string
      @buf
    end

    def bytesize
      @buf.bytesize
    end

    def size
      @buf.bytesize
    end

    def pos
      @pos
    end

    def pos=(n)
      @pos = n.to_i
    end

    def rewind
      @pos = 0
      0
    end

    def eof?
      @pos >= @buf.bytesize
    end

    def read(length = nil)
      total = @buf.bytesize
      if length.nil?
        return "" if @pos >= total
        out = @buf.byteslice(@pos, total - @pos).to_s
        @pos = total
        return out
      end
      return nil if @pos >= total
      n = length.to_i
      return +"" if n <= 0
      rem = total - @pos
      take = n < rem ? n : rem
      out = @buf.byteslice(@pos, take).to_s
      @pos += take
      out
    end

    def close
      @closed = true
      nil
    end

    def closed?
      @closed
    end
  end

  class InputStream
    def self.open(filename_or_io, offset = 0)
      io = new(filename_or_io, offset)
      return io unless block_given?
      begin
        yield(io)
      ensure
        io.close
      end
    end

    def self.open_buffer(io_or_string, offset = 0)
      buf = io_or_string.is_a?(String) ? BufferIO.new(io_or_string) : io_or_string
      io = new(buf, offset)
      return io unless block_given?
      begin
        yield(io)
      ensure
        io.close
      end
    end

    def initialize(context, offset = 0)
      @closed = false
      @index = 0
      @current_stream = nil
      raw = if context.is_a?(BufferIO)
        context.string.dup.b
      elsif context.is_a?(String)
        begin
          RoundhouseZipIO.read_bytes(context).to_s.b
        rescue StandardError => e
          raise Zip::Error, "cannot read zip #{context}: #{e.message}"
        end
      else
        begin
          context.read.to_s.b
        rescue StandardError => e
          raise Zip::Error, "cannot read zip stream: #{e.message}"
        end
      end
      off = offset.to_i
      raw = raw.byteslice(off, raw.bytesize - off).to_s if off > 0 && off < raw.bytesize
      @entries = Zip::File.parse_entries(raw)
    end

    def get_next_entry
      raise Zip::Error, "input stream is closed" if @closed
      @current_stream.close unless @current_stream.nil?
      @current_stream = nil
      return nil if @index >= @entries.length
      entry = @entries[@index]
      @index += 1
      @current_stream = entry.get_input_stream
      entry
    end

    def read(length = nil)
      return nil if @closed || @current_stream.nil?
      @current_stream.read(length)
    end

    def eof?
      return true if @closed || @current_stream.nil?
      @current_stream.eof?
    end

    def rewind
      raise Zip::Error, "input stream is closed" if @closed
      @current_stream.close unless @current_stream.nil?
      @current_stream = nil
      @index = 0
      0
    end

    def close
      @current_stream.close unless @current_stream.nil?
      @current_stream = nil
      @closed = true
      nil
    end

    def closed?
      @closed
    end
  end

  class OutputEntryRecord
    attr_reader :name, :method, :crc, :comp_size, :uncomp_size, :local_offset

    def initialize(name, method, crc, comp_size, uncomp_size, local_offset)
      @name = name
      @method = method
      @crc = crc
      @comp_size = comp_size
      @uncomp_size = uncomp_size
      @local_offset = local_offset
    end
  end

  class OutputStream
    MAX_NON_ZIP64_ENTRIES = 0xFFFE

    def self.open(path)
      os = new(path)
      return os unless block_given?
      begin
        yield(os)
      ensure
        os.close
      end
    end

    def self.write_buffer(io = nil)
      target = io.nil? ? BufferIO.new : io
      os = new(target, true)
      if block_given?
        begin
          yield(os)
        ensure
          os.close
        end
      else
        os.close
      end
      if target.is_a?(BufferIO)
        target.rewind
      else
        begin
          target.rewind
        rescue NoMethodError
          nil
        end
      end
      target
    end

    def initialize(path, stream = false)
      if stream
        @path = ""
        @io = path
        @owns_io = false
      else
        @path = path.to_s
        @io = RoundhouseZipIO.open_write(@path)
        @owns_io = true
      end
      @offset = 0
      @records = []
      @current_name = nil
      @current_chunks = []
      @closed = false
    end

    def put_next_entry(entry_name)
      raise Zip::Error, "output stream is closed" if @closed
      flush_current_entry
      if @records.length >= MAX_NON_ZIP64_ENTRIES
        raise Zip::Error, "ZIP64 archives (>=65535 entries) are not supported by OutputStream"
      end
      @current_name = entry_name.to_s.dup
      @current_chunks = []
      nil
    end

    def write(chunk)
      raise Zip::Error, "output stream is closed" if @closed
      raise Zip::Error, "no current entry" if @current_name.nil?
      s = chunk.to_s.dup.b
      @current_chunks << s unless s.empty?
      s.bytesize
    end

    def <<(chunk)
      write(chunk)
      self
    end

    def close
      return nil if @closed
      begin
        flush_current_entry
        write_central_directory
      ensure
        @closed = true
        @io.close if @owns_io
      end
      nil
    end

    private

    def flush_current_entry
      return if @current_name.nil?
      name_bytes = @current_name.b
      plain = @current_chunks.join
      uncomp_size = plain.bytesize
      crc = Zlib.crc32(plain, 0) & 0xFFFFFFFF

      if uncomp_size == 0
        method = 0
        compressed = ""
      else
        method = 8
        defl = Zlib::Deflate.new(Zlib::DEFAULT_COMPRESSION, -Zlib::MAX_WBITS)
        begin
          compressed = defl.deflate(plain, Zlib::FINISH)
        ensure
          defl.close
        end
      end
      comp_size = compressed.bytesize
      local_offset = @offset
      if local_offset >= 0xFFFFFFFF || comp_size >= 0xFFFFFFFF || uncomp_size >= 0xFFFFFFFF
        raise Zip::Error, "ZIP64 archives (>=4 GiB) are not supported by OutputStream"
      end

      header = +"".b
      header << Binary.pack_u32(0x04034B50) # Local file header signature
      header << Binary.pack_u16(20)         # Version needed (2.0)
      header << Binary.pack_u16(0x0800)     # General purpose bit flag (UTF-8)
      header << Binary.pack_u16(method)     # Compression method
      header << Binary.pack_u16(0)          # Last mod time
      header << Binary.pack_u16(0x0021)     # Last mod date (1980-01-01)
      header << Binary.pack_u32(crc)
      header << Binary.pack_u32(comp_size)
      header << Binary.pack_u32(uncomp_size)
      header << Binary.pack_u16(name_bytes.bytesize)
      header << Binary.pack_u16(0)          # Extra field length
      header << name_bytes

      @io.write(header)
      @io.write(compressed) unless comp_size == 0
      @offset += header.bytesize + comp_size
      @records << OutputEntryRecord.new(name_bytes, method, crc, comp_size, uncomp_size, local_offset)
      @current_name = nil
      @current_chunks = []
    end

    def write_central_directory
      cd_offset = @offset
      cd_size = 0
      i = 0
      n = @records.length
      if n > MAX_NON_ZIP64_ENTRIES
        raise Zip::Error, "ZIP64 archives (>=65535 entries) are not supported by OutputStream"
      end
      if cd_offset >= 0xFFFFFFFF
        raise Zip::Error, "ZIP64 archives (>=4 GiB central directory offset) are not supported by OutputStream"
      end
      while i < n
        rec = @records[i]
        ext_attrs = rec.name.end_with?("/") ? (0x41ED << 16) : (0x81A4 << 16)
        entry = +"".b
        entry << Binary.pack_u32(0x02014B50) # Central file header signature
        entry << Binary.pack_u16((3 << 8) | 20) # Version made by: Unix, 2.0
        entry << Binary.pack_u16(20)         # Version needed
        entry << Binary.pack_u16(0x0800)     # UTF-8 flag
        entry << Binary.pack_u16(rec.method)
        entry << Binary.pack_u16(0)          # Time
        entry << Binary.pack_u16(0x0021)     # Date
        entry << Binary.pack_u32(rec.crc)
        entry << Binary.pack_u32(rec.comp_size)
        entry << Binary.pack_u32(rec.uncomp_size)
        entry << Binary.pack_u16(rec.name.bytesize)
        entry << Binary.pack_u16(0)          # Extra length
        entry << Binary.pack_u16(0)          # Comment length
        entry << Binary.pack_u16(0)          # Disk number
        entry << Binary.pack_u16(0)          # Internal attrs
        entry << Binary.pack_u32(ext_attrs)  # External attrs (Unix regular file / dir)
        entry << Binary.pack_u32(rec.local_offset)
        entry << rec.name.b
        @io.write(entry)
        cd_size += entry.bytesize
        i += 1
      end
      if cd_size >= 0xFFFFFFFF
        raise Zip::Error, "ZIP64 archives (>=4 GiB central directory) are not supported by OutputStream"
      end

      eocd = +"".b
      eocd << Binary.pack_u32(0x06054B50)
      eocd << Binary.pack_u16(0)
      eocd << Binary.pack_u16(0)
      eocd << Binary.pack_u16(n)
      eocd << Binary.pack_u16(n)
      eocd << Binary.pack_u32(cd_size)
      eocd << Binary.pack_u32(cd_offset)
      eocd << Binary.pack_u16(0)
      @io.write(eocd)
    end
  end
end
