//! The app behind the conditional module constant contract: a module whose
//! body only writes `EMPTY = "" unless defined?(EMPTY)` and nests a class
//! that reads it (no plain constant or method that would surface it anyway). Shared by the Ruby lane (emit_and_run) and the Spinel lane
//! (spinel_toolchain).

use super::emit_and_run;

pub const SCRIPT: &str = "raise \"module constant\" unless Kit::EMPTY == \"\" && Kit::Box.blank == \"\"\nputs \"probe passed\"\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write(
        "app/models/kit.rb",
        "module Kit\n  EMPTY = \"\" unless defined?(EMPTY)\n\n  class Box\n    def self.blank\n      EMPTY\n    end\n  end\nend\n",
    )
}
