use super::emit_and_run;

/// The streamables are variadic, as in turbo-rails, and name one stream together.
#[test]
fn broadcast_render_to_takes_several_streamables() {
    let run = emit_and_run::real_blog()
        .write(
            "app/models/announcer.rb",
            "class Announcer\n  def self.tell(html)\n    Turbo::StreamsChannel.broadcast_render_to(\"boards\", :page, html: html)\n  end\n\n  def self.tell_later(html)\n    Turbo::StreamsChannel.broadcast_render_later_to(\"boards\", :page, html: html)\n  end\nend\n",
        )
        .run_ruby(
            "Broadcasts.reset_log!\nAnnouncer.tell(\"<p>now</p>\")\nAnnouncer.tell_later(\"<p>later</p>\")\ngot = Broadcasts.log.map { |e| e[:stream] }\nraise got.inspect unless got == [\"boards:page\", \"boards:page\"]\nputs \"rendered\"\n",
        );
    run.assert_passes();
    assert!(run.stdout.contains("rendered"), "{}", run.stdout);
}
