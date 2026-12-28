//! A job payload's Time is read back in a program with a Time subclass that
//! defines `utc` (tzinfo's TimeWithOffset, which fugit brings in): Spinel sent
//! the plain Time's `utc` to the subclass and refused `parse_time`'s signature.

use super::emit_and_run;

const STAMP_TIME: &str = "class StampTime < Time\n  def mark\n    @mark = 1\n    self\n  end\n\n  def utc\n    super\n    @mark = nil\n    self\n  end\nend\n";

const SCRIPT: &str = r##"raise "stamp" unless StampTime.at(0).mark.utc.year == 1970
got = ActiveJob::Arguments.parse_time("2026-01-02T03:04:05.123456789+09:00")
raise got.inspect unless got.utc? && got.iso8601(9) == "2026-01-01T18:04:05.123456789Z"
puts "payload time passed"
"##;

#[test]
fn a_payload_time_reads_back_beside_a_time_subclass() {
    let run = emit_and_run::real_blog().write("app/models/stamp_time.rb", STAMP_TIME).run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("payload time passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_payload_time_reads_back_beside_a_time_subclass_on_spinel() {
    let run = emit_and_run::real_blog()
        .write("app/models/stamp_time.rb", STAMP_TIME)
        .run_spinel_slim(&["runtime/active_job", "runtime/active_job_serialization"], &format!("require \"securerandom\"\nrequire \"json\"\n{SCRIPT}"));
    run.assert_passes();
    assert!(run.stdout.contains("payload time passed"), "{}", run.stdout);
}
