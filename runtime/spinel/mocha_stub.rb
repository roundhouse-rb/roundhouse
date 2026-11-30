# frozen_string_literal: true
# A mocha stub or expectation on an APP method — the half of mocha
# `lower::mocha`'s table cannot hold a row for, because the method is
# the app's own (`Webhook#post`, `User#reset_remote_connections`), not a
# runtime constant's.
#
# The set of such stubs is closed at transpile time, so the lowering
# gives the METHOD the slot: a `MochaStub` parked on the instance
# (`user.__mocha_reset_remote_connections = MochaStub.expect(...)`, for
# `obj.expects(:m)`) or filed here under the method's name (for
# `Klass.any_instance.stubs(:m)`), and a guard prepended to the lowered
# method that asks for the stub first and, when one is in force, records
# the call, raises what the stub raises, and returns nil in place of the
# body — which is what mocha's replacement does. Same rewrite on every
# lane; the ruby family stops exercising the gem for these shapes and
# runs the slot every other target runs, the parity `lower::mocha` is
# for.
#
# Required by both production boots, because the guards it serves are in
# app code (with nothing filed, a guard finds nil and runs the real body);
# the test helper also clears the registry in setup and verifies every
# filed expectation in teardown — the same moment, and the same failure,
# as `mocha_verify`.
# What a guard raises for a call no live stub admits. Not a StandardError: like Mocha's own expectation error, an app's
# `rescue StandardError` must not swallow it and let the test pass.
class MochaUnexpectedInvocation < Exception
end

class MochaStub
  def initialize(name, expected)
    @name = name
    @expected = expected
    @seen = 0
    @raises = ""
    @generation = GENERATION[0]
    PENDING.push(self) if expected >= 0
  end

  # Filed in THIS test: `clear!` starts a new generation between tests,
  # so an answer slot (`MochaSlots`) skips what earlier tests filed
  # without each slot needing a clear of its own.
  def live?
    @generation == GENERATION[0]
  end

  # `stubs(:m)` — no count to meet.
  def self.stub(name)
    MochaStub.new(name, -1)
  end

  # `expects(:m)` (once), `.never` (0), `.times(n)`.
  def self.expect(name, expected)
    MochaStub.new(name, expected)
  end

  # A count link after `stubs`/`expects` (`.times(n)`, `.never`): the entry Mocha filed at `stubs`/`expects` takes
  # it, and a stub with a count becomes an expectation to verify.
  def expecting(expected)
    PENDING.push(self) if @expected < 0 && expected >= 0
    @expected = expected
    self
  end

  # `.raises(E)` — by class NAME; the lowered guard re-raises the
  # constant itself, one arm per class the chains named for that
  # method, so no name-to-class lookup happens here.
  def raising(class_name)
    @raises = class_name
    self
  end

  def raises
    @raises
  end

  # Whether one more invocation is within the count: a stub has none, `.once` allows one. A guard passes over an
  # entry that does not, as mocha does, to an older one or to its unexpected invocation.
  def allows?
    @expected < 0 || @seen < @expected
  end

  # `.never`: mocha rejects a call it matches, whatever older stub would answer.
  def never?
    @expected == 0
  end

  # The guard's first call: one more invocation seen.
  def record!
    @seen = @seen + 1
    nil
  end

  def verify!
    return nil if @expected < 0 || @seen == @expected
    raise "mocha: expected #{@name} #{@expected} time(s), got #{@seen}"
  end

  # `Klass.any_instance.stubs(:m)` — filed by "Klass#m"; the guard in
  # every instance's `m` reads it. Constants as settable holders, the
  # façade slots' idiom (`WebPush::STUB_ON`): a class-level ivar seeded
  # `[]` in one method and pushed in another read as an Integer array
  # on spinel, while a constant is typed by every use it has.
  ANY_INSTANCE = {}
  PENDING = []
  GENERATION = [0]

  def self.file_any_instance(name, stub)
    ANY_INSTANCE[name] = stub
    stub
  end

  def self.any_instance_for(name)
    ANY_INSTANCE.fetch(name, nil)
  end

  def self.pending_expectations
    PENDING
  end

  def self.clear!
    PENDING.clear
    ANY_INSTANCE.clear
    GENERATION[0] = GENERATION[0] + 1
    nil
  end

  def self.verify_all!
    i = 0
    while i < PENDING.length
      PENDING[i].verify!
      i = i + 1
    end
    PENDING.clear
    nil
  end
end
