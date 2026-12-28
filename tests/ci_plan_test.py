"""Routing boundaries and false-green checks, without GitHub or toolchains."""

import importlib.util
import json
import os
import re
import subprocess
import tempfile
import time
import unittest
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "ci_plan", Path(__file__).parents[1] / "scripts/ci-plan.py"
)
ci = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ci)


@contextmanager
def git_repository():
    env = os.environ.copy()
    for name in (
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_PREFIX",
    ):
        env.pop(name, None)
    with tempfile.TemporaryDirectory() as directory:
        # Resolved: macOS's temp dir is a symlink, and git reports the real path.
        root = Path(directory).resolve()

        def git(*args):
            return (
                subprocess.check_output(
                    ["git", "-C", directory, *args],
                    stderr=subprocess.DEVNULL,
                    env=env,
                )
                .decode()
                .strip()
            )

        git("init")
        git("config", "user.name", "CI test")
        git("config", "user.email", "test@example.invalid")
        # Not left on: `git commit` detaches `git maintenance run --auto`, which can still be writing .git/objects when the temporary directory is removed.
        git("config", "maintenance.auto", "false")
        git("config", "gc.auto", "0")
        previous = os.getcwd()
        try:
            os.chdir(root)
            # Direct planner calls and CLI subprocesses also see the clean env.
            with patch.dict(os.environ, env, clear=True):
                yield root, git
        finally:
            os.chdir(previous)


class UntypedKeyConversionCoverage(unittest.TestCase):
    def test_key_conversion_lowering_and_helpers_run_the_native_suite(self):
        for path in [
            "src/lower/symbolize_keys.rs",
            "src/lower/config_reader.rs",
            "src/lower/mod.rs",
            "runtime/ruby/active_support_ext.rb",
            "tests/untyped_key_conversion.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("untyped_key_conversion", plan["spinel_tests"])

    def test_deep_transform_lowering_and_helpers_run_the_native_suite(self):
        for path in [
            "src/lower/symbolize_keys.rs",
            "runtime/ruby/active_support_ext.rb",
            "tests/hash_deep_transform.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("hash_deep_transform", plan["spinel_tests"])


class EncryptsRefusalCoverage(unittest.TestCase):
    def test_model_encryption_refusal_runs_in_the_unit_floor(self):
        # These are CLI emission checks; they do not require native compilation.
        for path in [
            "tests/model_encrypts_refusal.rs",
            "src/lower/model_to_library/mod.rs",
            "src/analyze/diagnostics.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("unit", plan["jobs"])
                self.assertIn("build-roundhouse", plan["jobs"])


class KernelMethodShadowingCoverage(unittest.TestCase):
    def test_bare_call_lookup_keeps_its_native_signature_contract(self):
        for path in ["src/analyze/mod.rs", "src/analyze/body/mod.rs", "src/analyze/body/send.rs", "tests/kernel_method_shadowing.rs"]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("kernel_method_shadowing", plan["spinel_tests"])


class PublicationBoundary(unittest.TestCase):
    def test_rbs_writer_paths_run_the_qualified_name_contracts(self):
        for path in (
            "src/emit/ruby/rbs.rs",
            "src/emit/ruby/library.rs",
            "src/rbs.rs",
            "src/ingest/sorbet_sig.rs",
            "src/app.rs",
            "src/ingest/app.rs",
            "tests/qualified_constant_rbs.rs",
        ):
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("qualified_constant_rbs", plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("unit", plan["jobs"])

    def test_scheduled_full_on_canonical_main_may_publish(self):
        for event in ("schedule", "workflow_dispatch"):
            with self.subTest(event=event):
                self.assertTrue(
                    ci.publication_caller_allowed(
                        ci.CANONICAL_REPOSITORY, "refs/heads/main", event
                    )
                )

    def test_forks_retired_name_topic_branches_and_pr_events_cannot_publish(self):
        for repository, ref, event in [
            ("Shopify/roundhouse", "refs/heads/main", "schedule"),
            ("thomasklemm/roundhouse", "refs/heads/main", "workflow_dispatch"),
            ("rubys/roundhouse", "refs/heads/main", "schedule"),
            ("rubys/roundhouse", "refs/heads/main", "workflow_dispatch"),
            ("roundhouse-rb/roundhouse", "refs/heads/topic", "schedule"),
            ("roundhouse-rb/roundhouse", "refs/heads/main", "push"),
            ("roundhouse-rb/roundhouse", "refs/heads/main", "pull_request"),
        ]:
            with self.subTest(repository=repository, ref=ref, event=event):
                self.assertFalse(
                    ci.publication_caller_allowed(repository, ref, event)
                )

    def test_plan_entrypoint_publish_requires_canonical_full_caller(self):
        with git_repository() as (root, git):
            (root / "README.md").write_text("base\n")
            git("add", ".")
            git("commit", "-m", "base")
            head = git("rev-parse", "HEAD")
            event_path = root / "event.json"
            event_path.write_text("{}")
            base_env = {
                **os.environ,
                "GITHUB_EVENT_PATH": str(event_path),
                "GITHUB_EVENT_NAME": "schedule",
                "GITHUB_REF": "refs/heads/main",
                "GITHUB_SHA": head,
                "GITHUB_OUTPUT": os.devnull,
                "CI_FULL": "true",
                "CI_PUBLISH": "true",
                "CI_SPINEL_REVISION": "a" * 40,
            }
            ok = subprocess.run(
                ["python3", "-B", ci.__file__, "plan"],
                env={**base_env, "GITHUB_REPOSITORY": ci.CANONICAL_REPOSITORY},
                capture_output=True,
                text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stderr)
            denied = subprocess.run(
                ["python3", "-B", ci.__file__, "plan"],
                env={**base_env, "GITHUB_REPOSITORY": "rubys/roundhouse"},
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(denied.returncode, 0)
            self.assertIn(
                "publication is only allowed by canonical main's full caller",
                denied.stderr,
            )


class Routing(unittest.TestCase):
    def test_container_class_values_run_generated_sidecars_natively(self):
        for path in ["src/analyze/mod.rs", "src/analyze/body/mod.rs", "tests/class_object_container_rbs.rs"]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("class_object_container_rbs", plan["spinel_tests"])

    def test_class_object_return_analysis_runs_generated_sidecars_natively(self):
        for path in ["src/analyze/mod.rs", "tests/class_object_return_rbs.rs"]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("class_object_return_rbs", plan["spinel_tests"])

    def test_chunked_body_sources_select_both_native_lanes(self):
        for path in [
            "runtime/spinel/tep/chunked_body.rb", "runtime/spinel/tep/request.rb",
            "runtime/spinel/tep/parser.rb", "runtime/spinel/tep/net.rb", "runtime/spinel/tep/tep.rb",
            "runtime/spinel/tep/server.rb", "runtime/spinel/tep/server_threaded.rb",
            "runtime/spinel/tep/server_scheduled.rb", "tests/tep_server_harness.rb",
            "runtime/spinel/tep/tep_core.rb", "tests/spinel_body_pause.rs", "tests/spinel_body_pause.rb",
            "tests/spinel_chunked_body.rs", "tests/spinel_chunked_body.rb",
            "tests/spinel_chunked_body_native.rb", "tests/spinel_chunked_body_native_check.rb",
            "tests/spinel_chunked_body_app_check.rb",
            "tests/spinel_chunked_body_io.rb",
            "tests/spinel_toolchain/chunked_body.rs",
            "tests/spinel_chunked_body_puma.rb", "tests/spinel_chunked_body_work.rb",
            "tests/support/server_check_io.rb",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("spinel-toolchain", plan["jobs"])
                self.assertIn("spinel_chunked_body", plan["spinel_tests"])

    def test_stream_error_sources_select_the_native_suite(self):
        for path in [
            "runtime/spinel/tep/server.rb", "runtime/spinel/tep/server_threaded.rb",
            "runtime/spinel/tep/server_scheduled.rb", "runtime/spinel/tep/streamer.rb",
            "tests/spinel_stream_error.rs", "tests/spinel_stream_error.rb",
            "tests/spinel_stream_error_native.rb", "tests/spinel_stream_error_native_check.rb",
            "tests/spinel_stream_error_puma.rb",
            "tests/spinel_stream_error_io.rb", "tests/support/server_check_io.rb",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("spinel_stream_error", plan["spinel_tests"])

    def test_module_self_value_analysis_runs_generated_sidecars_natively(self):
        for path in ["src/analyze/mod.rs", "src/analyze/body/mod.rs", "tests/module_self_argument_rbs.rs"]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("module_self_argument_rbs", plan["spinel_tests"])

    def test_json_defaults_readers_run_the_native_response_contract(self):
        for path in ("src/ingest/public_file_server_config.rs", "src/ingest/json_response_config.rs"):
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-build", plan["jobs"])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("render_json_encoder_spinel", plan["spinel_tests"])

    def test_shared_controller_base_runs_every_extra_language(self):
        for suffix in ("rb", "rbs"):
            with self.subTest(suffix=suffix):
                plan = ci.select([f"runtime/ruby/action_controller/base.{suffix}"])
                self.assertIn("compare-extra", plan["jobs"])
                self.assertEqual(plan["extra_compare"], ci.EXTRA_COMPARE_TARGETS)
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("render_json_encoder_spinel", plan["spinel_tests"])

    def test_websocket_lifecycle_sources_and_helpers_run_the_native_suite(self):
        for path in [
            "runtime/spinel/tep/net.rb", "runtime/spinel/tep/server_threaded.rb",
            "runtime/spinel/tep/websocket.rb", "runtime/spinel/tep/websocket/connection.rb",
            "runtime/spinel/tep/websocket/driver.rb", "tests/spinel_websocket_lifecycle.rs",
            "tests/spinel_websocket_lifecycle_native.rb", "tests/spinel_websocket_lifecycle_cruby.rb",
            "tests/spinel_websocket_lifecycle_rails.rb",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("spinel_websocket_lifecycle", plan["spinel_tests"])

    def extras(self, plan):
        return set(plan["jobs"]) - set(ci.BASE)

    def test_general_analysis_and_lowering_retain_base(self):
        plan = ci.select(["src/analyze/call.rs", "src/lower/rails.rs"])
        self.assertEqual(plan["jobs"], ci.BASE)
        self.assertEqual(plan["archives"], [])
        self.assertNotIn("compare", plan["jobs"])
        self.assertNotIn("browser-smoke-typescript", plan["jobs"])
        self.assertNotIn("compare-extra", plan["jobs"])

    def test_a_pull_request_changing_shared_code_compiles_the_strict_targets(self):
        for path in ["runtime/ruby/active_record.rb", "runtime/ruby/active_record.rbs", "src/lower/rails.rs"]:
            with self.subTest(path=path):
                plan = ci.select([path], pull_request=True)
                self.assertEqual(plan["strict_compile"], ci.STRICT_COMPILE_TARGETS)
                self.assertIn("strict-compile", plan["required"])
                push = ci.select([path])
                self.assertEqual(push["strict_compile"], [])
                self.assertNotIn("strict-compile", push["jobs"])
        for path in ["src/analyze/call.rs", "runtime/spinel/net_http.rb", "docs/ci/README.md"]:
            with self.subTest(path=path):
                self.assertNotIn("strict-compile", ci.select([path], pull_request=True)["jobs"])

    def test_strict_compile_leaves_out_only_what_a_required_job_builds(self):
        plan = ci.select(["src/lower/rails.rs", "src/emit/rust.rs"], pull_request=True)
        self.assertEqual(plan["compare"], ["rust"])
        self.assertEqual(plan["strict_compile"], ["swift", "elixir"])
        full = ci.select(["src/lower/rails.rs"], full=True, pull_request=True)
        self.assertEqual(full["strict_compile"], ["swift", "elixir"])
        # compare-extra builds Swift and Elixir here, but is advisory.
        extras = ci.select(["runtime/ruby/action_controller/base.rb"], pull_request=True)
        self.assertIn("compare-extra", extras["advisory"])
        self.assertEqual(extras["strict_compile"], ci.STRICT_COMPILE_TARGETS)
        self.assertIn("strict-compile", extras["required"])

    def test_a_failed_strict_compile_fails_the_summary(self):
        plan = ci.select(["src/lower/rails.rs"], pull_request=True)
        needs = {job: {"result": "success"} for job in [*plan["jobs"], "plan", "compact-required"]}
        self.assertEqual(ci.check_results(plan, needs)[0], [])
        needs["strict-compile"]["result"] = "failure"
        self.assertTrue(any("strict-compile" in f for f in ci.check_results(plan, needs)[0]))

    def test_writebook_inventory_is_not_selected_by_paths_or_full_validation(self):
        for paths, options in [
            (["tests/writebook.rs"], {}),
            (["tests/fixtures/writebook-inventory.json"], {}),
            (["src/project.rs"], {"project_scope": "interpreted"}),
            ([], {"full": True}),
        ]:
            with self.subTest(paths=paths, options=options):
                self.assertNotIn(
                    "writebook-inventory", ci.select(paths, **options)["jobs"]
                )

    def test_ruby_floor_omits_rust_typescript_until_those_owners_change(self):
        self.assertEqual(
            ci.BASE,
            [
                "generate-fixture",
                "unit-build",
                "unit",
                "build-roundhouse",
                "store-check",
                "compare-ruby",
                "compare-ruby-next",
                "campfire-conformance",
                "writebook-conformance",
                "campfire-compare",
            ],
        )
        rust = ci.select(["src/emit/rust.rs"])
        self.assertIn("compare", rust["jobs"])
        self.assertNotIn("browser-smoke-typescript", rust["jobs"])
        typescript = ci.select(["src/emit/typescript.rs"])
        self.assertIn("compare", typescript["jobs"])
        self.assertIn("browser-smoke-typescript", typescript["jobs"])
        wasm = ci.select(["wasm/lib/driver.mjs"])
        self.assertIn("browser-smoke-typescript", wasm["jobs"])
        self.assertNotIn("compare", wasm["jobs"])

    def test_docs_renderer_builds_alone_and_other_docs_wait_for_publication(self):
        # The renderer and Progress check offline, without the site, WASM or browsers.
        for path in ["docs-site/_config.yml", "docs-site/_plugins/repo_docs.rb", "docs-site/progress/index.html"]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("docs-site", plan["jobs"])
                self.assertFalse(plan["site"])
                self.assertFalse(plan["wasm"])
                self.assertNotIn("build-site", plan["jobs"])
        # The guide still rebuilds the site, as before; the docs build isn't added to it.
        guide = ci.select(["docs/guide/install.md"])
        self.assertTrue(guide["site"])
        self.assertNotIn("docs-site", guide["jobs"])
        # Other published docs, and ordinary changes, select neither.
        for path in ["docs/pipeline/runtime.md", "RELEASES.md", "docs/roda-sequel-plan.md", "src/emit/ruby.rs", "site/index.html"]:
            with self.subTest(path=path):
                self.assertNotIn("docs-site", ci.select([path])["jobs"])
        # Full validation doesn't add it: shared-code merges run full mode, and
        # publication already renders the docs in assemble-site.
        self.assertNotIn("docs-site", ci.select([], full=True)["jobs"])
        self.assertNotIn("docs-site", ci.select([], full=True, publish=True)["jobs"])

    def test_shared_emitters_select_cross_target_full_coverage(self):
        for path in [
            "src/emit/shared/schema_sql.rs",
            "src/emit/shared/ops.rs",
            "src/emit/shared/mod.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertEqual(
                    plan["extra_compare"],
                    ["crystal", "kotlin", "swift", "csharp", "go", "elixir", "python"],
                )
                self.assertEqual(plan["smoke"], ["rust", "typescript", "ruby", "jruby"])
                self.assertEqual(plan["smoke_extra"], list(ci.EXTRA_COMPARE_TARGETS))
                self.assertTrue(plan["extras_advisory"])
                self.assertTrue(plan["site"])
                self.assertTrue(plan["wasm"])
                self.assertTrue(set(ci.SPINEL).issubset(plan["jobs"]))
                self.assertNotIn("writebook-inventory", plan["jobs"])
                self.assertIn("archive-results", plan["jobs"])
                self.assertNotIn("archive-results", plan["required"])
                self.assertNotIn("compare-extra", plan["required"])
                self.assertNotIn("smoke-extra", plan["required"])

    def test_native_only_test_selects_core_without_archives_or_campfire(self):
        plan = ci.select(["tests/spinel_toolchain.rs"])
        self.assertEqual(self.extras(plan), set(ci.CORE))
        self.assertEqual(plan["spinel_tests"], [])
        self.assertEqual(plan["archives"], [])
        self.assertFalse(
            any("campfire" in job for job in plan["jobs"] if job not in ci.BASE)
        )

    def test_solid_queue_durability_inputs_select_the_native_contract(self):
        for path in [
            "src/ingest/app.rs",
            "src/lower/job_payload.rs",
            "src/lower/job_class_side.rs",
            "runtime/spinel/solid_queue_runner.rb",
            "tests/support/solid_queue_worker.rs",
            "tests/solid_queue_durability.rs",
            "tests/solid_queue_durability/oracle.rb",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("solid_queue_durability", plan["spinel_tests"])
                self.assertIn("unit", plan["jobs"])

    def test_solid_queue_schema_selection_keeps_its_ruby_execution_coverage(self):
        for path in [
            "src/ingest/app.rs",
            "tests/solid_queue_schema.rs",
            "tests/emit_and_run/solid_queue_worker.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("unit-build", plan["jobs"])
                self.assertIn("unit", plan["jobs"])
                self.assertIn("compare-ruby", plan["jobs"])

    def test_sidekiq_live_runs_only_when_the_push_or_its_client_changes(self):
        for path in [
            "runtime/spinel/sidekiq_push.rb",
            "runtime/spinel/sidekiq/sidekiq_redis.rb",
            "runtime/ruby/active_job.rb",
            "tests/sidekiq_push_live.rs",
            "tests/sidekiq_push_live/reader.rb",
            "runtime/spinel/sidekiq/redis_cable.rb",
            "tests/redis_cable_live/driver.rb",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("sidekiq-live", plan["jobs"])
                self.assertIn("spinel-build", plan["jobs"])
                self.assertIn("sidekiq-live", plan["advisory"])
                self.assertNotIn("sidekiq-live", plan["required"])
        for path in ["runtime/spinel/sidekiq_redis.rb", "runtime/spinel/db.rb", "src/ingest/app.rs"]:
            with self.subTest(path=path):
                self.assertNotIn("sidekiq-live", ci.select([path])["jobs"])
        self.assertIn("sidekiq-live", ci.select([], full=True)["jobs"])
        # Demoted out of the bulk SPINEL / spinel_lane suite.
        self.assertNotIn("sidekiq-live", ci.SPINEL)
        self.assertNotIn("sidekiq-live", ci.select([], spinel_lane=True)["jobs"])

    def test_the_probes_of_typescript_and_go_run_in_full_and_when_they_change(self):
        for path in ["tests/differential_probes.rs", "tests/differential_probes/go.ledger", "tests/support/differential_probes.rs"]:
            with self.subTest(path=path):
                self.assertIn("differential-probes", ci.select([path])["jobs"])
        self.assertNotIn("differential-probes", ci.select(["src/analyze/mod.rs"])["jobs"])
        full = ci.select([], full=True)
        self.assertIn("differential-probes", full["jobs"])
        self.assertIn("differential-probes", full["advisory"])
        self.assertNotIn("differential-probes", full["required"])

    def test_campfire_smoke_is_path_or_full_not_bulk_spinel(self):
        self.assertNotIn("campfire-smoke", ci.SPINEL)
        self.assertIn("campfire-archive-build", ci.SPINEL)
        self.assertIn("campfire-smoke-docker", ci.SPINEL)
        self.assertEqual(ci.SPINEL_FULL_OR_PATH, ("campfire-smoke", "sidekiq-live"))
        lane = ci.select([], spinel_lane=True)
        self.assertNotIn("campfire-smoke", lane["jobs"])
        self.assertIn("campfire-smoke-docker", lane["jobs"])
        full = ci.select([], full=True)
        self.assertIn("campfire-smoke", full["jobs"])
        self.assertIn("campfire-smoke", full["advisory"])
        self.assertIn("campfire-smoke", ci.select(["scripts/build-campfire-archive"])["jobs"])

    def test_shared_runtime_rb_and_rbs_select_framework_native_coverage(self):
        for path in ["runtime/ruby/active_record.rb", "runtime/ruby/test/model.rbs"]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertEqual(
                    self.extras(plan), set(ci.CORE) | {"spinel-framework"}
                )
                self.assertEqual(plan["spinel_tests"], ["framework_tests_spinel"])
                self.assertEqual(plan["archives"], [])

    def test_missing_plan_output_fails_gates_without_crashing(self):
        with (
            patch.dict(os.environ, {"CI_PLAN": "", "CI_NEEDS": "{}"}, clear=False),
            patch("sys.argv", ["ci-plan.py", "compact-gate"]),
            patch.object(ci, "write_outputs") as output,
        ):
            self.assertEqual(ci.main(), 1)
        self.assertEqual(output.call_args.args[0]["complete"], False)
        with (
            patch.dict(os.environ, {"CI_PLAN": "", "CI_NEEDS": "{}"}, clear=False),
            patch("sys.argv", ["ci-plan.py", "gate"]),
            patch.object(ci, "write_outputs") as output,
        ):
            self.assertEqual(ci.main(), 1)
        self.assertEqual(output.call_args.args[0]["complete"], False)

    def test_spinel_lane_skips_other_languages(self):
        plan = ci.select(
            ["src/emit/go.rs", "wasm/lib/driver.mjs"],
            spinel_lane=True,
        )
        self.assertEqual(plan["jobs"], ci.SPINEL_LANE)
        self.assertEqual(plan["extra_compare"], [])
        self.assertEqual(plan["smoke"], [])
        self.assertFalse(plan["wasm"])
        self.assertFalse(plan["site"])
        self.assertTrue(plan["spinel"])
        self.assertEqual(plan["spinel_tests"], ci.SPINEL_TESTS)
        self.assertTrue(set(ci.SPINEL).issubset(plan["jobs"]))
        self.assertNotIn("compare-extra", plan["jobs"])
        self.assertNotIn("compare-jruby", plan["jobs"])
        self.assertNotIn("build-wasm", plan["jobs"])
        self.assertIn("generated_columns_spinel", plan["spinel_tests"])

    def test_openssl_registration_inputs_select_native_contract(self):
        for path in [
            "src/analyze/registry/stdlib.rs", "src/analyze/registry/library.rs", "src/project.rs",
            "tests/openssl_registrations.rs", "tests/support/openssl_registrations.rb",
            "tests/support/cipher_registrations.rb", "runtime/spinel/message_digest.rb",
        ]:
            with self.subTest(path=path):
                self.assertIn("openssl_registrations", ci.select([path])["spinel_tests"])
        self.assertIn("openssl_registrations", ci.select([], full=True)["spinel_tests"])

    def test_did_you_mean_inputs_select_the_native_contract(self):
        for path in [
            "src/ingest/settled_conditionals.rs",
            "src/lower/defined_const_fold.rs",
            "src/analyze/body/const_resolution/mod.rs",
            "src/analyze/body/mod.rs",
            "src/analyze/registry/stdlib.rs",
            "src/gems.rs",
            "src/project.rs",
            "tests/did_you_mean.rs",
            "tests/stdlib_gem_fates.rs",
            "tests/did_you_mean/suggest_message.rb",
        ]:
            with self.subTest(path=path):
                self.assertIn("did_you_mean", ci.select([path])["spinel_tests"])
        self.assertIn("did_you_mean", ci.select([], full=True)["spinel_tests"])

    def test_net_http_exception_inputs_select_native_contract(self):
        for path in [
            "src/analyze/registry/stdlib.rs", "src/project.rs",
            "tests/net_http_exceptions.rs", "tests/net_http_patch.rs",
            "tests/emit_and_run/net_http_patch.rs",
        ]:
            with self.subTest(path=path):
                self.assertIn("net_http_exceptions", ci.select([path])["spinel_tests"])
        self.assertIn("net_http_exceptions", ci.select([], full=True)["spinel_tests"])

    def test_campfire_latest_is_not_planned(self):
        # Dropped: tip drift against once-campfire main is not a standing job.
        self.assertNotIn("campfire-latest", ci.SPINEL_LANE)
        self.assertNotIn("campfire-latest", ci.ADVISORY)
        self.assertNotIn("campfire-latest", ci.BASE)
        self.assertNotIn("campfire-latest", ci.PUBLICATION)
        for plan in (
            ci.select([], spinel_lane=True),
            ci.select([], full=True),
            ci.select(["README.md"]),
            ci.select(["runtime/spinel/db.rb"]),
            ci.select(["src/emit/go.rs"]),
        ):
            self.assertNotIn("campfire-latest", plan["jobs"])

    def test_spinel_compact_gate_only_requires_publication_floor(self):
        plan = ci.select([], spinel_lane=True)
        needs = {
            "plan": {"result": "success"},
            "generate-fixture": {"result": "success"},
            "unit-build": {"result": "success"},
            "unit": {"result": "success"},
            "build-roundhouse": {"result": "success"},
            "store-check": {"result": "success"},
            "compare-ruby": {"result": "success"},
            "compare-ruby-next": {"result": "success"},
            "campfire-conformance": {"result": "success"},
            "writebook-conformance": {"result": "success"},
            "campfire-compare": {"result": "success"},
            "compare": {"result": "skipped"},
            "browser-smoke-typescript": {"result": "skipped"},
        }
        self.assertEqual(ci.check_results(plan, needs, compact=True), ([], True))
        # Non-compact still needs the Spinel required set + compact-required.
        needs["compact-required"] = {"result": "success"}
        for job in plan["required"]:
            needs.setdefault(job, {"result": "success"})
        for job in plan["jobs"]:
            needs.setdefault(job, {"result": "success", "outputs": {"execution": "success"}})
        # Advisory Spinel GC matrix needs per-mode outputs when present.
        if "campfire-spinel-compare" in plan["jobs"]:
            needs["campfire-spinel-compare"] = {
                "result": "success",
                "outputs": {
                    "default": "success",
                    "minor-gc": "success",
                    "verify-gen": "success",
                },
            }
        self.assertEqual(ci.check_results(plan, needs, compact=False)[0], [])

    def test_full_overrides_spinel_without_enabling_publication(self):
        plan = ci.select(["README.md"], spinel_lane=True, full=True)
        self.assertEqual(plan["smoke"], ["rust", "typescript", "ruby", "jruby"])
        self.assertEqual(plan["smoke_extra"], list(ci.EXTRA_COMPARE_TARGETS))
        self.assertTrue(plan["extras_advisory"])
        self.assertTrue(plan["site"])
        self.assertTrue(plan["wasm"])
        self.assertTrue(set(ci.SPINEL).issubset(plan["jobs"]))
        self.assertIn("build-roundhouse", plan["required"])
        self.assertIn("archive-results", plan["jobs"])
        self.assertNotIn("archive-results", plan["required"])
        self.assertNotIn("assemble-site", plan["jobs"])

    def test_canonical_main_push_uses_path_ownership_not_always_on_spinel(self):
        # Unrelated / non-Spinel main merges stay on the Ruby floor (+ path
        # owners). The broad Spinel suite is Full / unknown-input / focus.
        main = {"GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/main"}
        floor = self.run_planner(
            {"before": "0" * 40},
            main,
            {"return_value": (["README.md"], None)},
        )["plan"]
        self.assertEqual(floor["jobs"], list(ci.BASE))
        self.assertFalse(any(job in floor["jobs"] for job in ci.SPINEL))

        go = self.run_planner(
            {"before": "0" * 40},
            main,
            {"return_value": (["src/emit/go.rs"], None)},
        )["plan"]
        self.assertIn("compare-extra", go["jobs"])
        self.assertEqual(go["extra_compare"], ["go"])
        self.assertFalse(any(job in go["jobs"] for job in ci.SPINEL))

        spinel = self.run_planner(
            {"before": "0" * 40},
            main,
            {"return_value": (["runtime/spinel/db.rb"], None)},
        )["plan"]
        self.assertTrue(spinel["spinel"])
        self.assertIn("spinel-build", spinel["jobs"])
        self.assertIn("spinel-toolchain", spinel["jobs"])
        self.assertIn("spinel-framework", spinel["jobs"])
        # Path-owned Spinel is not the always-on SPINEL_LANE.
        self.assertNotEqual(spinel["jobs"], ci.SPINEL_LANE)

    def run_planner(self, event_body, env, changed):
        with tempfile.TemporaryDirectory() as directory:
            event = Path(directory) / "event.json"
            event.write_text(json.dumps(event_body))
            env = {
                "GITHUB_EVENT_PATH": str(event),
                "GITHUB_SHA": "1" * 40,
                "CI_SPINEL_REVISION": "2" * 40,
                **env,
            }
            with (
                patch.dict(os.environ, env, clear=True),
                patch("sys.argv", ["ci-plan.py", "plan"]),
                patch.object(ci, "changed_inputs", **changed),
                patch.object(ci.subprocess, "check_output", return_value="3" * 40 + "\n"),
                patch.object(ci, "write_outputs") as output,
            ):
                self.assertEqual(ci.main(), 0)
            return output.call_args.args[0]

    def test_the_plan_hands_the_shards_their_cpu_seconds(self):
        main = {"GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/main"}
        changed = {"return_value": (["README.md"], None)}
        recorded = {"toolchain": {"a": 300}, "toolchain_cpu": {"a": 900}, "framework": {"b": 40}}
        outputs = self.run_planner({"before": "0" * 40}, {**main, "CI_SPINEL_TIMINGS": json.dumps(recorded)}, changed)
        self.assertEqual(outputs["spinel-timings"], recorded)
        outputs = self.run_planner({"before": "0" * 40}, {**main, "CI_SPINEL_TIMINGS": json.dumps({"toolchain": {"a": 300}})}, changed)
        self.assertEqual(outputs["spinel-timings"], {"framework": {}, "toolchain": {"a": 300}})

    def test_full_input_on_main_still_selects_every_sdk(self):
        with tempfile.TemporaryDirectory() as directory:
            event = Path(directory) / "event.json"
            event.write_text(json.dumps({"before": "0" * 40}))
            env = {
                "GITHUB_EVENT_PATH": str(event),
                "GITHUB_EVENT_NAME": "push",
                "GITHUB_SHA": "1" * 40,
                "GITHUB_REF": "refs/heads/main",
                "CI_FULL": "true",
                "CI_SPINEL_REVISION": "2" * 40,
            }
            with (
                patch.dict(os.environ, env, clear=True),
                patch("sys.argv", ["ci-plan.py", "plan"]),
                patch.object(ci, "changed_inputs", return_value=(["README.md"], None)),
                patch.object(ci, "write_outputs") as output,
            ):
                self.assertEqual(ci.main(), 0)
            plan = output.call_args.args[0]["plan"]
            self.assertEqual(plan["smoke"], ["rust", "typescript", "ruby", "jruby"])
            self.assertEqual(plan["smoke_extra"], list(ci.EXTRA_COMPARE_TARGETS))
            self.assertTrue(plan["extras_advisory"])
            self.assertTrue(plan["wasm"])
            self.assertIn("compare-extra", plan["jobs"])
            self.assertTrue(set(ci.SPINEL).issubset(plan["jobs"]))

    def test_a_ci_full_marker_line_on_a_main_push_plans_full(self):
        main = {"GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/main"}
        changed = {"return_value": (["src/emit/go.rs"], None)}
        # The marker on an earlier commit of a multi-commit push counts.
        event = {
            "before": "0" * 40,
            "commits": [
                {"id": "a" * 40, "message": "Fix a lowering\n\n[ci full]\n\nCo-Authored-By: x"},
                {"id": "b" * 40, "message": "Follow-up"},
            ],
        }
        plan = self.run_planner(event, main, changed)["plan"]
        self.assertIn("compare-extra", plan["jobs"])
        self.assertEqual(plan["smoke_extra"], list(ci.EXTRA_COMPARE_TARGETS))
        self.assertTrue(plan["extras_advisory"])
        self.assertTrue(set(ci.SPINEL).issubset(plan["jobs"]))
        self.assertIn(f"[ci full] in commit {'a' * 12}", plan["reasons"])

    def test_a_ci_full_marker_must_be_a_line_of_its_own(self):
        main = {"GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/main"}
        changed = {"return_value": (["src/emit/go.rs"], None)}
        for message in (
            "Add the [ci full] marker",
            "Document it\n\nA line reading `[ci full]` asks for full validation.",
            "[ci full] in the subject",
        ):
            event = {"before": "0" * 40, "head_commit": {"id": "c" * 40, "message": message}}
            plan = self.run_planner(event, main, changed)["plan"]
            # Not a Full marker → path ownership only (go), not SPINEL_LANE.
            self.assertIn("compare-extra", plan["jobs"], message)
            self.assertEqual(plan["extra_compare"], ["go"], message)
            self.assertFalse(any(job in plan["jobs"] for job in ci.SPINEL), message)
            self.assertNotEqual(plan["jobs"], ci.SPINEL_LANE, message)

    def test_a_ci_full_marker_is_ignored_off_a_main_push(self):
        message = {"id": "d" * 40, "message": "Fix\n\n[ci full]\n"}
        pr = {
            "pull_request": {"number": 1, "labels": [], "draft": False},
            "commits": [message],
            "head_commit": message,
        }
        outputs = self.run_planner(
            pr,
            {"GITHUB_EVENT_NAME": "pull_request", "GITHUB_REF": "refs/pull/1/merge"},
            {"return_value": (["src/emit/go.rs"], None)},
        )
        self.assertFalse(outputs["plan"]["wasm"])
        self.assertEqual(outputs["plan"]["smoke_extra"], ["go"])
        branch = self.run_planner(
            {"before": "0" * 40, "commits": [message]},
            {"GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/heads/topic"},
            {"return_value": (["src/emit/go.rs"], None)},
        )
        self.assertFalse(branch["plan"]["wasm"])
        self.assertEqual(branch["plan"]["smoke_extra"], ["go"])

    def test_unknown_changed_inputs_keep_ruby_and_spinel(self):
        with tempfile.TemporaryDirectory() as directory:
            event = Path(directory) / "event.json"
            event.write_text(json.dumps({"pull_request": {"labels": []}}))
            env = {
                "GITHUB_EVENT_PATH": str(event),
                "GITHUB_EVENT_NAME": "pull_request",
                "GITHUB_SHA": "1" * 40,
                "CI_SPINEL_REVISION": "2" * 40,
            }
            with (
                patch.dict(os.environ, env, clear=True),
                patch("sys.argv", ["ci-plan.py", "plan"]),
                patch.object(ci, "changed_inputs", side_effect=ValueError("no tree")),
                patch.object(ci, "write_outputs") as output,
            ):
                self.assertEqual(ci.main(), 0)
            plan = output.call_args.args[0]["plan"]
            self.assertEqual(plan["jobs"], list(ci.SPINEL_LANE))
            self.assertEqual(plan["extra_compare"], [])
            self.assertFalse(plan["wasm"])
            self.assertTrue(
                any("Unknown changed inputs" in reason for reason in plan["reasons"])
            )
            self.assertTrue(
                any("extra-language SDKs not selected" in reason for reason in plan["reasons"])
            )

    def test_draft_and_ready_events_use_the_same_paths_and_labels(self):
        with tempfile.TemporaryDirectory() as directory:
            event = Path(directory) / "event.json"
            env = {
                "GITHUB_EVENT_PATH": str(event),
                "GITHUB_EVENT_NAME": "pull_request",
                "GITHUB_SHA": "1" * 40,
                "CI_SPINEL_REVISION": "2" * 40,
            }
            cases = [
                (["README.md"], [], [], [], False),
                (["README.md"], ["ci:draft"], [], [], False),
                (["src/emit/go.rs"], [], [], ["go"], False),
                (["README.md"], ["ci:spinel"], [], [], True),
                (["README.md"], ["ci:swift"], [], ["swift"], False),
                (
                    ["README.md"],
                    ["ci:full", "ci:spinel"],
                    ["rust", "typescript", "ruby", "jruby"],
                    list(ci.EXTRA_COMPARE_TARGETS),
                    True,
                ),
                ([".github/workflows/ci.yml"], [], [], [], False),
            ]
            for paths, labels, expected_smoke, expected_extra, expect_spinel in cases:
                for draft in (False, True):
                    with self.subTest(paths=paths, labels=labels, draft=draft):
                        event.write_text(json.dumps({
                            "pull_request": {
                                "draft": draft,
                                "labels": [{"name": label} for label in labels],
                            }
                        }))
                        with (
                            patch.dict(os.environ, env, clear=True),
                            patch("sys.argv", ["ci-plan.py", "plan"]),
                            patch.object(ci, "changed_inputs", return_value=(paths, None)),
                            patch.object(ci, "write_outputs") as output,
                        ):
                            self.assertEqual(ci.main(), 0)
                        plan = output.call_args.args[0]["plan"]
                        self.assertEqual(plan["smoke"], expected_smoke)
                        self.assertEqual(plan["smoke_extra"], expected_extra)
                        self.assertEqual(plan["spinel"], expect_spinel)
                        self.assertTrue(set(ci.BASE).issubset(plan["required"]))
                        self.assertNotIn("assemble-site", plan["jobs"])
                        if paths == ["README.md"] and labels in ([], ["ci:draft"]):
                            self.assertEqual(plan["jobs"], ci.BASE)
                        elif labels == ["ci:spinel"]:
                            self.assertTrue(set(ci.CORE).issubset(plan["jobs"]))
                            self.assertIn("spinel-compare", plan["required"])
                            self.assertNotIn("campfire-spinel-compare", plan["jobs"])
                        elif labels == ["ci:swift"]:
                            self.assertEqual(plan["extra_compare"], ["swift"])
                            self.assertIn("compare-extra", plan["required"])
                            self.assertIn("smoke-extra", plan["required"])
                            self.assertNotIn("build-wasm", plan["jobs"])

    def test_contract_tests_do_not_expand_the_exercised_workflows(self):
        paths = [
            "tests/ci_plan_test.py",
            "tests/ci_plan_focus_test.py",
            "tests/ci_archive_evidence_test.py",
            "tests/workflow_yaml_parses.rs",
            "tests/ci_policy_workflow.rs",
            "tests/ci_fixture_workflow.rs",
        ]
        for path in paths:
            with self.subTest(path=path):
                self.assertEqual(ci.select([path])["jobs"], ci.BASE)
        self.assertEqual(ci.select(paths)["archives"], [])
        # CI workflow edits stay on the Ruby floor; a real owner still adds its lane.
        self.assertEqual(ci.select(paths + [".github/workflows/ci.yml"])["jobs"], ci.BASE)
        self.assertEqual(ci.select(paths + [".github/workflows/ci.yml"])["smoke"], [])
        partial = ci.select(paths + ["src/emit/go.rs"])
        self.assertEqual(partial["extra_compare"], ["go"])
        self.assertEqual(partial["smoke"], [])
        self.assertEqual(partial["smoke_extra"], ["go"])
        self.assertTrue(partial["extras_advisory"])
        self.assertNotIn("build-wasm", partial["jobs"])
        full = ci.select(paths, full=True)
        self.assertEqual(full["smoke"], ["rust", "typescript", "ruby", "jruby"])
        self.assertEqual(full["smoke_extra"], list(ci.EXTRA_COMPARE_TARGETS))

    def test_target_partial_does_not_pull_in_wasm_or_other_archives(self):
        plan = ci.select(["src/emit/go/expressions.rs"])
        self.assertEqual(plan["extra_compare"], ["go"])
        self.assertEqual(plan["archives"], ["go"])
        self.assertEqual(plan["smoke"], [])
        self.assertEqual(plan["smoke_extra"], ["go"])
        self.assertTrue(plan["extras_advisory"])
        self.assertFalse(plan["site"])
        self.assertFalse(plan["wasm"])
        self.assertNotIn("spinel-build", plan["jobs"])

    def test_baseline_emitter_adds_its_archive_not_duplicate_compare(self):
        plan = ci.select(["src/emit/rust.rs"])
        self.assertEqual(plan["extra_compare"], [])
        self.assertEqual(plan["compare"], ["rust"])
        self.assertEqual(plan["archives"], ["rust"])
        self.assertNotIn("compare-extra", plan["jobs"])

    def test_framework_and_toolchain_tests_belong_to_compare(self):
        for path in ["tests/swift_toolchain.rs", "tests/framework_tests_swift.rs"]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertEqual(plan["extra_compare"], ["swift"])
                self.assertEqual(plan["smoke_extra"], ["swift"])
                self.assertEqual(plan["smoke"], [])

    def test_ruby_emit_preserves_interpreted_family_and_adds_native_core(self):
        plan = ci.select(["src/emit/ruby.rs"])
        self.assertIn("compare-jruby", plan["jobs"])
        self.assertEqual(plan["smoke"], ["ruby", "jruby"])
        self.assertTrue(set(ci.CORE).issubset(plan["jobs"]))

    def test_route_defaults_select_the_native_contract(self):
        for path in [
            "src/ingest/routes.rs", "src/lower/routes.rs", "src/lower/routes_to_library/mod.rs", "src/dialect.rs",
            "src/build_target.rs", "src/lower/route_guards.rs", "src/project.rs", "runtime/ruby/action_dispatch/router.rb",
            "runtime/ruby/action_dispatch/router.rbs", "runtime/spinel/scaffold/main.rb", "runtime/spinel/test/test_helper.rb", "runtime/spinel/test/test_helper.rbs",
            "tests/emit_and_run/route_request_defaults.rs", "tests/support/route_request_defaults/oracle.rb",
            "tests/support/route_request_defaults/routes.rb", "tests/support/route_request_defaults.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                # The framework suite keeps the native params test; spinel-toolchain runs the HTTP server test.
                self.assertIn("route_request_defaults", plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("spinel-toolchain", plan["jobs"])

    def test_route_defaults_http_test_runs_in_the_toolchain_lane(self):
        plan = ci.select(["tests/spinel_toolchain/route_request_defaults.rs"])
        self.assertIn("spinel-toolchain", plan["jobs"])
        # Not a framework-suite binary: spinel-framework lacks the jemalloc `spin build` links.
        self.assertNotIn("route_request_defaults", plan["spinel_tests"])

    def test_focused_tests_select_only_themselves(self):
        for binary in ci.SPINEL_TESTS:
            with self.subTest(binary=binary):
                plan = ci.select([f"tests/{binary}.rs"])
                self.assertEqual(plan["spinel_tests"], [binary])
                self.assertEqual(
                    self.extras(plan), set(ci.CORE) | {"spinel-framework"}
                    | ({"compare-jruby"} if binary in {"param_binds_values", "param_binds_cleanup"} else set()),
                )

    def test_object_blank_owns_its_runtime_lowering_and_native_suite(self):
        for path in [
            "runtime/ruby/active_support_ext.rb",
            "src/lower/blank.rs",
            "src/lower/mod.rs",
            "src/lower/jbuilder_to_library/mod.rs",
            "tests/object_blank.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("object_blank", plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])

    def test_conditional_value_grouping_keeps_native_coverage(self):
        for path in ["src/emit/ruby.rs", "src/emit/ruby/expr.rs", "tests/conditional_expression_parens.rs"]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("conditional_expression_parens", plan["spinel_tests"])

    def test_file_level_data_records_select_the_native_toolchain_lane(self):
        for path in [
            "src/analyze/data.rs",
            "src/dialect.rs",
            "src/expr.rs",
            "src/analyze/mod.rs",
            "src/ingest/library_class.rs",
            "src/ingest/data_factory.rs",
            "src/ingest/delegate.rs",
            "runtime/ruby/active_support_ext.rb",
            "src/lower/class_body_new.rs",
            "src/ingest/app.rs",
            "src/ingest/file_program.rs",
            "src/ingest/mod.rs",
            "src/ingest/visibility.rs",
            "src/emit/ruby/library.rs",
            "src/emit/ruby/rbs.rs",
            "tests/data_factory_constants.rs",
            "tests/data_declaration_composition.rs",
            "tests/support/data_declaration_composition.rs",
            "tests/spinel_toolchain/data_declaration_composition.rs",
            "tests/support/data_record_siblings.rs",
            "tests/emit_and_run/data_record_siblings.rs",
            "tests/spinel_toolchain/data_record_siblings.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("unit", plan["jobs"])
                self.assertIn("spinel-toolchain", plan["jobs"])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("data_record_composition", plan["spinel_tests"])
        # This is a toolchain test, not a framework-suite binary.
        self.assertNotIn("data_record_siblings", ci.SPINEL_TESTS)

    def test_forwarding_native_paths_select_spinel_toolchain(self):
        for path in [
            "src/analyze/forwarding.rs",
            "tests/support/forwarding_spinel_native.rs",
            "tests/spinel_toolchain/forwarding_spinel_native.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("unit", plan["jobs"])
                self.assertIn("spinel-toolchain", plan["jobs"])

    def test_role_and_shard_routes_select_the_native_toolchain_lane(self):
        for path in [
            "src/database.rs",
            "src/ingest/database_ownership.rs",
            "src/ingest/database_yml.rs",
            "src/ingest/expr.rs",
            "runtime/spinel/db.rb",
            "tests/database_routes.rs",
            "tests/support/database_routes.rs",
            "tests/spinel_toolchain/database_routes.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("unit", plan["jobs"])
                self.assertIn("spinel-toolchain", plan["jobs"])

    def test_files_of_constants_alone_select_the_native_toolchain_lane(self):
        for path in [
            "src/project.rs",
            "tests/constant_only_files_run.rs",
            "tests/support/constant_only_files.rs",
            "tests/spinel_toolchain/constant_only_files.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("unit", plan["jobs"])
                self.assertIn("spinel-toolchain", plan["jobs"])

    def test_after_initialize_boot_order_selects_the_native_toolchain_lane(self):
        for path in [
            "src/ingest/after_initialize.rs",
            "tests/emit_and_run/after_initialize.rs",
            "tests/support/after_initialize_app.rs",
            "tests/support/after_initialize_boot.rs",
            "tests/spinel_toolchain/after_initialize_boot.rs",
            "src/project.rs",
            "runtime/spinel/scaffold/main.rb",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("unit", plan["jobs"])
                self.assertIn("spinel-toolchain", plan["jobs"])
        # The native server check is a toolchain test, not a framework-suite binary.
        self.assertNotIn("after_initialize_boot", ci.SPINEL_TESTS)

    def test_postgresql_spinel_tree_inputs_select_the_pg_gate(self):
        # tests/spinel_pg_db.rs also compiles a test of an emitted app on
        # PostgreSQL, so what assembles that tree selects it.
        for path in [
            "src/project.rs",
            "src/lower/model_to_library/adapter_emit/mod.rs",
            "src/emit/shared/schema_sql.rs",
            "src/ingest/database_yml.rs",
            "runtime/spinel/scaffold/main.rb",
            "runtime/spinel/scaffold/Gemfile",
            "runtime/spinel/test/test_helper.rb",
            "tests/support/emit_and_run.rs",
            "tests/spinel_pg_db.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("spinel_pg_db", plan["spinel_tests"])
        # The emission checks need neither Spinel nor a server: unit only.
        plan = ci.select(["tests/postgresql_spinel_target.rs"])
        self.assertIn("unit", plan["jobs"])
        self.assertNotIn("spinel-framework", plan["jobs"])
        self.assertNotIn("postgresql_spinel_target", ci.SPINEL_TESTS)

    def test_postgresql_array_column_inputs_select_the_pg_gate(self):
        # tests/spinel_pg_db.rs compiles a test of stored array columns on
        # PostgreSQL through the PostgreSQL codec.
        for path in [
            "runtime/spinel/array_column_pg.rb",
            "runtime/spinel/array_column.rbs",
            "src/lower/array_columns.rs",
            "tests/support/array_widgets.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertIn("spinel_pg_db", plan["spinel_tests"])

    def test_the_emit_and_run_harness_selects_what_its_module_does(self):
        module, harness = (ci.select([path]) for path in (
            "tests/support/emit_and_run.rs", "tests/support/emit_and_run/harness.rs"))
        for key in ("jobs", "spinel_tests"):
            self.assertEqual(harness[key], module[key])

    def test_param_binds_owns_lowering_drivers_and_database_runtime(self):
        for path in [
            "src/lower/arel/visitor.rs",
            "src/lower/model_to_library/adapter_emit.rs",
            "tests/param_binds.rs",
            "tests/param_binds_emit.rb",
            "tests/param_binds_raw_where.rb",
            "tests/param_binds_runtime.rb",
            "tests/param_binds_cruby_cache.rb",
            "tests/param_binds_spinel_cache.rb",
            "tests/param_binds_associations.rb",
            "tests/param_binds_nil.rb",
            "tests/support/emit_and_run.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                if path == "tests/support/emit_and_run.rs":
                    # spinel_pg_db's emitted-app gate emits through it too.
                    expected = [*ci.PARAM_BIND_TESTS, "spinel_pg_db", "generated_columns_spinel", "schema_constraints"]
                elif path == "src/lower/arel/visitor.rs":
                    expected = [*ci.PARAM_BIND_TESTS, "generated_columns_spinel", "schema_default_expressions"]
                elif path.startswith("src/"):
                    expected = ci.PARAM_BIND_TESTS
                else:
                    expected = ["param_binds"]
                self.assertEqual(
                    plan["spinel_tests"],
                    expected,
                )
                self.assertEqual(
                    self.extras(plan),
                    set(ci.CORE) | {"spinel-framework"}
                    | ({"compare-jruby"} if path in ci.JRUBY_BIND_INPUTS else set()),
                )
        # Generated-read ensure/finalize lives in the Ruby emitter.
        # Native core already runs for this path; the bind cleanup suite
        # must too when that file is the only change.
        self.assertEqual(
            ci.select(["src/emit/ruby/library.rs"])["spinel_tests"],
            ["data_record_composition", *ci.PARAM_BIND_TESTS, "generated_columns_spinel", "schema_constraints", "qualified_constant_rbs"],
        )
        self.assertEqual(
            ci.select(["runtime/spinel/db.rb"])["spinel_tests"],
            [
                "spinel_db_lease",
                *ci.PARAM_BIND_TESTS,
                "spinel_stmt_cache_lru",
                "stmt_stats",
                "db_sqlite_concurrency",
                "spinel_db_contract",
            ],
        )
        self.assertEqual(
            ci.select(["runtime/spinel/sqlite_adapter.rb"])["spinel_tests"],
            [
                "date_columns_spinel",
                "spinel_db_lease",
                *ci.PARAM_BIND_TESTS,
                "spinel_stmt_cache_lru",
                "stmt_stats",
                "db_sqlite_concurrency",
                "spinel_db_contract",
            ],
        )
        for path in [
            "README.md",
            "src/analyze/call.rs",
            "src/lower/rails.rs",
            "tests/spinel_web_push_crypto.rb",
        ]:
            with self.subTest(path=path):
                self.assertNotIn("param_binds", ci.select([path])["spinel_tests"])

    def test_openssl_random_selects_native_regression_for_its_inputs_and_full_runs(self):
        suite = "openssl_random"
        for path in [
            "tests/openssl_random.rs",
            "runtime/spinel/secure_random_stub.rb",
            "runtime/spinel/secure_random_stub.rbs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn(suite, plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertTrue(set(ci.CORE).issubset(plan["jobs"]))
        self.assertIn(suite, ci.select([], full=True)["spinel_tests"])

    def test_json_types_spinel_owns_schema_and_runtime_inputs(self):
        suite = "postgres_json_types_spinel"
        paths = [
            "tests/postgres_json_types_spinel.rs",
            "src/schema.rs",
            "src/ingest/schema.rs",
            "src/ingest/structure_sql.rs",
            "src/ingest/model.rs",
            "src/emit/shared/schema_sql.rs",
            "src/lower/arel/ruby_values.rs",
            "src/lower/model_to_library/mod.rs",
            "src/lower/model_to_library/schema.rs",
        ]
        for path in paths:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn(suite, plan["spinel_tests"])
                self.assertTrue(set(ci.CORE).issubset(plan["jobs"]))
                self.assertIn("spinel-framework", plan["jobs"])

        shared = ci.select(["src/emit/shared/schema_sql.rs"])
        self.assertEqual(shared["spinel_tests"], ci.SPINEL_TESTS)
        self.assertIn(suite, ci.select([], full=True)["spinel_tests"])

    def test_app_reopens_runtime_class_owns_its_pass_and_runtime_inputs(self):
        suite = "app_reopens_runtime_class"
        paths = [
            "tests/app_reopens_runtime_class.rs",
            "src/emit/ruby/reopen.rs",
            "runtime/ruby/active_storage.rb",
            "runtime/ruby/active_storage.rbs",
        ]
        for path in paths:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn(suite, plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])
        self.assertIn(suite, ci.select([], full=True)["spinel_tests"])

    def test_array_column_storage_spinel_owns_its_pass_and_runtime_inputs(self):
        suite = "array_column_storage_spinel"
        paths = [
            "tests/array_column_storage_spinel.rs",
            "src/lower/array_columns.rs",
            "runtime/spinel/array_column.rb",
            "runtime/spinel/array_column.rbs",
            "src/lower/model_to_library/adapter_emit/mod.rs",
        ]
        for path in paths:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn(suite, plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])
        self.assertIn(suite, ci.select([], full=True)["spinel_tests"])

    def test_validation_prepend_owns_its_registration_and_scheduling_inputs(self):
        paths = [
            "tests/validation_prepend.rs",
            "src/dialect.rs",
            "src/ingest/model.rs",
            "src/ingest/model/validations.rs",
            "src/ingest/each_validator.rs",
            "src/ingest/app.rs",
            "src/ingest/sti_validations.rs",
            "src/ingest/validates_with.rs",
            "src/lower/model_to_library/validations.rs",
        ]
        for path in paths:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("validation_prepend", plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])
        self.assertIn("validation_prepend", ci.select([], full=True)["spinel_tests"])

    def test_generated_columns_spinel_owns_schema_support_and_lowering_inputs(self):
        suite = "generated_columns_spinel"
        paths = [
            "tests/generated_columns_spinel.rs",
            "tests/support/generated_columns_schema.rb",
            "tests/support/generated_columns_person.rb",
            "tests/support/generated_columns_virtual_person.rb",
            "tests/support/generated_columns_constant_person.rb",
            "tests/support/generated_columns_contract.rb",
            "src/schema.rs",
            "src/schema/generated.rs",
            "src/ingest/schema.rs",
            "src/ingest/structure_sql.rs",
            "src/lower/persistence.rs",
            "src/lower/model_to_library/mod.rs",
            "src/lower/model_to_library/row.rs",
            "src/lower/model_to_library/schema.rs",
            "src/lower/model_to_library/adapter_emit/mod.rs",
            "src/lower/arel/visitor.rs",
            "tests/support/emit_and_run.rs",
        ]
        for path in paths:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn(suite, plan["spinel_tests"])
                self.assertTrue(set(ci.CORE).issubset(plan["jobs"]))
                self.assertIn("spinel-framework", plan["jobs"])

        # A shared DDL edit already selects full target coverage; the new
        # native regression must be present in that full suite too.
        shared = ci.select(["src/emit/shared/schema_sql.rs"])
        self.assertEqual(shared["spinel_tests"], ci.SPINEL_TESTS)
        self.assertIn(suite, shared["spinel_tests"])

    def test_schema_constraints_owns_ddl_and_index_consumers(self):
        for path in [
            "tests/schema_constraints.rs", "tests/support/schema_constraints_schema.rb",
            "tests/support/schema_constraints_predicates.rs", "src/ingest/app.rs", "src/ingest/database_yml.rs",
            "tests/support/schema_constraints_contract.rb", "src/schema.rs", "src/ingest/schema.rs",
            "src/schema/generated.rs", "tests/support/emit_and_run.rs",
            "src/emit/shared/schema_sql.rs", "src/lower/model_to_library/schema.rs", "src/lower/scope_chain.rs",
            "src/emit/roda.rs", "src/emit/ruby/library.rs",
            "src/lower/model_to_library/mod.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("schema_constraints", plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])

    def test_sql_default_expressions_own_declarations_and_renderers(self):
        for path in [
            "tests/schema_default_expressions.rs", "tests/support/schema_defaults_schema.rb",
            "tests/support/schema_defaults_contract.rb", "src/schema.rs", "src/schema/generated.rs",
            "src/ingest/schema.rs", "src/emit/shared/schema_sql.rs", "src/emit/roda.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("schema_default_expressions", plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])

    def test_sqlite_model_defaults_own_insert_lowering(self):
        for path in ["src/lower/arel/ir.rs", "src/lower/arel/visitor.rs",
                     "src/lower/model_to_library/mod.rs", "src/lower/model_to_library/adapter_emit/mod.rs",
                     "src/lower/model_to_library/schema.rs"]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("schema_default_expressions", plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])

    def test_schema_keys_owns_declarations_and_consumers(self):
        for path in [
            "tests/schema_keys.rs", "tests/support/schema_keys_schema.rb", "tests/support/schema_keys_contract.rb",
            "tests/support/schema_keys_implicit.rb", "tests/support/schema_keys_implicit_contract.rb",
            "src/schema.rs", "src/ingest/schema.rs", "src/emit/shared/schema_sql.rs", "src/emit/roda.rs",
            "src/ingest/sequel_model.rs", "src/analyze/graphql.rs",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("schema_keys", plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])

    def test_schema_key_readers_select_the_native_contract(self):
        for path in ["src/ingest/sequel_migration.rs", "src/ingest/structure_sql.rs", "src/ingest/roda_app.rs"]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("schema_keys", plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])

    def test_jdbc_probes_select_the_existing_comparison_without_archives(self):
        for path, native_jobs, suites in [
            ("tests/support/jdbc_cleanup_failures.rb", set(), []),
            (
                "runtime/spinel/test/statement_cache_cases.rb",
                set(ci.CORE) | {"spinel-framework"},
                ["param_binds"],
            ),
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertEqual(self.extras(plan), native_jobs | {"compare-jruby"})
                self.assertIn("compare-jruby", plan["required"])
                self.assertEqual(plan["spinel_tests"], suites)
                self.assertEqual(plan["smoke"], [])
                self.assertEqual(plan["archives"], [])

    def test_param_bind_suite_drivers_select_their_native_harness(self):
        for suite in ci.PARAM_BIND_TESTS:
            for suffix in (".rs", ".rb", "_runtime.rb"):
                with self.subTest(suite=suite, suffix=suffix):
                    plan = ci.select(["tests/" + suite + suffix])
                    # Not the values suite alone for its gate: on Spinel it runs in param_binds' native_gates_spinel.
                    own = ["param_binds", suite] if suite + suffix == "param_binds_values.rb" else [suite]
                    self.assertEqual(plan["spinel_tests"], own)
                    self.assertIn("spinel-framework", plan["jobs"])

    def test_statement_stats_drivers_select_the_native_harness(self):
        for path in ["tests/stmt_stats.rs", "tests/stmt_stats.rb"]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertEqual(plan["spinel_tests"], ["stmt_stats"])
                self.assertIn("spinel-framework", plan["jobs"])

    def test_jdbc_bind_inputs_select_the_jruby_contract_job(self):
        for path in [
            "tests/param_binds_jruby.rb",
            "tests/support/jdbc_value_semantics.rb",
            "tests/support/jdbc_cleanup_failures.rb",
            "tests/param_binds_runtime.rb",
            "tests/param_binds_nil.rb",
            "runtime/spinel/test/statement_cache_cases.rb",
            "tests/param_binds_values.rs",
            "tests/param_binds_values.rb",
            "tests/param_binds_cleanup.rs",
            "tests/param_binds_cleanup.rb",
        ]:
            with self.subTest(path=path):
                self.assertIn("compare-jruby", ci.select([path])["jobs"])

    def test_runtime_owners_choose_asymmetric_focused_binaries(self):
        cases = {
            "runtime/spinel/web_push_crypto.rb": "spinel_web_push_crypto",
            "runtime/spinel/tep/url.rb": "rails_compat_vectors_spinel",
            "runtime/spinel/active_record_equality_spinel.rb": "framework_tests_spinel",
            "runtime/spinel/param_builder.rb": "spinel_param_builder",
            "runtime/spinel/multipart.rb": "spinel_param_builder",
            "runtime/spinel/active_support_date_parsing.rb": "date_columns_spinel",
            "runtime/spinel/http_stub.rb": "spinel_net_http_start",
            "runtime/spinel/http_stub.rbs": "spinel_net_http_start",
            "runtime/spinel/tcp_socket_stub.rb": "spinel_net_http_start",
            "runtime/spinel/tcp_socket_stub.rbs": "spinel_net_http_start",
            "tests/spinel_net_http_stream.rb": "spinel_net_http_start",
            "tests/spinel_net_http_raise.rb": "spinel_net_http_start",
            "tests/spinel_net_http_transport.rb": "spinel_net_http_start",
        }
        for path, binary in cases.items():
            with self.subTest(path=path):
                self.assertEqual(ci.select([path])["spinel_tests"], [binary])

    def test_http_tls_inputs_select_the_native_contract(self):
        for path in [
            "runtime/spinel/net_http.rb",
            "src/analyze/registry/stdlib.rs",
            "src/analyze/body/send.rs",
            "tests/net_http_tls.rs",
            "tests/net_http_tls/client.rb",
            "tests/net_http_tls/driver.rb",
            "tests/net_http_tls/check.rb",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("net_http_tls", plan["spinel_tests"])
                self.assertIn("spinel-framework", plan["jobs"])
                self.assertTrue(set(ci.CORE).issubset(plan["jobs"]))
        self.assertIn("spinel_net_http_start", ci.select(["runtime/spinel/net_http.rb"])["spinel_tests"])

    def test_sqlite_date_quote_inputs_select_the_native_regression(self):
        for path in [
            "runtime/spinel/sqlite_adapter.rb",
            "tests/date_columns_spinel.rs",
            "tests/date_columns_spinel.rb",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertIn("date_columns_spinel", plan["spinel_tests"])
                self.assertTrue(set(ci.CORE).issubset(plan["jobs"]))
                self.assertIn("spinel-framework", plan["jobs"])

    def test_interpreter_only_files_do_not_start_native_work(self):
        for path, targets in {
            "runtime/spinel/db_jruby.rb": ["jruby"],
            "runtime/spinel/markly_jruby.rb": ["jruby"],
            "runtime/spinel/pg_driver_cruby.rb": ["ruby", "jruby"],
            "runtime/spinel/scaffold/ruby_overlay/main.rb": ["ruby", "jruby"],
            "runtime/spinel/module_delegate.rb": ["ruby", "jruby"],
        }.items():
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertEqual(plan["smoke"], targets)
                self.assertIn("compare-jruby", plan["jobs"])
                self.assertNotIn("spinel-build", plan["jobs"])
                self.assertEqual(plan["spinel_tests"], [])
        self.assertEqual(ci.select(["README.md"])["jobs"], ci.BASE)

    def test_shared_runtime_and_driver_inputs_select_real_harnesses(self):
        cases = {
            "runtime/ruby/action_controller/message_verifier.rbs": [
                "framework_tests_spinel",
                "rails_compat_vectors_spinel",
            ],
            "runtime/ruby/params.rb": [
                "framework_tests_spinel",
                "spinel_param_builder",
            ],
            "runtime/spinel/base64.rb": [
                "spinel_web_push_crypto",
                "rails_compat_vectors_spinel",
                "active_job_payload",
                "sidekiq_push",
                "sidekiq_worker",
            ],
            # The payload, Sidekiq push and worker gates' drivers load these beside them.
            "runtime/ruby/active_job.rb": [
                "framework_tests_spinel",
                "active_job_payload",
                "sidekiq_push",
                "sidekiq_worker",
            ],
            "runtime/spinel/active_job_serialization.rb": [
                "framework_tests_spinel",
                "active_job_payload",
                "sidekiq_push",
                "sidekiq_worker",
            ],
            "runtime/spinel/global_id_locator.rb": [
                "framework_tests_spinel",
                "active_job_payload",
                "sidekiq_push",
                "sidekiq_worker",
            ],
            "runtime/spinel/sidekiq_push.rb": ["framework_tests_spinel", "sidekiq_push", "sidekiq_worker"],
            "runtime/spinel/sidekiq_envelope.rb": ["framework_tests_spinel", "sidekiq_worker"],
            "tests/active_job_payload/driver.rb": ["active_job_payload"],
            "tests/active_job_payload/rails.json": ["active_job_payload"],
            "tests/sidekiq_push/driver.rb": ["sidekiq_push"],
            "tests/sidekiq_push/sidekiq.json": ["sidekiq_push"],
            "tests/sidekiq_worker/worker_driver.rb": ["sidekiq_worker"],
            "tests/sidekiq_worker/sidekiq.json": ["sidekiq_worker"],
            "tests/spinel_db_lease.rb": ["spinel_db_lease"],
            "tests/spinel_stmt_cache_lru.rb": ["spinel_stmt_cache_lru"],
            "tests/support/db_concurrency_spinel.rb": ["db_sqlite_concurrency"],
            "tests/support/serialize_coder_where.rs": ["serialize_coder_where_spinel"],
            "runtime/spinel/db.rb": [
                "spinel_db_lease", *ci.PARAM_BIND_TESTS, "spinel_stmt_cache_lru", "stmt_stats",
                "db_sqlite_concurrency", "spinel_db_contract",
            ],
            "runtime/spinel/sqlite_adapter.rb": [
                "date_columns_spinel",
                "spinel_db_lease",
                *ci.PARAM_BIND_TESTS,
                "spinel_stmt_cache_lru",
                "stmt_stats",
                "db_sqlite_concurrency",
                "spinel_db_contract",
            ],
            "runtime/spinel/active_support_time_parsing.rb": [
                "spinel_db_lease", *ci.PARAM_BIND_TESTS, "spinel_stmt_cache_lru", "stmt_stats",
                "db_sqlite_concurrency", "spinel_pg_db", "spinel_db_contract",
            ],
            # The PostgreSQL shim owns only its own gate, not the SQLite
            # database suites its `db` name would otherwise select.
            "runtime/spinel/db_pg.rb": ["spinel_pg_db"],
            "runtime/spinel/db_pg.rbs": ["spinel_pg_db"],
            "runtime/spinel/pg_errors.rb": ["spinel_pg_db"],
            "runtime/spinel/pg_errors.rbs": ["spinel_pg_db"],
            "runtime/spinel/pg_driver.rb": ["spinel_pg_db"],
            "runtime/spinel/pg_driver.rbs": ["spinel_pg_db"],
            # The Db contract suite feeds the Spinel lanes that run its files.
            "tests/db_contract/contract_cases.rb": ["spinel_pg_db", "spinel_db_contract"],
            "tests/db_contract/sqlite_main.rb": ["spinel_db_contract"],
            "tests/db_contract/postgres_cases.rb": ["spinel_pg_db"],
            "tests/db_contract/db_pg_lane.rb": ["spinel_pg_db"],
            "tests/support/db_contract.rs": ["spinel_pg_db", "spinel_db_contract"],
            # Runtime files the contract lanes copy beside their shim.
            "runtime/spinel/active_support_interval.rb": [
                "framework_tests_spinel", "spinel_pg_db", "spinel_db_contract",
            ],
            "runtime/spinel/active_support_duration.rb": [
                "framework_tests_spinel", "spinel_pg_db", "spinel_db_contract",
            ],
            "runtime/spinel/active_support_interval.rbs": ["framework_tests_spinel", "spinel_pg_db"],
            "runtime/spinel/active_support_duration.rbs": ["framework_tests_spinel", "spinel_pg_db"],
            "runtime/ruby/db.rbs": [
                "framework_tests_spinel",
                "spinel_db_lease", *ci.PARAM_BIND_TESTS, "spinel_stmt_cache_lru", "stmt_stats",
                "db_sqlite_concurrency", "spinel_pg_db", "spinel_db_contract",
            ],
            "runtime/spinel/active_support_date_parsing.rb": ["date_columns_spinel"],
            "runtime/spinel/active_support_date_parsing.rbs": ["date_columns_spinel"],
            "runtime/spinel/active_record_date_serialization.rb": [
                "date_columns_spinel",
                "framework_tests_spinel",
            ],
            "runtime/spinel/active_record_date_serialization.rbs": [
                "date_columns_spinel"
            ],
            "runtime/ruby/active_record/connection.rb": [
                "framework_tests_spinel", "spinel_transaction_connection",
            ],
            "tests/params_vectors/canon.rb": ["spinel_param_builder"],
            "tests/rails_compat_vectors.rb": ["rails_compat_vectors_spinel"],
        }
        for path, expected in cases.items():
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertEqual(plan["spinel_tests"], expected)
                self.assertTrue(set(ci.CORE).issubset(plan["jobs"]))
                self.assertNotIn("campfire-smoke", plan["jobs"])

    def test_db_contract_lane_inputs_select_their_lanes(self):
        # Every runtime file a Spinel contract lane copies (its shim, the
        # files the shim requires, its RBS) selects that lane's suite, so
        # a change to one of them cannot pass CI without the lane running.
        lanes = Path(__file__).parents[1].joinpath("tests/support/db_contract.rs").read_text()
        suites = {"Backend::Sqlite": "spinel_db_contract", "Backend::Postgres": "spinel_pg_db"}
        consts = dict(re.findall(r"const (\w+): &\[&str\] = &\[(.*?)\];", lanes, re.S))
        checked = 0
        for row in re.findall(r"Lane \{(.*?)\n    \},", lanes, re.S):
            if "Runtime::Spinel" not in row:
                continue
            suite = next(v for k, v in suites.items() if k in row)
            for name in re.findall(r"\b([A-Z_]+)\b", row):
                row += consts.get(name, "")
            for path in re.findall(r'"(runtime/[^"]+)"', row):
                with self.subTest(path=path, suite=suite):
                    self.assertIn(suite, ci.select([path])["spinel_tests"])
                    checked += 1
        self.assertGreater(checked, 10)

    def test_routing_union_is_order_independent(self):
        paths = [
            "runtime/spinel/web_push_crypto.rb",
            "runtime/spinel/fragment_cache.rb",
        ]
        self.assertEqual(
            ci.select(paths)["spinel_tests"], ci.select(paths[::-1])["spinel_tests"]
        )
        self.assertEqual(
            ci.select(paths)["spinel_tests"],
            ["framework_tests_spinel", "spinel_web_push_crypto"],
        )

    def test_union_and_deletion_paths_keep_each_owner(self):
        plan = ci.select(
            ["runtime/spinel/web_push_crypto.rb", "runtime/spinel/sqlite_adapter.rb"]
        )
        self.assertEqual(
            plan["spinel_tests"],
            [
                "date_columns_spinel",
                "spinel_web_push_crypto",
                "spinel_db_lease",
                *ci.PARAM_BIND_TESTS,
                "spinel_stmt_cache_lru",
                "stmt_stats",
                "db_sqlite_concurrency",
                "spinel_db_contract",
            ],
        )

    def test_wasm_changes_have_no_archive_or_spinel_fanout(self):
        plan = ci.select(["wasm/lib/driver.mjs"])
        self.assertTrue(plan["wasm"])
        self.assertIn("browser-smoke-ide", plan["required"])
        self.assertNotIn("build-site", plan["jobs"])

    def test_packaging_and_unknown_target_changes_keep_the_ruby_floor(self):
        for path in [
            "src/emit/newlang.rs",
            "tests/framework_tests_newlang.rs",
            "scripts/ci-plan.py",
            "Cargo.toml",
            "scripts/ci-reuse.py",
            "scripts/ci-archive-evidence.py",
            ".github/workflows/ci.yml",
        ]:
            with self.subTest(path=path):
                plan = ci.select([path])
                self.assertEqual(plan["jobs"], ci.BASE)
                self.assertEqual(plan["smoke"], [])
                self.assertEqual(plan["extra_compare"], [])
                self.assertFalse(plan["wasm"])

    def test_proven_project_owners_keep_their_consumers_without_other_targets(self):
        for scope in ["interpreted", "ruby-family"]:
            with self.subTest(scope=scope):
                plan = ci.select(["src/project.rs"], project_scope=scope)
                self.assertEqual(plan["smoke"], ["ruby", "jruby"])
                self.assertEqual(plan["extra_compare"], [])
                self.assertIn("compare-jruby", plan["required"])
                self.assertIn("archive-results", plan["jobs"])
                self.assertNotIn("archive-results", plan["required"])
                self.assertFalse(plan["wasm"])
                self.assertFalse(plan["site"])
                if scope == "ruby-family":
                    self.assertTrue(set(ci.SPINEL).issubset(plan["jobs"]))
                    self.assertEqual(plan["spinel_tests"], ci.SPINEL_TESTS)
                    self.assertEqual(plan["archives"], ["ruby", "jruby", "spinel"])
                else:
                    self.assertFalse(set(ci.SPINEL).intersection(plan["jobs"]))
                    self.assertEqual(plan["archives"], ["ruby", "jruby"])
        for paths, options in [
            (["src/project.rs"], {"full": True}),
            (["src/project.rs", "src/emit/shared/ops.rs"], {}),
        ]:
            plan = ci.select(paths, project_scope="interpreted", **options)
            self.assertEqual(plan["smoke"], ["rust", "typescript", "ruby", "jruby"])
            self.assertEqual(plan["smoke_extra"], list(ci.EXTRA_COMPARE_TARGETS))
            self.assertTrue(plan["extras_advisory"])
        self.assertEqual(
            ci.select(["src/project.rs"], project_scope="unknown")["jobs"],
            [*ci.BASE, "spinel-build", "spinel-framework", "spinel-toolchain", "spinel-compare"],
        )
        self.assertEqual(
            ci.select(["src/project.rs"], project_scope="unknown")["smoke"],
            [],
        )

    def test_cli_binary_does_not_expand_to_full(self):
        plan = ci.select(["src/bin/roundhouse.rs"])
        self.assertEqual(plan["jobs"], ci.BASE)
        self.assertEqual(plan["extra_compare"], [])
        interpreted = ci.select(
            ["src/project.rs", "src/bin/roundhouse.rs"],
            project_scope="interpreted",
        )
        self.assertEqual(interpreted["smoke"], ["ruby", "jruby"])

    def test_full_manual_and_publication_are_distinct(self):
        plan = ci.select([], full=True)
        self.assertEqual(plan["spinel_tests"], ci.SPINEL_TESTS)
        self.assertIn("generated_columns_spinel", plan["spinel_tests"])
        self.assertTrue(set(ci.SPINEL).issubset(plan["jobs"]))
        self.assertIn("archive-results", plan["jobs"])
        self.assertNotIn("archive-results", plan["required"])
        self.assertNotIn("deploy", plan["jobs"])
        published = ci.select([], full=True, publish=True)
        self.assertIn("assemble-site", published["required"])
        self.assertNotIn("archive-results", published["required"])
        with self.assertRaises(ValueError):
            ci.select([], publish=True)

    def test_shared_smoke_and_compare_harnesses_select_their_owners(self):
        plan = ci.select(["scripts/smoke"])
        self.assertEqual(plan["smoke"], ["rust", "typescript", "ruby", "jruby"])
        self.assertEqual(plan["smoke_extra"], list(ci.EXTRA_COMPARE_TARGETS))
        self.assertTrue(plan["extras_advisory"])
        self.assertTrue(plan["spinel"])
        self.assertEqual(plan["extra_compare"], [])
        npm = ci.select(["scripts/ci-npm"])
        self.assertEqual(npm["smoke"], plan["smoke"])
        self.assertEqual(npm["smoke_extra"], plan["smoke_extra"])
        self.assertIn("campfire-smoke-docker", npm["jobs"])
        self.assertEqual(
            ci.select(["tools/compare/src/main.rs"])["extra_compare"],
            ["crystal", "kotlin", "swift", "csharp", "go", "elixir", "python"],
        )
        self.assertTrue(
            set(ci.CORE).issubset(ci.select(["tools/compare/src/main.rs"])["jobs"])
        )

    def test_spinel_archive_and_campfire_paths_have_exact_heavy_owners(self):
        scaffold = ci.select(["runtime/spinel/scaffold/Makefile"])
        self.assertEqual(
            self.extras(scaffold),
            set(ci.CORE) | {"build-site", "spinel-smoke", "archive-results"},
        )
        self.assertEqual(scaffold["archives"], ["spinel"])
        compare = ci.select(["scripts/campfire-compare-diff.rb"])
        self.assertEqual(
            self.extras(compare),
            {
                "spinel-build",
                "campfire-spinel-build",
                "campfire-spinel-compare",
            },
        )
        db = ci.select(["scripts/campfire-db-differential"])
        self.assertEqual(
            self.extras(db), {"spinel-build", "campfire-spinel-db"}
        )
        archive = ci.select(["e2e/campfire/assets.spec.js"])
        self.assertEqual(
            self.extras(archive),
            {
                "spinel-build",
                "campfire-archive-build",
                "campfire-smoke",
                "campfire-smoke-docker",
                "archive-results",
            },
        )
        self.assertEqual(
            ci.select(["scripts/campfire-docker-files"])["jobs"],
            ci.select(["scripts/build-campfire-archive"])["jobs"],
        )
        self.assertNotIn(
            "campfire-spinel-compare",
            ci.select(["scripts/campfire-docker-files"])["jobs"],
        )


class Results(unittest.TestCase):
    def needs(self, plan):
        return {
            "plan": {"result": "success"},
            "compact-required": {"result": "success"},
            **{
                j: {
                    "result": "success",
                    "outputs": {
                        "execution": "success",
                        "default": "success",
                        "minor-gc": "success",
                        "verify-gen": "success",
                        "shard-0": "success",
                        "shard-1": "success",
                        "shard-2": "success",
                        "shard-3": "success",
                        "shard-4": "success",
                        "shard-5": "success",
                        "shard-6": "success",
                        "shard-7": "success",
                        "shard-8": "success",
                        "shard-9": "success",
                    },
                }
                for j in plan["jobs"]
            },
        }

    def test_selected_skips_and_missing_results_are_not_green(self):
        # Path-owned extras are ledger/advisory: incomplete, not a required fail.
        ledger = ci.select(["src/emit/go.rs"])
        self.assertTrue(ledger["extras_advisory"])
        for outcome in ["skipped", "cancelled", "failure", None]:
            with self.subTest(mode="ledger", outcome=outcome):
                needs = self.needs(ledger)
                needs["compare-extra"] = {"result": outcome}
                failures, complete = ci.check_results(ledger, needs)
                self.assertEqual(failures, [])
                self.assertFalse(complete)
        # Focus makes the same lane required for the fix round.
        focused = ci.select([], focus_extras=("go",))
        self.assertFalse(focused["extras_advisory"])
        for outcome in ["skipped", "cancelled", "failure", None]:
            with self.subTest(mode="focus", outcome=outcome):
                needs = self.needs(focused)
                needs["compare-extra"] = {"result": outcome}
                failures, complete = ci.check_results(focused, needs)
                self.assertTrue(failures)
                self.assertFalse(complete)

    def test_extra_failure_does_not_block_compact_publication_floor(self):
        plan = ci.select([], full=True, publish=True)
        needs = self.needs(plan)
        needs["compare-extra"]["result"] = "failure"
        self.assertFalse(ci.check_results(plan, needs, compact=True)[0])
        failures, complete = ci.check_results(plan, needs)
        self.assertEqual(failures, [])
        self.assertFalse(complete)
        needs["compare"]["result"] = "failure"
        self.assertTrue(ci.check_results(plan, needs, compact=True)[0])
        self.assertTrue(ci.check_results(plan, needs)[0])

    def test_speculative_success_cannot_hide_unit_or_compiler_failure(self):
        plan = ci.select([])
        for job in ["unit-build", "unit", "build-roundhouse"]:
            for result in ["failure", "cancelled", "skipped", None]:
                with self.subTest(job=job, result=result):
                    needs = self.needs(plan)
                    needs[job]["result"] = result
                    self.assertTrue(ci.check_results(plan, needs, compact=True)[0])
                    self.assertTrue(ci.check_results(plan, needs)[0])
                    self.assertFalse(ci.check_results(plan, needs)[1])

    def test_advisory_failure_is_visible_but_does_not_fail_required_gate(self):
        plan = ci.select([], full=True)
        needs = self.needs(plan)
        needs["spinel-build"]["outputs"]["execution"] = "failure"
        failures, complete = ci.check_results(plan, needs)
        self.assertEqual(failures, [])
        self.assertFalse(complete)
        needs["spinel-smoke"]["result"] = "skipped"
        self.assertFalse(ci.check_results(plan, needs)[1])

    def test_archive_results_report_never_fails_summary_gate(self):
        # Repro: PR ci:full run 37652830796 — every producer succeeded, but
        # GitHub left archive-results `abandoned` and CI summary exited 1.
        plan = ci.select([], full=True)
        self.assertIn("archive-results", plan["jobs"])
        self.assertNotIn("archive-results", plan["required"])
        self.assertEqual(ci.REPORTING, {"archive-results"})
        for outcome in ["abandoned", "skipped", "failure", "cancelled", None]:
            with self.subTest(outcome=outcome):
                needs = self.needs(plan)
                needs["archive-results"] = {"result": outcome}
                failures, complete = ci.check_results(plan, needs)
                self.assertEqual(failures, [])
                self.assertFalse(complete)
        # Publication still selects assemble-site as required; the report job
        # stays evidence-only at the summary gate.
        published = ci.select([], full=True, publish=True)
        needs = self.needs(published)
        needs["archive-results"] = {"result": "abandoned"}
        self.assertEqual(ci.check_results(published, needs)[0], [])
        self.assertFalse(ci.check_results(published, needs)[1])

    def test_assembly_failure_cannot_issue_checkpoint(self):
        plan = ci.select([], full=True, publish=True)
        needs = self.needs(plan)
        needs["assemble-site"]["result"] = "failure"
        self.assertTrue(ci.check_results(plan, needs)[0])
        self.assertFalse(ci.check_results(plan, needs)[1])

    def test_each_gc_mode_must_actually_pass_for_completion(self):
        # Full selects advisory ledger extras; those never count as complete
        # under CoE (matrix cells). Probe GC-mode receipts on the Spinel lane.
        plan = ci.select([], spinel_lane=True)
        self.assertEqual(ci.check_results(plan, self.needs(plan)), ([], True))
        for mode in ["default", "minor-gc", "verify-gen"]:
            for status in ["failure", "cancelled", "", None]:
                with self.subTest(mode=mode, status=status):
                    needs = self.needs(plan)
                    outputs = needs["campfire-spinel-compare"]["outputs"]
                    if status is None:
                        del outputs[mode]
                    else:
                        outputs[mode] = status
                    self.assertEqual(ci.check_results(plan, needs), ([], False))

    def test_each_spinel_toolchain_shard_must_actually_pass_for_completion(self):
        # The suite is a matrix of shards; each shard writes its own output
        # key, so one shard's success cannot stand in for the other's.
        plan = ci.select([], spinel_lane=True)
        self.assertIn("spinel-toolchain", plan["jobs"])
        for shard in [f"shard-{i}" for i in range(ci.SPINEL_TOOLCHAIN_SHARDS)]:
            for status in ["failure", "cancelled", "", None]:
                with self.subTest(shard=shard, status=status):
                    needs = self.needs(plan)
                    outputs = needs["spinel-toolchain"]["outputs"]
                    if status is None:
                        del outputs[shard]
                    else:
                        outputs[shard] = status
                    self.assertEqual(ci.check_results(plan, needs), ([], False))

    def test_the_workflow_runs_as_many_toolchain_shards_as_the_plan_makes(self):
        workflow = (Path(__file__).parents[1] / ".github/workflows/ci.yml").read_text()
        job = re.search(r"\n  spinel-toolchain:\n.*?(?=\n  [a-z][\w-]*:\n)", workflow, re.S).group()
        last = ci.SPINEL_TOOLCHAIN_SHARDS - 1
        self.assertIn(f"shard: {list(range(last + 1))}\n", job)
        self.assertEqual(re.findall(r"\n      shard-(\d+): ", job), [str(i) for i in range(last + 1)])
        # tiny_api's seconds are planned on the last shard (SPINEL_TOOLCHAIN_TAIL).
        self.assertEqual(re.findall(r"matrix\.shard(?: }}\")? (?:==|!=) (\d+)", job), [str(last)] * 2)
        self.assertIn(f"--toolchain-shards {last + 1} ", workflow)

    def test_each_spinel_framework_shard_must_actually_pass_for_completion(self):
        plan = ci.select([], spinel_lane=True)
        self.assertEqual(len(plan["spinel_framework_shards"]), 5)
        for shard in ["shard-0", "shard-1", "shard-2", "shard-3", "shard-4"]:
            for status in ["failure", "cancelled", "", None]:
                with self.subTest(shard=shard, status=status):
                    needs = self.needs(plan)
                    outputs = needs["spinel-framework"]["outputs"]
                    if status is None:
                        del outputs[shard]
                    else:
                        outputs[shard] = status
                    self.assertEqual(ci.check_results(plan, needs), ([], False))

    def test_spinel_toolchain_shards_cover_each_test_once_and_split_the_heavy_ones(self):
        tests = [f"t{i:02}" for i in range(50)] + list(ci.SPINEL_TOOLCHAIN_SECONDS)
        shards = [ci.spinel_toolchain_shard(tests, k) for k in range(ci.SPINEL_TOOLCHAIN_SHARDS)]
        self.assertEqual(sorted(t for s in shards for t in s), sorted(tests))
        self.assertTrue(all(s == sorted(s) for s in shards))
        heavy = [sum(t in ci.SPINEL_TOOLCHAIN_SECONDS for t in s) for s in shards]
        self.assertEqual(max(heavy), 1)
        loads = [
            sum(ci.SPINEL_TOOLCHAIN_SECONDS.get(t, ci.SPINEL_TOOLCHAIN_DEFAULT_SECONDS) for t in s)
            for s in shards
        ]
        loads[-1] += ci.SPINEL_TOOLCHAIN_TAIL_SECONDS * ci.SPINEL_TOOLCHAIN_THREADS
        self.assertLess(max(loads) - min(loads), max(ci.SPINEL_TOOLCHAIN_SECONDS.values()))

    def test_spinel_toolchain_shards_keep_a_shared_build_on_one_shard(self):
        tests = [f"t{i:02}" for i in range(40)]
        units = [["t01", "t07", "t13", "t19", "t25"], ["t02", "t30"], ["t03", "missing"]]
        shards = [ci.spinel_toolchain_shard(tests, k, units=units) for k in range(ci.SPINEL_TOOLCHAIN_SHARDS)]
        self.assertEqual(sorted(t for s in shards for t in s), sorted(tests))
        for unit in units:
            present = [t for t in unit if t in tests]
            self.assertEqual(sum(all(t in s for t in present) for s in shards), 1, unit)

    def test_toolchain_shard_prints_nothing_for_an_empty_selection(self):
        out = subprocess.run(
            ["python3", spec.origin, "toolchain-shard", "--shard", "0"],
            input="", capture_output=True, text=True, check=True,
        ).stdout
        self.assertEqual(out, "")

    def test_recorded_seconds_balance_shards_and_the_tables_cover_the_rest(self):
        timings = ci.load_spinel_timings(json.dumps({
            "toolchain": {"t00": 900, "t01": "slow", "t02": -1, "t03": True, "t04": float("inf"), "t05": 10**1000, ci.SPINEL_TOOLCHAIN_TAIL: 1},
            "framework": {"spinel_pg_db": 2000},
            "other": {"x": 1},
        }))
        self.assertEqual(timings, {"toolchain": {"t00": 900, ci.SPINEL_TOOLCHAIN_TAIL: 1}, "framework": {"spinel_pg_db": 2000}})
        self.assertEqual(ci.spinel_toolchain_seconds("t00", timings), 900)
        self.assertEqual(ci.spinel_toolchain_seconds("t01", timings), ci.SPINEL_TOOLCHAIN_DEFAULT_SECONDS)
        self.assertEqual(
            ci.spinel_toolchain_seconds("real_blog_spinel_tests_pass", timings),
            ci.SPINEL_TOOLCHAIN_SECONDS["real_blog_spinel_tests_pass"],
        )
        tests = [f"t{i:02}" for i in range(12)]
        shards = [ci.spinel_toolchain_shard(tests, k, timings=timings) for k in range(ci.SPINEL_TOOLCHAIN_SHARDS)]
        self.assertEqual(sorted(t for s in shards for t in s), tests)
        self.assertIn(["t00"], shards)
        alone = [s for s in ci.spinel_framework_shards(ci.SPINEL_TESTS, timings=timings) if "spinel_pg_db" in s["tests"]]
        self.assertEqual(alone[0]["tests"], ["spinel_pg_db"])
        for raw in ["", "not json", "[]", '{"toolchain": []}']:
            with self.subTest(raw=raw):
                self.assertEqual(ci.load_spinel_timings(raw), {})
                self.assertEqual(
                    ci.spinel_toolchain_shard(tests, 0, timings=ci.load_spinel_timings(raw)),
                    ci.spinel_toolchain_shard(tests, 0),
                )

    def test_bundled_tests_recorded_with_their_compile_share_spread_across_shards(self):
        # #1781: a test whose contract runs from a shared bundle finishes in well under a second, and
        # recording only that put every bundled test on one shard, which then paid all their compiles.
        heavy = {"heavy0": 600, "heavy1": 500, "heavy2": 400}
        bundled = [f"bundled{i:02}" for i in range(48)]
        share = 60
        true_cost = {**heavy, **{t: 1 + share for t in bundled}}
        tests = sorted(true_cost)
        threads = ci.SPINEL_TOOLCHAIN_THREADS

        def ends(recorded):
            timings = {"toolchain": {**heavy, **{t: recorded for t in bundled}}}
            # Not the live shard count: the bounds below are drawn for four shards beside these three heavy tests.
            shards = [ci.spinel_toolchain_shard(tests, k, count=4, timings=timings) for k in range(4)]
            self.assertEqual(sorted(t for s in shards for t in s), tests)
            tail = [0, 0, 0, ci.SPINEL_TOOLCHAIN_TAIL_SECONDS * threads]
            return [max((sum(true_cost[t] for t in s) + tail[k]) / threads, max(true_cost[t] for t in s)) for k, s in enumerate(shards)]

        self.assertGreater(max(ends(recorded=1)), max(heavy.values()) + share)
        self.assertLessEqual(max(ends(recorded=1 + share)), max(heavy.values()) + share)

    def test_run_tests_charges_each_bundled_test_its_share_of_the_bundle(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "records.jsonl"
            bundle = Path(tmp) / "bundle"
            bundle.mkdir()
            for raw, expected in [
                ('{"a": 120.4, "c": 50, "b": "slow", "d": -1}', {"a": 120, "b": 1}),
                ("not json", {"a": 1, "b": 1}),
                ("[]", {"a": 1, "b": 1}),
                (None, {"a": 1, "b": 1}),
            ]:
                with self.subTest(raw=raw):
                    out.unlink(missing_ok=True)
                    (bundle / "seconds.json").unlink(missing_ok=True)
                    if raw is not None:
                        (bundle / "seconds.json").write_text(raw)
                    env = {**os.environ, "CI_SPINEL_TIMINGS_OUT": str(out), "RH_SPINEL_BUNDLE": str(bundle)}
                    subprocess.run(
                        ["python3", spec.origin, "run-tests", "--kind", "toolchain", "--parallel", "2",
                         "--", "true"],
                        input="a\nb\n", capture_output=True, text=True, env=env, check=True,
                    )
                    records = [json.loads(line) for line in out.read_text().splitlines()]
                    self.assertEqual({r["name"]: r["seconds"] for r in records}, expected)

    def test_run_tests_stops_at_the_deadline_with_the_tests_children_and_records_a_floor(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "records.jsonl"
            env = {**os.environ, "CI_SPINEL_TIMINGS_OUT": str(out), "CI_SPINEL_DEADLINE": str(int(time.time()) + 2)}
            start = time.monotonic()
            run = subprocess.run(
                ["python3", spec.origin, "run-tests", "--kind", "toolchain", "--parallel", "1",
                 "--", "sh", "-c", "sleep 60 & wait", "sh"],
                input="slow\nlate\n", capture_output=True, text=True, env=env,
            )
            # Not a PID check on the sleep: killed, it can stay a zombie; its end shows as the pipes it holds closing.
            self.assertLess(time.monotonic() - start, 30, run)
            self.assertEqual(run.returncode, 1, run)
            self.assertIn("::error::slow stopped at this shard's deadline", run.stdout)
            self.assertIn("::error::late not started: past this shard's deadline", run.stdout)
            records = [json.loads(line) for line in out.read_text().splitlines()]
            self.assertEqual([(r["name"], r.get("timed_out")) for r in records], [("slow", True)])

    def test_timed_charges_a_suite_the_bundle_seconds_written_while_it_ran(self):
        with tempfile.TemporaryDirectory() as tmp:
            out, bundle, cases = Path(tmp) / "records.jsonl", Path(tmp) / "bundle", Path(tmp) / "cases"
            bundle.mkdir()
            cases.mkdir()
            (cases / "k1.json").write_text('{"test": "suite::a"}')
            (cases / "k2.json").write_text('{"test": "suite::a"}')
            (cases / "k3.json").write_text("not json")
            env = {**os.environ, "CI_SPINEL_TIMINGS_OUT": str(out), "RH_SPINEL_BUNDLE": str(bundle)}
            seconds = '{"suite::a": 40, "other::b": 99}'
            subprocess.run(
                ["python3", spec.origin, "timed", "--kind", "framework", "--name", "suite", "--charge-cases", str(cases),
                 "--", "sh", "-c", f"echo '{seconds}' > {bundle}/seconds.json"],
                env=env, check=True,
            )
            self.assertEqual([json.loads(line)["seconds"] for line in out.read_text().splitlines()], [40])

    def test_merge_averages_passing_records_into_the_last_seconds(self):
        merged = ci.merge_timings(
            {"toolchain": {"a": 100, "b": 50}},
            [
                {"kind": "toolchain", "name": "a", "seconds": 200, "ok": True},
                {"kind": "toolchain", "name": "b", "seconds": 5, "ok": False},
                {"kind": "toolchain", "name": "c", "seconds": 0, "ok": True},
                {"kind": "framework", "name": "d", "seconds": 30, "ok": True},
                {"kind": "elsewhere", "name": "e", "seconds": 30, "ok": True},
                {"kind": "framework", "name": "f", "seconds": "30", "ok": True},
                {"kind": "framework", "name": "g", "seconds": float("nan"), "ok": True},
                {"kind": [], "name": "h", "seconds": 30, "ok": True},
            ],
        )
        self.assertEqual(merged, {"toolchain": {"a": 150, "b": 50}, "framework": {"d": 30}})

    def test_merge_averages_a_passing_toolchain_tests_cpu_seconds_apart(self):
        merged = ci.merge_timings(
            {"toolchain": {"a": 300}, "toolchain_cpu": {"a": 100}},
            [
                {"kind": "toolchain", "name": "a", "seconds": 500, "ok": True, "cpu": 200},
                {"kind": "toolchain", "name": "b", "seconds": 90, "ok": True, "cpu": 40.4},
                {"kind": "toolchain", "name": "c", "seconds": 900, "ok": False, "timed_out": True},
                {"kind": "toolchain", "name": "d", "seconds": 50, "ok": False, "cpu": 10},
                {"kind": "framework", "name": "e", "seconds": 30, "ok": True, "cpu": 30},
            ],
        )
        self.assertEqual(merged["toolchain_cpu"], {"a": 150, "b": 40})
        self.assertEqual(merged["toolchain"], {"a": 400, "b": 90, "c": 900})
        self.assertEqual(ci.load_spinel_timings(json.dumps(merged))["toolchain_cpu"], {"a": 150, "b": 40})

    def test_cpu_seconds_place_tests_where_wall_seconds_misled(self):
        # Wall seconds measured beside other tests: all four took as long, but a and b kept every thread busy.
        tests = ["a", "b", "c", "d"]
        wall = {"toolchain": {**{t: 400 for t in tests}, ci.SPINEL_TOOLCHAIN_TAIL: 1}}
        cpu = {**wall, "toolchain_cpu": {"a": 1600, "b": 1600, "c": 100, "d": 100}}
        shards = [ci.spinel_toolchain_shard(tests, k, count=2, timings=cpu) for k in range(2)]
        self.assertEqual(sorted(sorted(s) for s in shards), [["a", "c"], ["b", "d"]])
        # No shard ends before its longest test, whatever its CPU seconds.
        lone = {"toolchain": {"long": 900, "x": 100, "y": 100, ci.SPINEL_TOOLCHAIN_TAIL: 1}, "toolchain_cpu": {"long": 900, "x": 400, "y": 400}}
        shards = [ci.spinel_toolchain_shard(["long", "x", "y"], k, count=2, timings=lone) for k in range(2)]
        self.assertIn(["long"], shards)

    def test_equal_tests_fill_every_shard(self):
        tests = [f"t{i:02}" for i in range(12)]
        timings = {"toolchain": {t: 400 for t in tests}, "toolchain_cpu": {t: 400 for t in tests}}
        shards = [ci.spinel_toolchain_shard(tests, k, timings=timings) for k in range(ci.SPINEL_TOOLCHAIN_SHARDS)]
        self.assertTrue(all(shards), shards)
        self.assertEqual(sorted(t for s in shards for t in s), tests)

    def test_run_tests_records_cpu_seconds_with_the_bundle_share(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "records.jsonl"
            bundle = Path(tmp) / "bundle"
            bundle.mkdir()
            (bundle / "seconds.json").write_text('{"a": 30, "b": 10}')
            (bundle / "cpu.json").write_text('{"cpu": 200}')
            env = {**os.environ, "CI_SPINEL_TIMINGS_OUT": str(out), "RH_SPINEL_BUNDLE": str(bundle)}
            subprocess.run(
                ["python3", spec.origin, "run-tests", "--kind", "toolchain", "--parallel", "2", "--", "true"],
                input="a\nb\nc\n", capture_output=True, text=True, env=env, check=True,
            )
            cpu = {r["name"]: r["cpu"] for r in map(json.loads, out.read_text().splitlines())}
            self.assertEqual({k: round(v) for k, v in cpu.items()}, {"a": 150, "b": 50, "c": 0})
            self.assertLess(cpu["c"], 1)

    def test_run_tests_runs_a_test_that_failed_beside_a_shared_build_again_alone(self):
        with tempfile.TemporaryDirectory() as tmp:
            bundle = Path(tmp) / "bundle"
            bundle.mkdir()
            (bundle / "seconds.json").write_text('{"b": 30}')
            (bundle / "cpu.json").write_text('{"cpu": 60}')
            out = Path(tmp) / "records.jsonl"
            env = {**os.environ, "RH_SPINEL_BUNDLE": str(bundle), "CI_SPINEL_TIMINGS_OUT": str(out)}
            # b fails only beside the shared build; c fails alone too.
            run = subprocess.run(
                ["python3", spec.origin, "run-tests", "--kind", "toolchain", "--parallel", "2",
                 "--", "sh", "-c", '[ "$1" != c ] && { [ -z "$RH_SPINEL_BUNDLE" ] || [ "$1" != b ]; }', "sh"],
                input="a\nb\nc\n", capture_output=True, text=True, env=env,
            )
            self.assertEqual(run.returncode, 1)
            self.assertIn("2 failed beside a shared build; each runs again alone", run.stdout)
            self.assertIn("2 passed, 1 failed", run.stdout)
            self.assertIn("::error::c failed", run.stdout)
            self.assertNotIn("::error::b failed", run.stdout)
            # The recovered record carries b's share of the shared build, which its failed record did not keep.
            recovered = [r for r in map(json.loads, out.read_text().splitlines()) if r["name"] == "b" and r["ok"]]
            self.assertEqual(len(recovered), 1)
            self.assertGreaterEqual(recovered[0]["seconds"], 30)
            self.assertGreaterEqual(recovered[0]["cpu"], 60)

    def test_cpu_of_writes_the_commands_cpu_seconds_with_its_children(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "nested" / "cpu.json"
            busy = "i=0; while [ $i -lt 300000 ]; do i=$((i+1)); done"
            run = subprocess.run(
                ["python3", spec.origin, "cpu-of", "--out", str(out), "--", "sh", "-c", f"sh -c '{busy}'; exit 3"],
                capture_output=True, text=True,
            )
            self.assertEqual(run.returncode, 3)
            self.assertGreater(json.loads(out.read_text())["cpu"], 0.1)

    def test_a_stopped_tests_seconds_only_raise_its_last_value(self):
        merged = ci.merge_timings(
            {"framework": {"slow": 100, "quick": 500}},
            [
                {"kind": "framework", "name": "slow", "seconds": 300, "ok": False, "timed_out": True},
                {"kind": "framework", "name": "quick", "seconds": 200, "ok": False, "timed_out": True},
                {"kind": "framework", "name": "new", "seconds": 90, "ok": False, "timed_out": True},
            ],
        )
        self.assertEqual(merged, {"toolchain": {}, "framework": {"slow": 200, "quick": 500, "new": 90}})

    def test_a_reused_builds_seconds_only_raise_its_last_value(self):
        records = [
            {"kind": "toolchain", "name": "heavy", "seconds": 4, "ok": True, "cpu": 6, "reused": True},
            {"kind": "toolchain", "name": "grown", "seconds": 300, "ok": True, "cpu": 200, "reused": True},
            {"kind": "toolchain", "name": "new", "seconds": 4, "ok": True, "cpu": 6, "reused": True},
            {"kind": "toolchain", "name": "compiled", "seconds": 300, "ok": True, "cpu": 200},
        ]
        # As a test stopped at the deadline leaves it: seconds, and no CPU seconds.
        records.append({"kind": "toolchain", "name": "stopped", "seconds": 4, "ok": True, "cpu": 6, "reused": True})
        previous = {name: 100 for name in ("grown", "compiled")} | {"heavy": 600}
        merged = ci.merge_timings({"toolchain": {**previous, "stopped": 600}, "toolchain_cpu": previous}, records)
        self.assertEqual(merged["toolchain"], {"heavy": 600, "grown": 200, "compiled": 200, "stopped": 600})
        self.assertEqual(merged["toolchain_cpu"], {"heavy": 600, "grown": 150, "compiled": 150})

    def test_timed_marks_a_suite_one_of_whose_tests_reused_a_build(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "records.jsonl"
            env = {**os.environ, "CI_SPINEL_TIMINGS_OUT": str(out)}
            Path(f"{out}.reused").write_text("one::a\n")
            for suite in ("one", "two"):
                cases = Path(tmp) / suite
                cases.mkdir()
                (cases / "k.json").write_text(json.dumps({"test": f"{suite}::a"}))
                subprocess.run(
                    ["python3", spec.origin, "timed", "--kind", "framework", "--name", suite, "--charge-cases", str(cases), "--", "true"],
                    env=env, check=True,
                )
            reused = {r["name"]: r.get("reused") for r in map(json.loads, out.read_text().splitlines())}
            self.assertEqual(reused, {"one": True, "two": None})

    def test_run_tests_marks_the_tests_whose_build_was_reused(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "records.jsonl"
            env = {**os.environ, "CI_SPINEL_TIMINGS_OUT": str(out)}
            env.pop("RH_SPINEL_BUNDLE", None)
            # As the harness does: the test names itself while it runs.
            subprocess.run(
                ["python3", spec.origin, "run-tests", "--kind", "toolchain", "--parallel", "2",
                 "--", "sh", "-c", '[ "$1" != a ] || echo a >> "$CI_SPINEL_TIMINGS_OUT.reused"', "sh"],
                input="a\nb\n", capture_output=True, text=True, env=env, check=True,
            )
            reused = {r["name"]: r.get("reused") for r in map(json.loads, out.read_text().splitlines())}
            self.assertEqual(reused, {"a": True, "b": None})

    def test_timing_commands_record_runs_and_keep_failures(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = {**os.environ, "CI_SPINEL_TIMINGS_OUT": f"{tmp}/runs/toolchain-0.jsonl"}
            run = subprocess.run(
                ["python3", spec.origin, "run-tests", "--kind", "toolchain", "--parallel", "2",
                 "--", "sh", "-c", '[ "$2" != b ]', "sh", "--exact"],
                input="a\nb\n", capture_output=True, text=True, env=env,
            )
            self.assertEqual(run.returncode, 1)
            self.assertIn("::error::b failed", run.stdout)
            timed = subprocess.run(
                ["python3", spec.origin, "timed", "--kind", "toolchain", "--name", "tail",
                 "--", "sh", "-c", "sleep 1"],
                env=env,
            )
            self.assertEqual(timed.returncode, 0)
            records = [json.loads(line) for line in Path(env["CI_SPINEL_TIMINGS_OUT"]).read_text().splitlines()]
            self.assertEqual(
                sorted((r["name"], r["ok"]) for r in records),
                [("a", True), ("b", False), ("tail", True)],
            )
            self.assertTrue(all(r["seconds"] >= 1 for r in records))
            Path(f"{tmp}/previous.json").write_text('{"toolchain": {"tail": 3}}')
            for previous in [f"{tmp}/previous.json", f"{tmp}/missing.json"]:
                with self.subTest(previous=previous):
                    subprocess.run(
                        ["python3", spec.origin, "merge-timings", "--previous", previous,
                         "--records", f"{tmp}/runs", "--out", f"{tmp}/out/merged.json"],
                        check=True, capture_output=True,
                    )
                    merged = json.loads(Path(f"{tmp}/out/merged.json").read_text())
                    self.assertEqual(merged["toolchain"]["tail"], 2 if previous.endswith("previous.json") else 1)

    def test_toolchain_tests_run_outside_cargo_with_its_stack_size(self):
        import tomllib
        root = Path(__file__).parents[1]
        stack = tomllib.loads((root / ".cargo/config.toml").read_text())["env"]["RUST_MIN_STACK"]
        workflow = (root / ".github/workflows/ci.yml").read_text()
        producer = re.search(
            r"(?ms)^  spinel-toolchain-build:\n(.*?)(?=^  [\w-]+:|\Z)", workflow
        ).group(1)
        job = re.search(r"(?ms)^  spinel-toolchain:\n(.*?)(?=^  [\w-]+:|\Z)", workflow).group(1)
        self.assertIn("ci-spinel-toolchain.py build", producer)
        self.assertIn("ci-spinel-toolchain.py restore", job)
        self.assertIn("run-tests --kind toolchain", job)
        self.assertIn(f'RUST_MIN_STACK: "{stack}"', job)
        self.assertNotIn("cargo test --test spinel_toolchain --no-run", job)

    def test_spinel_framework_shards_cover_each_selected_suite_once(self):
        shards = ci.spinel_framework_shards(ci.SPINEL_TESTS)
        self.assertEqual([s["shard"] for s in shards], [0, 1, 2, 3, 4])
        self.assertEqual(
            sorted(t for s in shards for t in s["tests"]), sorted(ci.SPINEL_TESTS)
        )
        loads = [sum(map(ci.spinel_test_seconds, s["tests"])) for s in shards]
        self.assertLess(max(loads) - min(loads), max(ci.SPINEL_TEST_SECONDS.values()))
        self.assertEqual(
            ci.spinel_framework_shards(["spinel_pg_db"]),
            [{"shard": 0, "tests": ["spinel_pg_db"], "budget": 1620, "timeout_minutes": 30}],
        )

    def test_a_suite_longer_than_the_fixed_budget_gets_a_budget_that_covers_it(self):
        # #2201: solid_queue_durability recorded 1810 s against a 1620 s budget, and spinel_pg_db runs alone after it.
        timings = {"framework": {"solid_queue_durability": 1810, "spinel_pg_db": 438}}
        shards = ci.spinel_framework_shards(["solid_queue_durability", "spinel_pg_db", "param_binds"], count=1, timings=timings)
        self.assertEqual(ci.spinel_framework_seconds(shards[0]["tests"], timings), 1810 + 438)
        self.assertEqual(shards[0]["budget"], ci.math.ceil((1810 + 438) * ci.SPINEL_BUDGET_MARGIN))
        self.assertEqual(shards[0]["timeout_minutes"], ci.math.ceil(shards[0]["budget"] / 60) + 3)
        # A toolchain test past the fixed deadline (view_component's native build in Full validation, say).
        tests = [f"t{i:02}" for i in range(20)]
        timings = {"toolchain": {"t00": 2000}}
        shards, seconds = ci.spinel_toolchain_plan(tests, timings=timings)
        budgets = [ci.spinel_budget(s, ci.SPINEL_TOOLCHAIN_BUDGET, 1) for s in seconds]
        mine = next(k for k, shard in enumerate(shards) if "t00" in shard)
        # (beside the shard's other tests it runs at three quarters of its speed)
        self.assertEqual(round(seconds[mine]), 2667)
        self.assertEqual(budgets[mine], {"budget": 4000, "timeout_minutes": 68})
        self.assertTrue(all(b["budget"] == ci.SPINEL_TOOLCHAIN_BUDGET for k, b in enumerate(budgets) if k != mine))

    def test_a_shards_budget_follows_its_planned_total(self):
        # Many suites none of which passes the fixed budget alone: they run four at a time, so a shard takes their total over four.
        suites = [f"suite{i}" for i in range(8)]
        for each in (800, 1000, 1200):
            with self.subTest(each=each):
                timings = {"framework": {s: each for s in suites}}
                (shard,) = ci.spinel_framework_shards(suites, count=1, timings=timings)
                planned = 8 * each / ci.SPINEL_FRAMEWORK_PARALLEL
                self.assertEqual(shard["budget"], max(ci.math.ceil(planned * 1.5), ci.SPINEL_FRAMEWORK_BUDGET))
        # A toolchain shard ends once its CPU seconds are spread over its cores, as the plan places tests.
        tests = [f"t{i:02}" for i in range(10)]
        timings = {"toolchain": {t: 600 for t in tests}, "toolchain_cpu": {t: 1000 for t in tests}}
        shards, seconds = ci.spinel_toolchain_plan(tests, count=2, timings=timings)
        self.assertEqual([len(s) for s in shards], [5, 5])
        # (and the last one, tiny_api's gate after them)
        tail = ci.SPINEL_TOOLCHAIN_TAIL_SECONDS * ci.SPINEL_TOOLCHAIN_THREADS
        self.assertEqual(seconds, [5 * 1000 / ci.SPINEL_TOOLCHAIN_CORES, (5 * 1000 + tail) / ci.SPINEL_TOOLCHAIN_CORES])
        self.assertEqual(ci.spinel_budget(seconds[0], ci.SPINEL_TOOLCHAIN_BUDGET, 1), {"budget": 2500, "timeout_minutes": 43})
        # Each shard's own list is the plan's: the budgets are sized on the tests the shard then runs.
        units = [["t01", "t02", "t03"]]
        for count in (2, ci.SPINEL_TOOLCHAIN_SHARDS):
            planned = ci.spinel_toolchain_plan(tests, count=count, timings=timings, units=units)[0]
            self.assertEqual(planned, [ci.spinel_toolchain_shard(tests, k, count=count, timings=timings, units=units) for k in range(count)])
        # Never past the cap, inside GitHub's six-hour job limit.
        self.assertEqual(ci.spinel_budget(10**5, ci.SPINEL_FRAMEWORK_BUDGET, 3), {"budget": 5400, "timeout_minutes": 93})
        self.assertLess(93, 360)

    def test_a_framework_shards_budget_covers_its_suites_running_in_waves(self):
        # Five 1200 s suites a shard, four at a time: the fifth starts when one of the first four ends.
        suites = [f"suite{i:02}" for i in range(25)]
        timings = {"framework": {s: 1200 for s in suites}}
        shards = ci.spinel_framework_shards(suites, timings=timings)
        self.assertEqual([len(s["tests"]) for s in shards], [5] * 5)
        for shard in shards:
            self.assertEqual(ci.spinel_framework_seconds(shard["tests"], timings), 2400)
            self.assertEqual(shard["budget"], 3600)
        # In the script's order: longest recorded first, so a long suite listed last still starts in the first wave.
        timings = {"framework": {"a": 1000, **{s: 300 for s in "bcdef"}}}
        self.assertEqual(ci.spinel_framework_seconds(list("bcdefa"), timings), 1000)
        # An unrecorded suite starts last there, whatever its table seconds (181 s for param_binds; first, the shard took 200 s).
        self.assertEqual(ci.spinel_framework_seconds(["param_binds", *"bcdef"], {"framework": {s: 100 for s in "bcdef"}}), 100 + 181)

    def test_a_shards_budget_covers_its_tests_running_in_waves_on_its_threads(self):
        # Five 2000 s tests a shard, on four threads: the fifth starts when one of the first four ends.
        count = ci.SPINEL_TOOLCHAIN_SHARDS
        tests = [f"t{i:02}" for i in range(5 * count)]
        timings = {"toolchain": {t: 2000 for t in tests}, "toolchain_cpu": {t: 1000 for t in tests}}
        shards, seconds = ci.spinel_toolchain_plan(tests, timings=timings)
        self.assertEqual([len(s) for s in shards], [5] * count)
        self.assertEqual(seconds, [4000] * (count - 1) + [4000 + ci.SPINEL_TOOLCHAIN_TAIL_SECONDS])
        for planned in seconds:
            budget = ci.spinel_budget(planned, ci.SPINEL_TOOLCHAIN_BUDGET, 1)["budget"]
            self.assertGreaterEqual(budget, min(4000 * ci.SPINEL_BUDGET_MARGIN, ci.SPINEL_BUDGET_CAP))
        # Longest first, as the threads start them: a long test listed last would end a wave later.
        timings = {"toolchain": {"a": 1000, "b": 300, "c": 300, "d": 300, "e": 300, "f": 300}}
        timings["toolchain_cpu"] = {t: s / 2 for t, s in timings["toolchain"].items()}
        (planned,) = ci.spinel_toolchain_plan(list("abcdef"), count=1, timings=timings)[1]
        self.assertEqual(round(planned), 1333)

    def test_a_shard_with_one_long_test_takes_others_beside_it(self):
        # On one thread of four it leaves three idle. Not as many as elsewhere where it is what ends last: each slows it.
        tests = ["long", *(f"t{i:02}" for i in range(28))]
        def beside(long):
            timings = {"toolchain": {t: 100 for t in tests} | {"long": long}, "toolchain_cpu": {t: 100 for t in tests} | {"long": long}}
            shards, _ = ci.spinel_toolchain_plan(tests, count=3, timings=timings)
            return [len(s) - 1 for s in shards if "long" in s][0], max(len(s) for s in shards)
        few, most = beside(300)
        self.assertGreater(few, 2)
        self.assertLess(few, most)
        self.assertEqual(beside(5000)[0], 0)

    def test_a_test_the_kept_seconds_lack_takes_the_committed_ones(self):
        with tempfile.TemporaryDirectory() as tmp:
            kept, committed = Path(tmp) / "kept.json", Path(tmp) / "committed.json"
            committed.write_text(json.dumps({"framework": {"a": 900, "b": 50}, "toolchain": {"t": 70}}))
            self.assertEqual(
                ci.spinel_timings_over_committed(kept, committed), {"framework": {"a": 900, "b": 50}, "toolchain": {"t": 70}}
            )
            kept.write_text(json.dumps({"framework": {"b": 60, "c": 5}}))
            self.assertEqual(
                ci.spinel_timings_over_committed(kept, committed), {"framework": {"a": 900, "b": 60, "c": 5}, "toolchain": {"t": 70}}
            )
        seeds = ci.spinel_timings_over_committed("missing")
        self.assertGreater(len(seeds["framework"]), 90)
        self.assertGreater(len(seeds["toolchain"]), 250)

    def test_missing_timings_keep_the_fixed_budgets(self):
        tests = [f"t{i:02}" for i in range(40)] + list(ci.SPINEL_TOOLCHAIN_SECONDS)
        for raw in ["", "not json", "[]", '{"framework": [], "toolchain": "slow"}']:
            with self.subTest(raw=raw):
                timings = ci.load_spinel_timings(raw)
                for shard in ci.spinel_framework_shards(ci.SPINEL_TESTS, timings=timings):
                    self.assertEqual((shard["budget"], shard["timeout_minutes"]), (1620, 30), shard["tests"])
                out = subprocess.run(
                    ["python3", spec.origin, "toolchain-budgets"],
                    input="\n".join(tests), capture_output=True, text=True, check=True,
                    # Not a CI_SPINEL_TIMINGS_FILE left in the environment: the planner reads it before CI_SPINEL_TIMINGS.
                    env={k: v for k, v in os.environ.items() if k not in ("GITHUB_OUTPUT", "CI_SPINEL_TIMINGS_FILE")}
                    | {"CI_SPINEL_TIMINGS": raw},
                ).stdout
                self.assertEqual(out, "budgets=" + json.dumps([{"budget": 1440, "timeout_minutes": 25}] * ci.SPINEL_TOOLCHAIN_SHARDS, separators=(",", ":")) + "\n")

    def test_advisory_ledger_extras_never_claim_complete_under_coe(self):
        # continue-on-error makes needs.*.result=success even when a matrix
        # cell failed; without a trustworthy job-level proof, complete stays
        # false while extras remain advisory.
        ledger = ci.select(["src/emit/go.rs"])
        self.assertTrue(ledger["extras_advisory"])
        needs = self.needs(ledger)
        needs["compare-extra"] = {"result": "success", "outputs": {"execution": "success"}}
        needs["smoke-extra"] = {"result": "success", "outputs": {"execution": "success"}}
        failures, complete = ci.check_results(ledger, needs)
        self.assertEqual(failures, [])
        self.assertFalse(complete)
        full = ci.select([], full=True)
        self.assertTrue(full["extras_advisory"])
        self.assertEqual(ci.check_results(full, self.needs(full))[0], [])
        self.assertFalse(ci.check_results(full, self.needs(full))[1])
        focused = ci.select([], focus_extras=("go",))
        self.assertFalse(focused["extras_advisory"])
        self.assertEqual(ci.check_results(focused, self.needs(focused)), ([], True))

    def test_unselected_jobs_may_skip_but_planner_must_succeed(self):
        for lane in ({}, {"spinel_lane": True}, {"full": True}):
            with self.subTest(lane=lane):
                plan = ci.select([], **lane)
                needs = self.needs(plan)
                for job in ["build-wasm", "compare", "browser-smoke-typescript", "assemble-site"]:
                    if job not in plan["jobs"]:
                        needs[job] = {"result": "skipped"}
                failures, complete = ci.check_results(plan, needs)
                self.assertEqual(failures, [])
                # Full keeps advisory ledger extras → incomplete; floor /
                # Spinel-lane plans can still claim complete.
                if plan.get("extras_advisory"):
                    self.assertFalse(complete)
                else:
                    self.assertTrue(complete)
                self.assertEqual(ci.check_results(plan, needs, compact=True), ([], True))
                needs["plan"]["result"] = "failure"
                self.assertTrue(ci.check_results(plan, needs)[0])

    def test_compact_gate_ignores_unselected_publication_lanes(self):
        plan = ci.select(["src/analyze/call.rs"])
        needs = self.needs(plan)
        needs["compare"] = {"result": "skipped"}
        needs["browser-smoke-typescript"] = {"result": "skipped"}
        self.assertEqual(ci.check_results(plan, needs, compact=True), ([], True))
        owned = ci.select(["src/emit/rust.rs"])
        needs = self.needs(owned)
        needs["compare"]["result"] = "failure"
        self.assertTrue(ci.check_results(owned, needs, compact=True)[0])


class Workflow(unittest.TestCase):
    def job(self, name):
        workflow = (Path(__file__).parents[1] / ".github/workflows/ci.yml").read_text()
        return re.search(rf"(?ms)^  {name}:\n(.*?)(?=^  [\w-]+:|\Z)", workflow)[1]

    def test_full_validation_reads_and_writes_its_own_timings_key(self):
        workflow = (Path(__file__).parents[1] / ".github/workflows/ci.yml").read_text()
        self.assertIn("\n  SPINEL_TIMINGS_KEY: ${{ inputs.full && 'spinel-full-timings' || 'spinel-timings' }}\n", workflow)
        # Not a prefix of each other: a push run's restore-keys would otherwise take Full validation's seconds.
        self.assertFalse("spinel-full-timings-".startswith("spinel-timings-"))
        # The plan and the merge read the run's own key first; Full validation starts from the push runs' until it has its own.
        restore = (
            "          key: ${{ env.SPINEL_TIMINGS_KEY }}-${{ github.run_id }}\n"
            "          restore-keys: |\n"
            "            ${{ env.SPINEL_TIMINGS_KEY }}-\n"
            "            spinel-timings-\n"
        )
        self.assertIn(restore, self.job("plan"))
        merge = self.job("spinel-timings")
        self.assertIn(restore, merge)
        # A roll's lanes ran on the candidate: their seconds are not the pinned revision's.
        self.assertIn(" && inputs.spinel_baseline == '' && github.ref == 'refs/heads/main' && github.event_name != 'pull_request' && ", merge.split("\n    if: ")[1].split("\n")[0])
        self.assertIn("          key: ${{ env.SPINEL_TIMINGS_KEY }}-${{ github.run_id }}-${{ github.run_attempt }}\n", merge)
        self.assertEqual(len(re.findall(r"key: spinel-timings-", workflow)), 0)

    def test_each_spinel_shard_stops_at_the_budget_the_plan_gave_it(self):
        framework = self.job("spinel-framework")
        self.assertIn("    timeout-minutes: ${{ matrix.timeout_minutes }}\n", framework)
        self.assertIn("          CI_SPINEL_FRAMEWORK_BUDGET: ${{ matrix.budget }}\n        run: scripts/ci-spinel-framework.sh\n", framework)
        toolchain = self.job("spinel-toolchain")
        budgets = "fromJSON(needs.spinel-toolchain-plan.outputs.budgets)[matrix.shard]"
        self.assertIn(f"    timeout-minutes: ${{{{ {budgets}.timeout_minutes }}}}\n", toolchain)
        self.assertIn(f"          BUDGET: ${{{{ {budgets}.budget }}}}\n", toolchain)
        self.assertIn('CI_SPINEL_DEADLINE=$(( $(date +%s) + BUDGET ))', toolchain)
        # Sized from what each shard plans with: the same timings, tests and units.
        plan = self.job("spinel-toolchain-plan")
        self.assertIn("      budgets: ${{ steps.budgets.outputs.budgets }}\n", plan)
        self.assertIn("          CI_SPINEL_TIMINGS: ${{ needs.plan.outputs.spinel-timings }}\n", plan)
        self.assertIn('toolchain-budgets --units "$RUNNER_TEMP/bundle-plan/bundle-plan.json" < "$RUNNER_TEMP/bundle-plan/tests.txt"', plan)
        self.assertLess(plan.index("id: budgets"), plan.index("id: upload"))
        self.assertIn("          CI_SPINEL_TIMINGS: ${{ needs.plan.outputs.spinel-timings }}\n", toolchain)
        self.assertIn('--units "$RUNNER_TEMP/bundle-plan/bundle-plan.json"', toolchain)
        # The suites the framework script runs alone are the ones the budget adds whole.
        script = (Path(__file__).parents[1] / "scripts/ci-spinel-framework.sh").read_text()
        alone = re.search(r'case "\$suite" in ([\w|]+)\) serial\+=', script)[1]
        self.assertEqual(tuple(alone.split("|")), ci.SPINEL_FRAMEWORK_SERIAL)
        self.assertIn('budget=${CI_SPINEL_FRAMEWORK_BUDGET:-1620}', script)

    def test_tiny_api_runs_on_the_shard_the_plan_counts_it_on(self):
        workflow = (Path(__file__).parents[1] / ".github/workflows/ci.yml").read_text()
        job = re.search(r"(?ms)^  spinel-toolchain:\n(.*?)(?=^  [\w-]+:|\Z)", workflow)[1]
        shards = re.search(r"shard: \[([0-9, ]+)\]", job)[1]
        self.assertEqual([int(n) for n in shards.split(",")], list(range(ci.SPINEL_TOOLCHAIN_SHARDS)))
        gate = re.search(r"- name: run tiny_api spinel_gate_ --ignored\n\s+if: \$\{\{ !cancelled\(\) && matrix.shard == (\d+) \}\}", job)
        self.assertIsNotNone(gate, "the tiny_api step's shard condition moved")
        self.assertEqual(int(gate[1]), ci.SPINEL_TOOLCHAIN_SHARDS - 1)

    def test_jruby_runs_cleanup_after_runtime_setup(self):
        workflow = (Path(__file__).parents[1] / ".github/workflows/ci.yml").read_text()
        job = re.search(
            r"(?ms)^  compare-jruby:\n(.*?)(?=^  [\w-]+:|\Z)", workflow
        )[1]
        probe = "jruby tests/support/jdbc_cleanup_failures.rb"
        steps = re.split(r"(?m)^      - ", job)[1:]
        step = next((s for s in steps if f"          {probe}\n" in s), None)
        self.assertIsNotNone(step, "compare-jruby must execute the cleanup probe")
        self.assertNotIn("continue-on-error:", job)
        self.assertNotIn("\n        if:", step)
        install = "jruby -S gem install jdbc-sqlite3 --no-document"
        self.assertIn(f"\n          {install}\n", step)
        self.assertLess(
            job.index("java-version: '21'"), job.index("ruby-version: 'jruby-10.0'")
        )
        self.assertLess(job.index("ruby-version: 'jruby-10.0'"), job.index(install))
        self.assertLess(step.index(install), step.index(probe))
        self.assertLess(job.index(probe), job.index("ruby-version: ${{ env.MRI_RUBY }}"))


class MergeTree(unittest.TestCase):
    def test_fixture_ignores_inherited_git_locations(self):
        with git_repository() as (outer, outer_git):
            (outer / "sentinel").write_text("unchanged\n")
            outer_git("add", ".")
            outer_git("commit", "-m", "outer")
            outer_head = outer_git("rev-parse", "HEAD")
            locations = {
                "GIT_DIR": str(outer / ".git"),
                "GIT_COMMON_DIR": str(outer / ".git"),
                "GIT_WORK_TREE": str(outer),
                "GIT_INDEX_FILE": str(outer / ".git/index"),
                "GIT_OBJECT_DIRECTORY": str(outer / ".git/objects"),
                "GIT_ALTERNATE_OBJECT_DIRECTORIES": str(outer / ".git/objects"),
                "GIT_PREFIX": "wrong/",
            }
            with patch.dict(os.environ, {**locations, "CI_FIXTURE_MARKER": "kept"}):
                with git_repository() as (root, git):
                    self.assertEqual(Path(git("rev-parse", "--show-toplevel")), root)
                    self.assertEqual(os.environ["CI_FIXTURE_MARKER"], "kept")
                    (root / "README.md").write_text("base\n")
                    git("add", ".")
                    git("commit", "-m", "base")
                    base = git("rev-parse", "HEAD")
                    (root / "README.md").write_text("changed\n")
                    git("add", ".")
                    git("commit", "-m", "docs")
                    head = git("rev-parse", "HEAD")
                    self.assertEqual(
                        ci.changed_inputs({"before": base}, "push", head),
                        (["README.md"], None),
                    )
                    event_path = root / "event.json"
                    event_path.write_text(json.dumps({"before": base}))
                    output = subprocess.check_output(
                        ["python3", "-B", ci.__file__, "plan"],
                        env={
                            **os.environ,
                            "GITHUB_EVENT_PATH": str(event_path),
                            "GITHUB_EVENT_NAME": "push",
                            # Not inherited: canonical main selects the Spinel lane, not this feature ref.
                            "GITHUB_REF": "refs/heads/feature",
                            "GITHUB_SHA": head,
                            "GITHUB_OUTPUT": os.devnull,
                            "GITHUB_STEP_SUMMARY": os.devnull,
                            "CI_FULL": "false",
                            "CI_PUBLISH": "false",
                            "CI_SPINEL_REVISION": "a" * 40,
                        },
                        text=True,
                    )
                    jobs = next(
                        line[5:]
                        for line in output.splitlines()
                        if line.startswith("jobs=")
                    )
                    self.assertEqual(json.loads(jobs), ci.BASE)
                self.assertEqual(
                    {name: os.environ[name] for name in locations}, locations
                )
            self.assertEqual(outer_git("rev-parse", "HEAD"), outer_head)
            self.assertEqual(outer_git("status", "--porcelain"), "")

    def test_diff_tracks_both_rename_owners_and_deletions(self):
        with git_repository() as (root, git):
            (root / "src/emit").mkdir(parents=True)
            (root / "src/emit/go.rs").write_text("old owner\n")
            git("add", ".")
            git("commit", "-m", "base")
            base = git("rev-parse", "HEAD")
            git("switch", "-c", "feature")
            (root / "src/emit/go.rs").rename(root / "src/emit/swift.rs")
            git("add", ".")
            git("commit", "-m", "rename")
            head = git("rev-parse", "HEAD")
            git("switch", "-")
            git("merge", "--no-ff", "feature", "-m", "merge")
            sha = git("rev-parse", "HEAD")
            event = {"pull_request": {"base": {"sha": base}, "head": {"sha": head}}}
            paths, scope = ci.changed_inputs(event, "pull_request", sha)
            self.assertIsNone(scope)
            self.assertEqual(set(paths), {"src/emit/go.rs", "src/emit/swift.rs"})
            self.assertEqual(ci.select(paths)["extra_compare"], ["swift", "go"])
            with self.assertRaises(ValueError):
                ci.changed_inputs(event, "pull_request", head)

    def test_pr_head_checkout_diffs_against_the_event_base(self):
        with git_repository() as (root, git):
            (root / "src/emit").mkdir(parents=True)
            (root / "src/emit/go.rs").write_text("old owner\n")
            git("add", ".")
            git("commit", "-m", "base")
            base = git("rev-parse", "HEAD")
            git("switch", "-c", "feature")
            (root / "src/emit/go.rs").write_text("new owner\n")
            git("add", ".")
            git("commit", "-m", "feature")
            head = git("rev-parse", "HEAD")
            git("checkout", "--detach", head)
            event = {"pull_request": {"base": {"sha": base}, "head": {"sha": head}}}
            paths, scope = ci.changed_inputs(event, "pull_request", head)
            self.assertIsNone(scope)
            self.assertEqual(paths, ["src/emit/go.rs"])

    def test_merge_tree_survives_a_newer_main_than_the_event_base(self):
        with git_repository() as (root, git):
            (root / "src/analyze").mkdir(parents=True)
            (root / "src/analyze/call.rs").write_text("old\n")
            git("add", ".")
            git("commit", "-m", "base")
            event_base = git("rev-parse", "HEAD")
            git("switch", "-c", "feature")
            (root / "src/analyze/call.rs").write_text("feature\n")
            git("add", ".")
            git("commit", "-m", "feature")
            head = git("rev-parse", "HEAD")
            git("switch", "-")
            (root / "README.md").write_text("main moved\n")
            git("add", ".")
            git("commit", "-m", "main advanced")
            git("merge", "--no-ff", "feature", "-m", "merge")
            sha = git("rev-parse", "HEAD")
            event = {
                "pull_request": {"base": {"sha": event_base}, "head": {"sha": head}}
            }
            paths, scope = ci.changed_inputs(event, "pull_request", sha)
            self.assertIsNone(scope)
            self.assertEqual(paths, ["src/analyze/call.rs"])
            self.assertEqual(ci.select(paths)["jobs"], ci.BASE)
            stale = {"pull_request": {"base": {"sha": head}, "head": {"sha": head}}}
            paths, scope = ci.changed_inputs(stale, "pull_request", sha)
            self.assertEqual(paths, ["src/analyze/call.rs"])


class ProjectScope(unittest.TestCase):
    source = (
        "fn target_files() {\n    shared();\n}\n\n"
        "fn ruby_family_runtime_files() {\n    interpreted();\n}\n\n"
        "fn spinel_files() {\n    native();\n}\n"
    )

    def test_body_ownership_and_union(self):
        interpreted = self.source.replace("interpreted();", "new_interpreted();")
        native = self.source.replace("native();", "new_native();")
        self.assertEqual(
            ci.project_change_scope(self.source, interpreted), "interpreted"
        )
        self.assertEqual(ci.project_change_scope(self.source, native), "ruby-family")
        self.assertEqual(
            ci.project_change_scope(
                self.source, native.replace("interpreted();", "new_interpreted();")
            ),
            "ruby-family",
        )
        self.assertEqual(ci.project_change_scope(native, self.source), "ruby-family")

    def test_all_builder_owners_and_raw_literal_fallbacks(self):
        for name, scope in {
            "ruby_runtime_files": "interpreted",
            "jruby_runtime_files": "interpreted",
            "ruby_family_runtime_files": "interpreted",
            "spinel_files": "ruby-family",
            "spin_shape": "ruby-family",
        }.items():
            before = f"fn {name}() {{\n    old();\n}}\n"
            after = before.replace("old();", "new();")
            with self.subTest(name=name):
                self.assertEqual(ci.project_change_scope(before, after), scope)
            for prefix in ["r", "br", "cr"]:
                for hashes in ["", "#", "###"]:
                    raw = f'let text = {prefix}{hashes}"old"{hashes};'
                    literal = before.replace("old();", raw)
                    for first, second in [
                        (before, literal),
                        (literal, before),
                        (literal, literal.replace('"old"', '"new"')),
                    ]:
                        with self.subTest(name=name, raw=raw, first=first):
                            self.assertIsNone(ci.project_change_scope(first, second))

    def test_unknown_shared_signatures_and_ambiguous_shapes_do_not_narrow(self):
        for changed in [
            self.source.replace("shared();", "new_shared();"),
            self.source.replace("spinel_files()", "spinel_files(app: &App)"),
            self.source.replace("fn spinel_files", "pub fn spinel_files"),
            self.source.replace("    native();", "native();"),
            self.source.replace("    native();", '    let text = r#"native();"#;'),
            self.source.replace("    native();", "    /* native(); */"),
            self.source.replace("    native();", "    /*\n}\nfn shared() {\n    */"),
            self.source + "\nfn shared_helper() {\n    work();\n}\n",
            self.source + "\nfn spinel_files() {\n    duplicate();\n}\n",
            self.source.replace("fn spinel_files() {\n    native();\n}\n", ""),
            self.source,
        ]:
            with self.subTest(changed=changed):
                self.assertIsNone(ci.project_change_scope(self.source, changed))
        self.assertIsNone(
            ci.project_change_scope(
                self.source,
                self.source.replace("native();", "new_native();").replace(
                    "shared();", "new_shared();"
                ),
            )
        )
        self.assertEqual(
            ci.select(["src/project.rs"], project_scope=None)["jobs"],
            [*ci.BASE, "spinel-build", "spinel-framework", "spinel-toolchain", "spinel-compare"],
        )

    def test_builder_text_inside_strings_or_comments_is_not_a_rust_item(self):
        fake = "fn ruby_runtime_files() {\n    cross_target();\n}\n"
        for opening, closing in [
            ('const SHARED: &str = r##"\n', '"##;\n'),
            ('const SHARED: &str = "\n', '";\n'),
            ('const SHARED: &str = br#"\n', '"#;\n'),
            ("/*\n", "*/\n"),
            ("shared_macro! {\n", "}\n"),
            ("shared_macro!(\n", ");\n"),
            ("shared_macro![\n", "];\n"),
        ]:
            source = opening + fake + closing + self.source
            with self.subTest(opening=opening):
                self.assertIsNone(
                    ci.project_change_scope(
                        source, source.replace("cross_target();", "different();")
                    )
                )

    def test_real_http_auth_registration_is_family_owned(self):
        source = (Path(__file__).parents[1] / "src/project.rs").read_text()
        registration = """    // HTTP Token/Basic auth sidecar — the ActionController::Base reopen in
    // runtime/http_authentication.rb (ruby family only). It types the
    // block parameters the helpers yield, which the app's blocks compare.
    {
        let rbs = crate::runtime_files::read_to_string("runtime/spinel/http_authentication.rbs")
            .map_err(|e| format!("read runtime/spinel/http_authentication.rbs: {e}"))?;
        files.push(("sig/runtime/http_authentication.rbs".to_string(), rbs));
    }

"""
        self.assertEqual(source.count(registration), 1)
        self.assertEqual(
            ci.project_change_scope(source.replace(registration, ""), source),
            "ruby-family",
        )

    def test_git_uses_whole_event_trees_and_rejects_mode_changes(self):
        with git_repository() as (root, git):
            (root / "src").mkdir()
            project = root / "src/project.rs"
            project.write_text(self.source)
            git("add", ".")
            git("commit", "-m", "base")
            base = git("rev-parse", "HEAD")
            git("switch", "-c", "feature")
            project.write_text(self.source.replace("native();", "new_native();"))
            git("add", ".")
            git("commit", "-m", "native change")
            native = git("rev-parse", "HEAD")
            project.write_text(
                project.read_text().replace("shared();", "new_shared();")
            )
            git("add", ".")
            git("commit", "-m", "shared change")
            head = git("rev-parse", "HEAD")
            git("switch", "-")
            git("merge", "--no-ff", "feature", "-m", "merge")
            sha = git("rev-parse", "HEAD")
            event = {"pull_request": {"base": {"sha": base}, "head": {"sha": head}}}
            with self.assertRaises(ValueError):
                ci.changed_inputs({"before": base}, "push", native)
            git("checkout", "--detach", native)
            paths, scope = ci.changed_inputs({"before": base}, "push", native)
            self.assertEqual(paths, ["src/project.rs"])
            self.assertEqual(scope, "ruby-family")
            event_path = root / "event.json"
            event_path.write_text(json.dumps({"before": base}))
            output = subprocess.check_output(
                ["python3", "-B", ci.__file__, "plan"],
                env={
                    **os.environ,
                    "GITHUB_EVENT_PATH": str(event_path),
                    "GITHUB_EVENT_NAME": "push",
                    # Not inherited: canonical main selects the Spinel lane, not this feature ref.
                    "GITHUB_REF": "refs/heads/feature",
                    "GITHUB_SHA": native,
                    "GITHUB_OUTPUT": os.devnull,
                    "CI_FULL": "false",
                    "CI_PUBLISH": "false",
                    "CI_SPINEL_REVISION": "a" * 40,
                },
                text=True,
            )
            plan = json.loads(
                next(
                    line[5:] for line in output.splitlines() if line.startswith("plan=")
                )
            )
            self.assertEqual(plan["smoke"], ["ruby", "jruby"])
            self.assertFalse(plan["wasm"])
            git("checkout", "--detach", sha)
            self.assertIsNone(ci.changed_inputs(event, "pull_request", sha)[1])
            git("checkout", "--detach", native)
            project.chmod(0o755)
            git("add", ".")
            git("commit", "-m", "mode change")
            self.assertIsNone(
                ci.changed_inputs({"before": base}, "push", git("rev-parse", "HEAD"))[1]
            )


class SpinelPin(unittest.TestCase):
    def plan_outputs(self, **env):
        with git_repository() as (root, git):
            (root / "README.md").write_text("base\n")
            git("add", ".")
            git("commit", "-m", "base")
            event_path = root / "event.json"
            event_path.write_text("{}")
            output = subprocess.check_output(
                ["python3", "-B", ci.__file__, "plan"],
                env={
                    **{k: v for k, v in os.environ.items() if not k.startswith("CI_SPINEL_")},
                    "GITHUB_EVENT_PATH": str(event_path),
                    "GITHUB_EVENT_NAME": "schedule",
                    "GITHUB_REF": "refs/heads/main",
                    "GITHUB_SHA": git("rev-parse", "HEAD"),
                    "GITHUB_REPOSITORY": ci.CANONICAL_REPOSITORY,
                    "GITHUB_OUTPUT": os.devnull,
                    "GITHUB_STEP_SUMMARY": os.devnull,
                    "CI_PUBLISH": "false",
                    **env,
                },
                text=True,
                stderr=subprocess.PIPE,
            )
        return dict(line.split("=", 1) for line in output.splitlines() if "=" in line)

    def test_the_repository_pin_is_a_commit(self):
        self.assertRegex(ci.pinned_spinel(), r"\A[0-9a-f]{40}\Z")

    def test_a_pin_that_is_not_a_commit_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            pin = Path(directory) / "spinel-revision"
            for text in ["master\n", "", "a" * 39 + "\n"]:
                with self.subTest(text=text):
                    pin.write_text(text)
                    with self.assertRaises(ValueError):
                        ci.pinned_spinel(pin)
            pin.write_text("b" * 40 + "\n")
            self.assertEqual(ci.pinned_spinel(pin), "b" * 40)

    def test_a_run_without_a_requested_revision_builds_the_pin(self):
        outputs = self.plan_outputs(CI_FULL="true")
        self.assertEqual(outputs["spinel-revision"], ci.pinned_spinel())

    def test_a_requested_revision_must_be_a_commit(self):
        with self.assertRaises(subprocess.CalledProcessError):
            self.plan_outputs(CI_FULL="true", CI_SPINEL_REVISION="master")

    def test_a_roll_runs_the_gem_suites_unrequired_and_leaves_room_for_the_second_run(self):
        plain = self.plan_outputs(CI_FULL="false")
        roll = self.plan_outputs(CI_FULL="false", CI_SPINEL_REVISION="a" * 40, CI_SPINEL_BASELINE="b" * 40)
        self.assertNotIn("spinel-toolchain", json.loads(plain["jobs"]))
        self.assertEqual(roll["spinel-revision"], "a" * 40)
        self.assertEqual(roll["spinel-gems"], "true")
        self.assertEqual(roll["spinel-advisory"], "true")
        plan = json.loads(roll["plan"])
        for job in ["spinel-build", "spinel-toolchain", "spinel-framework", "spinel-compare"]:
            with self.subTest(job=job):
                self.assertIn(job, plan["jobs"])
                self.assertIn(job, plan["advisory"])
                self.assertNotIn(job, plan["required"])
        self.assertEqual(set(json.loads(roll["spinel-tests"])), set(ci.SPINEL_TESTS))
        added = ci.math.ceil(ci.SPINEL_ROLL_RECHECK_STEPS * ci.SPINEL_ROLL_RECHECK_SECONDS / 60) + ci.SPINEL_ROLL_SETUP_MINUTES
        with patch.dict(os.environ, {"CI_SPINEL_BASELINE": ""}):
            self.assertEqual(ci.spinel_roll_minutes(), 0)
            plain_budget = ci.spinel_budget(600, 600, 1)
        with patch.dict(os.environ, {"CI_SPINEL_BASELINE": "b" * 40}):
            rolled = ci.spinel_budget(600, 600, 1)
            capped = ci.spinel_budget(10**5, 600, 1)
        self.assertEqual(rolled["budget"], plain_budget["budget"] * ci.SPINEL_ROLL_BUDGET_FACTOR)
        self.assertEqual(rolled["timeout_minutes"], ci.math.ceil(rolled["budget"] / 60) + 1 + added)
        self.assertEqual(capped["budget"], ci.SPINEL_BUDGET_CAP)

    def test_a_roll_baseline_must_be_a_commit(self):
        with self.assertRaises(subprocess.CalledProcessError):
            self.plan_outputs(CI_FULL="false", CI_SPINEL_REVISION="a" * 40, CI_SPINEL_BASELINE="master")


if __name__ == "__main__":
    unittest.main()
