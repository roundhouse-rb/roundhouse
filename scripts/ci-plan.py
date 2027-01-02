#!/usr/bin/env python3
"""Select coverage, not test results.

Two gates: merge-gate is the Ruby floor (BASE) plus any focus lanes the
author made required; the Full/extra ledger can stay red without holding
merge. Extra-language SDKs need a path owner, a focus label, `ci:full`,
or scheduled full validation. Spinel follows the same path/focus/Full
ladder on PRs and on pushes to main — there is no always-on full Spinel
suite for unrelated main merges. Unknown inputs keep the Ruby floor plus
advisory Spinel (unless a focus label is already set).
"""

import argparse
import json
import math
import os
import re
import signal
import subprocess
import sys
import threading
import time
from collections import namedtuple
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

TARGETS = [
    "rust",
    "crystal",
    "kotlin",
    "swift",
    "csharp",
    "typescript",
    "go",
    "elixir",
    "python",
    "ruby",
    "jruby",
]
# compare-extra / smoke-extra matrix cells for the seven emitted SDK langs.
# Order matches TARGETS. Rust/TS ride the separate `compare` job; ruby /
# jruby are the interpreted floor / compare-jruby lane.
EXTRA_COMPARE_TARGETS = [
    t for t in TARGETS if t not in {"rust", "typescript", "ruby", "jruby"}
]
COMPARE_TARGETS = ["rust", "typescript"]
# The strict targets whose emitted real-blog a pull request compiles when it changes what every target is
# emitted from. Not all nine typed or extra languages: each is one more runner on every such pull request.
STRICT_COMPILE_TARGETS = ["rust", "swift", "elixir"]
STRICT_COMPILE_INPUTS = ("runtime/ruby/", "src/lower/")
FLOOR_SMOKE_TARGETS = ["rust", "typescript", "ruby", "jruby"]
# PR floor: the Ruby shape plus the two pinned apps. Extra languages,
# Rust/TS compare, WASM, and Spinel are not in this list. Both app lanes
# are blocking: they are the only place a PR that keeps `check` quiet
# while dropping a construct is visible.
BASE = [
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
]
# Compact publication additionally waits on Rust/TS when those jobs were
# selected (scheduled full, or a change that owns them). Unselected skips
# must not fail the Ruby PR floor.
PUBLICATION = [*BASE, "compare", "browser-smoke-typescript"]
# Canonical home after the org transfer. Forks and the retired rubys/
# name stay rejected.
CANONICAL_REPOSITORY = "roundhouse-rb/roundhouse"
CORE = ["spinel-build", "spinel-toolchain", "spinel-compare"]
JRUBY_BIND_INPUTS = {
    "tests/param_binds_jruby.rb",
    "tests/support/jdbc_value_semantics.rb",
    "tests/support/jdbc_cleanup_failures.rb",
    "tests/param_binds_runtime.rb",
    "tests/param_binds_nil.rb",
    "tests/param_binds_values.rs",
    "tests/param_binds_values.rb",
    "tests/support/param_binds_apps.rs",
    "tests/param_binds_cleanup.rs",
    "tests/param_binds_cleanup.rb",
    "runtime/spinel/test/statement_cache_cases.rb",
}
PARAM_BIND_TESTS = ["param_binds", "param_binds_values", "param_binds_planner", "param_binds_cleanup"]
SPINEL_TESTS = [
    "constructor_extend_forwardable_spinel",
    "route_request_defaults",
    "data_record_composition",
    "spinel_chunked_body",
    "spinel_stream_error",
    "did_you_mean",
    "net_http_exceptions",
    "validation_prepend",
    "spinel_faye_websocket",
    "spinel_websocket_lifecycle",
    "select_alias_index",
    "date_columns_spinel",
    "temporal_initialize_spinel",
    "framework_tests_spinel",
    "object_blank",
    "untyped_key_conversion",
    "hash_deep_transform",
    "spinel_web_push_crypto",
    "openssl_random",
    "openssl_registrations",
    "spinel_db_lease",
    *PARAM_BIND_TESTS,
    "spinel_stmt_cache_lru",
    "stmt_stats",
    "db_sqlite_concurrency",
    "spinel_param_builder",
    "spinel_net_http_start",
    "net_http_tls",
    "rails_compat_vectors_spinel",
    "spinel_pg_db",
    "spinel_db_contract",
    "generated_columns_spinel",
    "schema_constraints",
    "schema_keys",
    "schema_default_expressions",
    "postgres_json_types_spinel",
    "array_column_storage_spinel",
    "pessimistic_locking",
    "not_found_parity_spinel",
    "spinel_transaction_connection",
    "routes_segment_pattern_spinel",
    "open_telemetry_stub_spinel",
    "spinel_mini_profiler",
    "typed_store_rails_spinel",
    "sitemap_generator_spinel",
    "mount_uploader_spinel",
    "batches_order_spinel",
    "loaded_first_spinel",
    "serialize_coder_where_spinel",
    "spinel_active_support_instrumentation",
    "around_block_filter_spinel",
    "included_hook_constructor_spinel",
    "after_initialize_bare_new_spinel",
    "enum_validate_integer_spinel",
    "find_or_create_bang_records",
    "before_action_return_spinel",
    "concern_filter_reach_spinel",
    "partial_flash_from_caller_spinel",
    "plain_class_optional_keywords_spinel",
    "conditional_expression_parens",
    "class_object_return_rbs",
    "qualified_constant_rbs",
    "class_object_container_rbs",
    "module_self_argument_rbs",
    "kernel_method_shadowing",
    "jbuilder_array_value_spinel",
    "active_job_payload",
    "solid_queue_durability",
    "render_json_encoder_spinel",
    "url_helpers_absolute_spinel",
    "jbuilder_extract_attributes_spinel",
    "jbuilder_merge_attributes_override_spinel",
    "jbuilder_merge_untyped_spinel",
    "jbuilder_dynamic_partial_spinel",
    "hash_to_query_symbol_keys_spinel",
    "storage_proxy_path_spinel",
    "storage_yml",
    "attached_url_nil_spinel",
    "app_reopens_runtime_class",
    "filter_block_params_spinel",
    "sidekiq_push",
    "sidekiq_worker",
    "model_queries_spinel",
    "default_scope_spinel",
    "default_scope_dynamic_spinel",
    "acts_as_tenant_spinel",
    "typed_writer_cast_spinel",
    "pundit_source_spinel",
    "row_from_raw_hash_spinel",
    "helper_method_instance_state_spinel",
    "render_relation_chain",
    "render_object_locals",
    "rails_cache_entry_options_spinel",
    "authenticity_token_xor",
    "csrf_secret_decoded_once",
    "base64_nopad_bytes",
    "request_body_read_length_spinel",
    "hash_extract_bang_spinel",
    "params_as_json_spinel",
    "params_reverse_merge_as_json_spinel",
    "params_chained_merges",
    "params_merge_date_parts",
    "has_many_create_hash_var_spinel",
    "after_initialize_inherited",
    "after_initialize_typed_params",
]
# Inputs of the Sidekiq push gate (tests/sidekiq_push.rs): the files its
# driver loads beside it.
SIDEKIQ_PUSH_INPUTS = {
    "runtime/ruby/active_job.rb",
    "runtime/spinel/active_job_serialization.rb",
    "runtime/spinel/global_id_locator.rb",
    "runtime/spinel/base64.rb",
    "runtime/spinel/sidekiq_push.rb",
    "runtime/spinel/sidekiq_redis.rb",
    "runtime/spinel/job_registry.rb",
}
# Inputs of the Sidekiq worker gate (tests/sidekiq_worker.rs): the push
# runtime its drivers load, plus the envelope and the worker role.
SIDEKIQ_WORKER_INPUTS = SIDEKIQ_PUSH_INPUTS | {
    "runtime/spinel/sidekiq_envelope.rb",
    "runtime/spinel/sidekiq/sidekiq_worker.rb",
}
# Inputs of the live Sidekiq gates (tests/sidekiq_push_live.rs and
# tests/sidekiq_worker_live.rs, the sidekiq-live job): the push runtime,
# the worker, their real Redis client, and the gates.
SIDEKIQ_LIVE_INPUTS = (SIDEKIQ_WORKER_INPUTS - {"runtime/spinel/sidekiq_redis.rb"}) | {
    "runtime/spinel/sidekiq/sidekiq_redis.rb",
    "tests/sidekiq_push_live.rs",
    "tests/sidekiq_worker_live.rs",
    "runtime/spinel/sidekiq/redis_cable.rb",
    "tests/redis_cable_live.rs",
    "runtime/gems/connection_pool/connection_pool.rb",
    "runtime/gems/redis/namespace.rb",
    "runtime/gems/redis/redis.rb",
    "tests/redis_forms.expected",
    "tests/redis_forms.rb",
    "tests/redis_forms.rs",
    "tests/redis_namespace_forms.expected",
    "tests/redis_namespace_forms.rb",
    "tests/redis_cable/rails.json",
}
# Seconds each suite took in spinel-framework (main run 38936441376, its
# test binary's compile included), for balancing its shards; a suite not
# listed counts as one Spinel build.
SPINEL_TEST_SECONDS = {
    "spinel_transaction_connection": 501,
    "spinel_stmt_cache_lru": 203,
    # Two Spinel compiles and a run; measured in #1455's CI run 40602974151.
    "row_from_raw_hash_spinel": 183,
    "param_binds": 181,
    "not_found_parity_spinel": 169,
    "param_binds_values": 126,
    "param_binds_cleanup": 86,
    "framework_tests_spinel": 78,
    "date_columns_spinel": 62,
    "postgres_json_types_spinel": 61,
    "around_block_filter_spinel": 57,
    "pessimistic_locking": 54,
    "render_json_encoder_spinel": 54,
    "jbuilder_array_value_spinel": 52,
    "jbuilder_extract_attributes_spinel": 52,
    "hash_to_query_symbol_keys_spinel": 51,
    "open_telemetry_stub_spinel": 50,
    "storage_proxy_path_spinel": 46,
    "plain_class_optional_keywords_spinel": 41,
    "url_helpers_absolute_spinel": 38,
    "routes_segment_pattern_spinel": 37,
    "generated_columns_spinel": 36,
    "db_sqlite_concurrency": 23,
    "spinel_pg_db": 19,
    "spinel_net_http_start": 10,
    **dict.fromkeys(
        [
            "spinel_web_push_crypto",
            "spinel_db_lease",
            "param_binds_planner",
            "spinel_param_builder",
            "rails_compat_vectors_spinel",
            "active_job_payload",
            "sidekiq_push",
            "sidekiq_worker",
        ],
        5,
    ),
}
SPINEL_TEST_DEFAULT_SECONDS = 40
SPINEL_FRAMEWORK_SHARDS = 5
# Not balanced by count: these three take two to three times a typical test (local run, 2026-10-17).
SPINEL_TOOLCHAIN_SECONDS = {
    "real_blog_spinel_tests_pass": 265,
    "identical_cli_emission_reuses_native_build_but_changed_ruby_rebuilds": 187,
    "finite_concern_class_configuration_runs_natively": 133,
    # The whole blog with view_component's sources built natively (about 700 s on a CI runner, 2026-11-14).
    "view_component::a_component_renders_its_template_natively": 700,
}
SPINEL_TOOLCHAIN_DEFAULT_SECONDS = 80
# Not seven: a change to the runtime every app carries compiles all of them again, and with seven the slowest shard then
# took 20 to 30 minutes, after everything else (28 of 44 runs, 2026-12-26).
SPINEL_TOOLCHAIN_SHARDS = 10
SPINEL_TOOLCHAIN_THREADS = 4
# Not the threads: four at once did 2.7 to 3.3 seconds of CPU a second (eight runs, 2026-12-24), and each ran slower for the others.
SPINEL_TOOLCHAIN_CORES = 3
# tiny_api's gate runs alone after the suite on the last shard, so its seconds count once per test thread.
SPINEL_TOOLCHAIN_TAIL = "tiny_api"
SPINEL_TOOLCHAIN_TAIL_SECONDS = 111
# The tables above are seeds and the fallback only: main's runs keep measured seconds in the Actions cache (ci.yml spinel-timings).
SPINEL_TIMING_KINDS = ("framework", "toolchain")
# Not the toolchain seconds alone: a test's wall seconds grow with what shares its runner, and the plan that put them there is made from them.
SPINEL_TOOLCHAIN_CPU = "toolchain_cpu"
SPINEL_TIMING_STORED = (*SPINEL_TIMING_KINDS, SPINEL_TOOLCHAIN_CPU)
# A copy of what the cache held on 2026-12-24, for a test it has no seconds of.
SPINEL_TIMINGS_COMMITTED = Path(__file__).resolve().parent.parent / ".github/spinel-timings.json"
# ci-spinel-framework.sh runs a shard's suites four at a time (nproc on ubuntu-latest), and these alone after them.
SPINEL_FRAMEWORK_PARALLEL = 4
SPINEL_FRAMEWORK_SERIAL = ("spinel_pg_db",)
# Not one fixed budget for every shard: a suite or shard planned past it stopped whatever the change (#2201). A shard's
# budget is half again the seconds it is planned with, for a slower runner and seconds that grew since they were recorded;
# never under the fixed budget it had before, which it keeps without recorded seconds; never over 90 minutes, inside
# GitHub's six-hour job limit and the three hours between Full validations.
SPINEL_BUDGET_MARGIN = 1.5
SPINEL_BUDGET_CAP = 90 * 60
SPINEL_FRAMEWORK_BUDGET = 1620
SPINEL_TOOLCHAIN_BUDGET = 1440
# Inputs of the ActiveJob payload gate (tests/active_job_payload.rs):
# the files its driver loads beside it.
ACTIVE_JOB_PAYLOAD_INPUTS = {
    "runtime/ruby/active_job.rb",
    "runtime/spinel/active_job_serialization.rb",
    "runtime/spinel/global_id_locator.rb",
    "runtime/spinel/base64.rb",
}
# Inputs of the PostgreSQL Db gate (tests/spinel_pg_db.rs): the shim, its
# RBS, the contract and time parsing it compiles with, and the cases.
PG_DB_INPUTS = {
    "runtime/spinel/db_pg.rb",
    "runtime/spinel/db_pg.rbs",
    "runtime/spinel/pg_errors.rb",
    "runtime/spinel/pg_errors.rbs",
    "runtime/spinel/pg_driver.rb",
    "runtime/spinel/pg_driver.rbs",
    "runtime/ruby/db.rbs",
    "runtime/spinel/active_support_time_parsing.rb",
    "runtime/spinel/active_support_time_parsing.rbs",
}
# Inputs of the emitted-app gate in tests/spinel_pg_db.rs, which compiles
# a test of an app on PostgreSQL: the dialect choice and DDL, the tree's
# assembly (project::apply_postgresql_tree, spin_shape's `pg` dependency),
# the inserts its keyless tables take (adapter_emit), the scaffold files
# that assembly rewrites, and the harness that emits it.
PG_APP_INPUTS = {
    "src/project.rs",
    "src/lower/model_to_library/adapter_emit/mod.rs",
    "src/emit/shared/schema_sql.rs",
    "src/ingest/database_yml.rs",
    "runtime/spinel/scaffold/main.rb",
    "runtime/spinel/scaffold/Gemfile",
    "runtime/spinel/test/test_helper.rb",
    "tests/support/emit_and_run.rs",
}
# Inputs of the array column gate in tests/spinel_pg_db.rs, which compiles
# a test of stored array columns on PostgreSQL: the PostgreSQL codec the
# tree ships as runtime/array_column.rb, its signatures, the storage pass,
# and the widgets app the gate shares with tests/postgresql_array_columns.rs.
PG_ARRAY_INPUTS = {
    "runtime/spinel/array_column_pg.rb",
    "runtime/spinel/array_column.rbs",
    "src/lower/array_columns.rs",
    "tests/support/array_widgets.rs",
}
# The Db contract suite (tests/support/db_contract.rs): the Spinel lanes
# each of its files feeds, and the runtime files its LANES copy beside a
# shim that nothing above routes to them. cruby_prelude.rb feeds only the
# CRuby lane, which the unit job runs.
DB_CONTRACT_INPUTS = {
    "tests/db_contract/support.rb": ("spinel_db_contract", "spinel_pg_db"),
    "tests/db_contract/contract_cases.rb": ("spinel_db_contract", "spinel_pg_db"),
    "tests/db_contract/spinel_prelude.rb": ("spinel_db_contract", "spinel_pg_db"),
    "tests/db_contract/sqlite_main.rb": ("spinel_db_contract",),
    "tests/db_contract/postgres_cases.rb": ("spinel_pg_db",),
    "tests/db_contract/postgres_main.rb": ("spinel_pg_db",),
    "tests/db_contract/db_pg_lane.rb": ("spinel_pg_db",),
    "tests/support/db_contract.rs": ("spinel_db_contract", "spinel_pg_db"),
    "tests/support/pg_test_url.rs": ("spinel_pg_db",),
    "runtime/spinel/active_support_interval.rb": ("spinel_db_contract", "spinel_pg_db"),
    "runtime/spinel/active_support_duration.rb": ("spinel_db_contract", "spinel_pg_db"),
    "runtime/spinel/active_support_interval.rbs": ("spinel_pg_db",),
    "runtime/spinel/active_support_duration.rbs": ("spinel_pg_db",),
}
GENERATED_COLUMNS_SPINEL_INPUTS = {
    "src/emit/ruby/library.rs",
    "src/emit/shared/schema_sql.rs",
    "src/schema.rs",
    "src/schema/generated.rs",
    "src/ingest/schema.rs",
    "src/ingest/structure_sql.rs",
    "src/lower/persistence.rs",
    "src/lower/generated_write_guard.rs",
    "src/lower/model_to_library/mod.rs",
    "src/lower/model_to_library/row.rs",
    "src/lower/model_to_library/schema.rs",
    "tests/support/emit_and_run.rs",
}
# Inputs of the reopened Net::HTTP gate (tests/spinel_net_http_start.rs):
# the reopen and the two stub tables it compiles with.
NET_HTTP_INPUTS = {
    "runtime/spinel/net_http.rb",
    "runtime/spinel/http_stub.rb",
    "runtime/spinel/http_stub.rbs",
    "runtime/spinel/tcp_socket_stub.rb",
    "runtime/spinel/tcp_socket_stub.rbs",
}
# Inputs of the after_initialize native checks
# (tests/spinel_toolchain/after_initialize_boot.rs): the pass that carries
# the callbacks, the apps the checks build, and their Ruby family half.
AFTER_INITIALIZE_BOOT_INPUTS = {
    "src/ingest/after_initialize.rs",
    "tests/emit_and_run/after_initialize.rs",
    "tests/support/after_initialize_app.rs",
    "tests/support/after_initialize_boot.rs",
}
# Inputs of the reopen gate (tests/app_reopens_runtime_class.rs): the
# pass, and the runtime job whose override it builds natively.
APP_REOPENS_INPUTS = {
    "src/emit/ruby/reopen.rs",
    "runtime/ruby/active_storage.rb",
    "runtime/ruby/active_storage.rbs",
}
JSON_TYPES_SPINEL_INPUTS = {
    "src/schema.rs",
    "src/ingest/schema.rs",
    "src/ingest/structure_sql.rs",
    "src/ingest/model.rs",
    "src/emit/shared/schema_sql.rs",
    "src/lower/arel/ruby_values.rs",
    "src/lower/model_to_library/mod.rs",
    "src/lower/model_to_library/schema.rs",
}

# The stored PostgreSQL array column: its pass, storage and runtime seam.
ARRAY_COLUMN_SPINEL_INPUTS = {
    "src/schema.rs",
    "src/ingest/schema.rs",
    "src/ingest/model.rs",
    "src/lower/array_columns.rs",
    "src/emit/shared/schema_sql.rs",
    "src/lower/model_to_library/mod.rs",
    "src/lower/model_to_library/schema.rs",
    "runtime/spinel/array_column.rb",
    "runtime/spinel/array_column.rbs",
}

# Bulk advisory Spinel suite (unknown-input spinel_lane, ruby-family
# project.rs, and Full). Membership drifts — the name is not a job count.
SPINEL = [
    "spinel-build",
    "spinel-framework",
    "campfire-spinel-build",
    "campfire-spinel-compare",
    "campfire-spinel-db",
    "spinel-toolchain",
    "spinel-compare",
    "spinel-smoke",
    "campfire-archive-build",
    "campfire-smoke-docker",
]
# Path-owned or Full-only; not in the bulk SPINEL / spinel_lane suite.
SPINEL_FULL_OR_PATH = ("campfire-smoke", "sidekiq-live")
# The TypeScript and Go ledgers of tests/differential_probes.rs: Full, or a change to the probes themselves.
PROBES = "differential-probes"
PROBE_INPUTS = ("tests/differential_probes", "tests/support/differential_probes")
# Unknown-input / explicit spinel_lane advisory suite. PR `ci:spinel` uses the
# narrower CORE focus lane (built in focus_plan) and makes those jobs required.
# Main pushes no longer force this lane: path ownership, `ci:spinel`, or Full
# (`full-ci` / `ci:full` / `[ci full]`) select Spinel instead.
SPINEL_LANE = [*BASE, *SPINEL, "build-site", "archive-results"]
ADVISORY = (set(SPINEL) | set(SPINEL_FULL_OR_PATH) | {PROBES}) - {"campfire-archive-build"}
# Extra-language ledger jobs: advisory on Full/path unless a focus label
# makes them required for a fix round.
LEDGER_EXTRAS = {"compare-extra", "smoke-extra"}
# CORE (+ framework suite) can be hard under ci:spinel focus; workflow CoE
# follows plan spinel-advisory the same way extras-advisory flips extras.
SPINEL_FOCUS_HARD = set(CORE) | {"spinel-framework"}
# Packaging evidence report only. Selected for completeness and required by
# assemble-site when publishing; never a hard CI-summary / compact failure.
# GitHub can mark the job `abandoned` (queued, never assigned) on large
# ci:full PR graphs even when every producer succeeded — that must not red
# an otherwise green PR summary.
REPORTING = {"archive-results"}
SHA = re.compile(r"[0-9a-f]{40}\Z")
# Not master's head at each run: a PR's red was then Spinel's change as often as its own.
SPINEL_PIN = Path(__file__).resolve().parent.parent / ".github" / "spinel-revision"
SPINEL_ROLL_RECHECK_SECONDS = 3000
SPINEL_ROLL_RECHECK_STEPS = 3
SPINEL_ROLL_SETUP_MINUTES = 3
# Not a pull request's budget: nobody waits on a roll, and a suite its shard stopped is one more to run again on both revisions.
SPINEL_ROLL_BUDGET_FACTOR = 2


def pinned_spinel(path=SPINEL_PIN):
    revision = Path(path).read_text().strip()
    if not SHA.fullmatch(revision):
        raise ValueError(f"{path} does not hold a Spinel commit")
    return revision


def spinel_roll():
    return bool(os.environ.get("CI_SPINEL_BASELINE"))


def spinel_roll_minutes():
    if not spinel_roll():
        return 0
    return math.ceil(SPINEL_ROLL_RECHECK_STEPS * SPINEL_ROLL_RECHECK_SECONDS / 60) + SPINEL_ROLL_SETUP_MINUTES


def roll_plan(plan):
    # Not required, as under ci:spinel: a roll judges each test on both revisions, and one that fails on both is not the candidate's.
    soft = SPINEL_FOCUS_HARD & set(plan["jobs"])
    plan["advisory"] = sorted(set(plan["advisory"]) | soft)
    plan["required"] = [j for j in plan["required"] if j not in soft]
    plan["spinel_advisory"] = bool(soft)
    return plan
PROJECT_BUILDERS = {
    "ruby_runtime_files": "interpreted",
    "jruby_runtime_files": "interpreted",
    "ruby_family_runtime_files": "interpreted",
    "spinel_files": "ruby-family",
    "spin_shape": "ruby-family",
}

# Coverage labels. Precedence: ci:full (or CI_FULL) > any focus labels
# (ci:<lang> / ci:extras / ci:jruby / ci:spinel / ci:rust /
# ci:typescript) > path ownership.
# Focus mode is NARROW: BASE + selected focus lanes only.
CI_FULL = "ci:full"
CI_SPINEL = "ci:spinel"
# Not every plan: a gem's own Spinel suite pins that gem's source, not the
# shared pipeline, and the slowest of them outran the shards' deadlines (#2219).
# Full validation runs them, and so does a PR labelled `ci:gems`.
CI_GEMS = "ci:gems"
GEM_SPINEL_TESTS = {
    "solid_queue_durability",
    "pundit_source_spinel",
    "acts_as_tenant_spinel",
    "open_telemetry_stub_spinel",
    "jbuilder_dynamic_partial_spinel",
    "jbuilder_extract_attributes_spinel",
    "jbuilder_merge_attributes_override_spinel",
    "jbuilder_merge_untyped_spinel",
    "jbuilder_array_value_spinel",
}
GEM_TOOLCHAIN_PREFIXES = (
    "view_component::",
    "addressable::",
    "rqrcode::",
    "aasm::",
    "solid_queue_clear::",
    "haml_class_shortcut_merge_native::",
    "active_model_serializer::",
    "representable::",
    "dry_initializer_",
    "dry_struct_",
    "dry_validation_",
    "dry_monads_",
    "oj_under_mimic_json_",
)


def is_gem_toolchain_test(name):
    return name.startswith(GEM_TOOLCHAIN_PREFIXES)


def apply_gem_suites(plan, gems):
    plan["spinel_gems"] = bool(gems)
    if gems:
        return
    kept = [t for t in plan["spinel_tests"] if t not in GEM_SPINEL_TESTS]
    if len(kept) != len(plan["spinel_tests"]):
        plan["reasons"].append(f"gem Spinel suites left to Full validation and {CI_GEMS}")
        # (not an empty shard: the framework loop fails on no suites, as on a plan that lost them)
        if not kept:
            for key in ("jobs", "required", "advisory"):
                if key in plan:
                    plan[key] = [j for j in plan[key] if j != "spinel-framework"]
    plan["spinel_tests"] = kept
CI_JRUBY = "ci:jruby"
CI_EXTRAS = "ci:extras"
CI_FOCUS_BY_LABEL = {f"ci:{t}": t for t in EXTRA_COMPARE_TARGETS}
CI_COMPARE_BY_LABEL = {f"ci:{t}": t for t in COMPARE_TARGETS}

CoverageLabels = namedtuple(
    "CoverageLabels", "full focus_spinel focus_jruby focus_extras focus_compare gems"
)


# A committer pushing to main has no PR to label. A line reading exactly
# `[ci full]` in a pushed commit's message plans like `ci:full`. Only a
# whole line counts, so prose that names the marker does not trigger it,
# and only a push to main honors it: a PR author controls their messages,
# and `ci:full` there stays a maintainer's label.
CI_FULL_MARKER = "[ci full]"


def full_marker_commit(event, event_name, ref):
    """The first pushed commit whose message requests full validation."""
    if event_name != "push" or ref != "refs/heads/main":
        return None
    commits = event.get("commits") or [event.get("head_commit") or {}]
    for commit in commits:
        lines = (commit.get("message") or "").splitlines()
        if any(line.strip() == CI_FULL_MARKER for line in lines):
            return commit.get("id") or ""
    return None


def parse_coverage_labels(names, *, env_full=False):
    """Interpret PR/env coverage labels into a structured request."""
    labels = set(names)
    full = bool(env_full) or CI_FULL in labels
    focus = set()
    if CI_EXTRAS in labels:
        focus.update(EXTRA_COMPARE_TARGETS)
    for label, target in CI_FOCUS_BY_LABEL.items():
        if label in labels:
            focus.add(target)
    focus_extras = tuple(t for t in EXTRA_COMPARE_TARGETS if t in focus)
    focus_compare = tuple(
        target for label, target in CI_COMPARE_BY_LABEL.items() if label in labels
    )
    return CoverageLabels(
        full=full,
        focus_spinel=CI_SPINEL in labels or CI_GEMS in labels,
        focus_jruby=CI_JRUBY in labels,
        focus_extras=focus_extras,
        focus_compare=focus_compare,
        gems=CI_GEMS in labels,
    )


def focus_plan(extras=(), jruby=False, spinel=False, compare_targets=()):
    """BASE plus selected focus lanes; path ownership suppressed.

    Focused extras / jruby / rust / typescript / CORE Spinel are
    merge-gate required for the fix round. Unrelated extras, WASM, and
    the heavy Spinel Campfire suite stay off. `ci:rust` and
    `ci:typescript` add only that language's `compare` and floor `smoke`.
    """
    extra = [t for t in EXTRA_COMPARE_TARGETS if t in extras]
    compare = [t for t in COMPARE_TARGETS if t in compare_targets]
    jobs = list(BASE)
    smoke_floor = []
    reasons = []
    if extra:
        jobs.extend(["compare-extra", "build-site", "smoke-extra", "archive-results"])
        reasons.append(
            "ci focus: BASE + "
            + ", ".join(extra)
            + " (compare-extra and smoke-extra; required)"
        )
    if compare:
        jobs.append("compare")
        if "build-site" not in jobs:
            jobs.extend(["build-site", "archive-results"])
        if "smoke" not in jobs:
            jobs.append("smoke")
        smoke_floor.extend(compare)
        reasons.append(
            "ci focus: "
            + ", ".join(compare)
            + " (compare and floor smoke; required)"
        )
    if jruby:
        if "build-site" not in jobs:
            jobs.extend(["build-site", "archive-results"])
        jobs.append("compare-jruby")
        if "smoke" not in jobs:
            jobs.append("smoke")
        smoke_floor.append("jruby")
        reasons.append("ci:jruby: compare-jruby + smoke jruby (required)")
    if spinel:
        for job in (*CORE, "spinel-framework", "build-site", "archive-results"):
            if job not in jobs:
                jobs.append(job)
        reasons.append("ci:spinel: CORE Spinel lane (required)")
    if not reasons:
        reasons.append("ci focus: BASE only")
    return finish(
        jobs,
        extra,
        smoke_floor,
        False,
        False,
        bool(spinel),
        reasons,
        smoke_extra=extra,
        compare=compare,
        focus_required=bool(extra) or jruby,
        hard_spinel=bool(spinel),
        spinel_tests=list(SPINEL_TESTS) if spinel else None,
    )


def native_coverage(path):
    """Identify native core/focused suites and interpreter-only exceptions."""
    interpreter_only = path.startswith(
        "runtime/spinel/scaffold/ruby_overlay/"
    ) or path in {
        "runtime/spinel/db_jruby.rb",
        "runtime/spinel/markly_jruby.rb",
        "runtime/spinel/db_cruby.rb",
        "runtime/spinel/pg_driver_cruby.rb",
        "runtime/spinel/message_digest_cruby.rb",
        "runtime/spinel/module_delegate.rb",
    }
    native = (
        path.startswith(("runtime/ruby/", "runtime/spinel/", "runtime/gems/", "src/emit/ruby/"))
        or path == "src/emit/ruby.rs"
        or (path.startswith("tests/spinel") and path.endswith((".rs", ".rb")))
        or path in {f"tests/{name}.rs" for name in SPINEL_TESTS}
        or path == "tests/support/db_concurrency_spinel.rb"
        or path == "tests/support/full_forwarding.rs"
        or path in {
            "src/analyze/forwarding.rs",
            "tests/spinel_toolchain/forwarding_spinel_native.rs",
            "tests/support/forwarding_spinel_native.rs",
        }
    ) and not interpreter_only
    suites = set()
    # Owning a suite also selects CORE, so these run the native HTTP half
    # (tests/spinel_toolchain/route_request_defaults.rs) in spinel-toolchain.
    if path in {
        "src/ingest/routes.rs", "src/lower/routes.rs", "src/lower/routes_to_library/mod.rs", "src/dialect.rs",
        "src/build_target.rs", "src/lower/route_guards.rs", "src/project.rs", "runtime/ruby/action_dispatch/router.rb",
        "runtime/ruby/action_dispatch/router.rbs", "runtime/spinel/scaffold/main.rb", "runtime/spinel/test/test_helper.rb", "runtime/spinel/test/test_helper.rbs",
        "tests/emit_and_run/route_request_defaults.rs", "tests/support/route_request_defaults.rs",
    } or path.startswith("tests/support/route_request_defaults/"):
        suites.add("route_request_defaults")
    if path in {
        "src/analyze/registry/stdlib.rs", "src/analyze/registry/library.rs", "src/project.rs",
        "tests/openssl_registrations.rs", "tests/support/openssl_registrations.rb",
        "tests/support/cipher_registrations.rb", "runtime/spinel/message_digest.rb",
    }:
        suites.add("openssl_registrations")
    if path == "src/analyze/mod.rs":
        suites.add("class_object_return_rbs")
    if path in {"src/analyze/mod.rs", "src/analyze/body/mod.rs"}:
        suites.add("module_self_argument_rbs")
        suites.add("class_object_container_rbs")
        suites.add("kernel_method_shadowing")
    if path == "src/analyze/body/send.rs":
        suites.add("kernel_method_shadowing")
    if path in {
        "src/dialect.rs",
        "src/ingest/model.rs",
        "src/ingest/model/validations.rs",
        "src/ingest/each_validator.rs",
        "src/ingest/app.rs",
        "src/ingest/sti_validations.rs",
        "src/ingest/validates_with.rs",
        "src/lower/model_to_library/validations.rs",
    }:
        suites.add("validation_prepend")
    if path in {"src/emit/ruby.rs", "src/emit/ruby/expr.rs"}:
        suites.add("conditional_expression_parens")
    if path.startswith("runtime/ruby/") and path.endswith((".rb", ".rbs")):
        suites.add("framework_tests_spinel")
    if path in {"runtime/ruby/active_support_ext.rb", "src/lower/blank.rs", "src/lower/mod.rs", "src/lower/jbuilder_to_library/mod.rs"}:
        suites.add("object_blank")
    if path in {"runtime/ruby/active_support_ext.rb", "src/lower/symbolize_keys.rs", "src/lower/config_reader.rs", "src/lower/mod.rs"}:
        suites.add("untyped_key_conversion")
        suites.add("hash_deep_transform")
    # `Model.transaction` (rollback, nesting, savepoints) lives here; its
    # gate compiles it with the real_blog fixture.
    if path in {
        "runtime/ruby/active_record/connection.rb",
        "runtime/ruby/active_record/connection.rbs",
    }:
        suites.add("spinel_transaction_connection")
    focused = re.fullmatch(r"tests/([^/]+)\.(?:rs|rb)", path)
    if focused and focused[1] in SPINEL_TESTS:
        suites.add(focused[1])
    # A fixture shared as tests/support/<name>.rs by `emit_and_run` and tests/<name>_spinel.rs selects that lane.
    shared = re.fullmatch(r"tests/support/([^/]+)\.rs", path)
    if shared and f"{shared[1]}_spinel" in SPINEL_TESTS:
        suites.add(f"{shared[1]}_spinel")
    if path in {"src/emit/ruby/rbs.rs", "src/emit/ruby/library.rs", "src/rbs.rs", "src/ingest/sorbet_sig.rs", "src/app.rs", "src/ingest/app.rs"}:
        suites.add("qualified_constant_rbs")
    if path in {
        "src/ingest/settled_conditionals.rs",
        "src/lower/defined_const_fold.rs",
        "src/analyze/body/const_resolution/mod.rs",
        "src/analyze/body/mod.rs",
        "src/analyze/registry/stdlib.rs",
        "src/gems.rs",
        "src/project.rs",
        "tests/stdlib_gem_fates.rs",
    } or path.startswith("tests/did_you_mean/"):
        suites.add("did_you_mean")
    if path in {
        "src/analyze/registry/stdlib.rs", "src/project.rs",
        "tests/net_http_exceptions.rs", "tests/net_http_patch.rs",
        "tests/emit_and_run/net_http_patch.rs",
    }:
        suites.add("net_http_exceptions")
    if path in {"tests/spinel_net_http_transport.rb", "tests/spinel_net_http_stream.rb", "tests/spinel_net_http_raise.rb", "tests/webmock_forms.rb"} or path.startswith("runtime/gems/webmock/"):
        suites.add("spinel_net_http_start")
    if path.startswith("tests/spinel_stream_error") or path in {
        "tests/support/server_check_io.rb",
        "runtime/spinel/tep/server.rb", "runtime/spinel/tep/server_threaded.rb",
        "runtime/spinel/tep/server_scheduled.rb", "runtime/spinel/tep/streamer.rb",
    }:
        suites.add("spinel_stream_error")
    if path.startswith("tests/spinel_chunked_body") or path in {
        "tests/spinel_toolchain/chunked_body.rs",
        "tests/support/server_check_io.rb",
        "tests/tep_server_harness.rb", "tests/spinel_body_pause.rs", "tests/spinel_body_pause.rb",
        "runtime/spinel/tep/tep_core.rb", "runtime/spinel/tep/chunked_body.rb",
        "runtime/spinel/tep/request.rb", "runtime/spinel/tep/parser.rb",
        "runtime/spinel/tep/net.rb", "runtime/spinel/tep/tep.rb",
        "runtime/spinel/tep/server.rb", "runtime/spinel/tep/server_threaded.rb",
        "runtime/spinel/tep/server_scheduled.rb",
    }:
        suites.add("spinel_chunked_body")
    if path in {"runtime/spinel/net_http.rb", "src/analyze/registry/stdlib.rs", "src/analyze/body/send.rs"} or path.startswith("tests/net_http_tls/"):
        suites.add("net_http_tls")
    if path.startswith("tests/spinel_faye_websocket/") or path == "runtime/spinel/faye_websocket.rb":
        suites.add("spinel_faye_websocket")
    if path.startswith(("tests/spinel_websocket_lifecycle", "runtime/spinel/tep/websocket")) or path in {
        "runtime/spinel/tep/net.rb", "runtime/spinel/tep/server_threaded.rb",
    }:
        suites.add("spinel_websocket_lifecycle")
    if path == "tests/support/db_concurrency_spinel.rb":
        suites.add("db_sqlite_concurrency")
    # The fixture app beside its harness selects the same suite.
    if path.startswith("tests/find_or_create_bang_records/"):
        suites.add("find_or_create_bang_records")
    if path.startswith("tests/select_alias_index/"):
        suites.add("select_alias_index")
    if (
        path in GENERATED_COLUMNS_SPINEL_INPUTS
        or path.startswith("tests/support/generated_columns_")
        or path.startswith("src/lower/arel/")
        or path.startswith("src/lower/model_to_library/adapter_emit/")
    ):
        suites.add("generated_columns_spinel")
    if path in {
        "tests/schema_constraints.rs", "src/schema.rs", "src/ingest/schema.rs", "src/ingest/app.rs",
        "src/ingest/database_yml.rs", "src/schema/generated.rs", "tests/support/emit_and_run.rs",
        "src/emit/shared/schema_sql.rs", "src/lower/model_to_library/schema.rs", "src/lower/scope_chain.rs",
        "src/emit/roda.rs", "src/emit/ruby/library.rs",
        "src/lower/model_to_library/mod.rs",
    } or path.startswith("tests/support/schema_constraints_"):
        suites.add("schema_constraints")
    if path in {
        "tests/schema_default_expressions.rs", "src/schema.rs", "src/schema/generated.rs",
        "src/ingest/schema.rs", "src/emit/shared/schema_sql.rs", "src/emit/roda.rs",
        "src/lower/arel/ir.rs", "src/lower/arel/visitor.rs", "src/lower/model_to_library/mod.rs",
        "src/lower/model_to_library/adapter_emit/mod.rs",
        "src/lower/model_to_library/schema.rs", "src/session.rs", "src/project.rs",
    } or path.startswith("tests/support/schema_defaults_"):
        suites.add("schema_default_expressions")
    if path in {
        "tests/schema_keys.rs", "src/schema.rs", "src/ingest/schema.rs", "src/emit/shared/schema_sql.rs",
        "src/emit/roda.rs", "src/ingest/sequel_model.rs", "src/analyze/graphql.rs",
        "src/ingest/sequel_migration.rs", "src/ingest/structure_sql.rs", "src/ingest/roda_app.rs",
    } or path.startswith("tests/support/schema_keys_"):
        suites.add("schema_keys")
    if path in JSON_TYPES_SPINEL_INPUTS:
        suites.add("postgres_json_types_spinel")
    if path in APP_REOPENS_INPUTS:
        suites.add("app_reopens_runtime_class")
    if path in ARRAY_COLUMN_SPINEL_INPUTS or path.startswith("src/lower/model_to_library/adapter_emit/"):
        suites.add("array_column_storage_spinel")
    # Gate drivers stay flat beside their Rust harness. Match the most
    # specific suite first (e.g. param_binds_values before param_binds).
    if path == "tests/param_binds_text_cleanup.rb":
        suites.add("param_binds_cleanup")
    elif path.startswith("tests/") and path.endswith(".rb"):
        stem = path[len("tests/"):-len(".rb")]
        for suite in reversed(PARAM_BIND_TESTS):
            if stem == suite or stem.startswith(suite + "_"):
                suites.add(suite)
                break
    if path == "runtime/spinel/test/statement_cache_cases.rb":
        suites.add("param_binds")
    # Not param_binds_values alone: on Spinel its gate runs in param_binds' native_gates_spinel, with the others.
    if path in {"tests/support/param_binds_apps.rs", "tests/param_binds_values.rb"}:
        suites.update(("param_binds", "param_binds_values"))
    if path.startswith("runtime/gems/rack_mini_profiler/") or path in {
        "src/gems/rack_mini_profiler.rs",
        "runtime/spinel/request_hooks.rb",
    }:
        suites.add("spinel_mini_profiler")
    if path in {
        "runtime/spinel/active_support_instrumentation.rb",
        "runtime/ruby/active_support_notifications.rb",
        "runtime/ruby/active_support_notifications.rbs",
        "src/lower/view_instrumentation.rs",
    }:
        suites.update(("spinel_active_support_instrumentation", "spinel_mini_profiler"))
    if path in PG_DB_INPUTS or path in PG_APP_INPUTS or path in PG_ARRAY_INPUTS:
        suites.add("spinel_pg_db")
    suites.update(DB_CONTRACT_INPUTS.get(path, ()))
    if path in {
        "tests/support/emit_and_run.rs",
        "src/lower/model_to_library/adapter_emit.rs",
        "src/emit/ruby/library.rs",
    } or path.startswith(("src/lower/arel/", "src/lower/model_to_library/adapter_emit/")):
        suites.update(PARAM_BIND_TESTS)
    if path.startswith(("runtime/spinel/", "runtime/ruby/")) and not interpreter_only:
        name = path.rsplit("/", 1)[-1]
        owned_tests = set()
        if path in {
            "runtime/spinel/secure_random_stub.rb",
            "runtime/spinel/secure_random_stub.rbs",
        }:
            owned_tests.add("openssl_random")
        if name == "statement_cache_cases.rb":
            owned_tests.add("param_binds")
        if any(word in name for word in ("web_push", "base64")):
            owned_tests.add("spinel_web_push_crypto")
        if any(
            word in name
            for word in (
                "signed_cookie",
                "message_verifier",
                "signed_id",
                "message_digest",
                "base64",
            )
        ) or path.startswith("runtime/spinel/tep/url."):
            owned_tests.add("rails_compat_vectors_spinel")
        if name in {
            "db_pg.rb",
            "db_pg.rbs",
            "pg_errors.rb",
            "pg_errors.rbs",
            "pg_driver.rb",
            "pg_driver.rbs",
        }:
            # PostgreSQL, not SQLite: the SQLite database suites below
            # never load it.
            owned_tests.add("spinel_pg_db")
        elif any(
            word in path for word in ("/db", "sqlite", "active_support_time_parsing")
        ):
            # Shared database inputs own lease/ownership, binds, cache recency,
            # and the snapshot / write-permit / checkpoint policy.
            owned_tests.update(
                (
                    "spinel_db_lease",
                    *PARAM_BIND_TESTS,
                    "spinel_stmt_cache_lru",
                    "stmt_stats",
                    "db_sqlite_concurrency",
                    "spinel_db_contract",
                )
            )
        if any(word in name for word in ("param", "multipart", "request")):
            owned_tests.add("spinel_param_builder")
        if path in NET_HTTP_INPUTS:
            owned_tests.add("spinel_net_http_start")
        if name in {
            "date.rb",
            "date.rbs",
            "active_support_date_parsing.rb",
            "active_support_date_parsing.rbs",
            "active_record_date_serialization.rb",
            "active_record_date_serialization.rbs",
            "sqlite_adapter.rb",
        }:
            owned_tests.add("date_columns_spinel")
        if name == "sqlite_adapter.rb":
            owned_tests.add("row_from_raw_hash_spinel")
        if name in {
            "active_record_date_serialization.rb",
            "active_record_serialization.rb",
        }:
            owned_tests.add("framework_tests_spinel")
        if (
            path.startswith("runtime/spinel/")
            and not path.startswith("runtime/spinel/scaffold/")
            and not owned_tests
        ):
            owned_tests.add("framework_tests_spinel")
        suites.update(owned_tests)
    if path in ACTIVE_JOB_PAYLOAD_INPUTS or path.startswith("tests/active_job_payload/"):
        suites.add("active_job_payload")
    if path in {"src/ingest/app.rs", "src/lower/job_payload.rs", "src/lower/job_class_side.rs",
                "runtime/spinel/solid_queue_runner.rb", "tests/support/solid_queue_worker.rs"} or path.startswith("tests/solid_queue_durability/"):
        suites.add("solid_queue_durability")
    if path in SIDEKIQ_PUSH_INPUTS or path.startswith("tests/sidekiq_push/"):
        suites.add("sidekiq_push")
    if path in SIDEKIQ_WORKER_INPUTS or path.startswith("tests/sidekiq_worker/"):
        suites.add("sidekiq_worker")
    if (
        path.startswith(("tests/rails_compat/", "tests/params_vectors/"))
        or path == "tests/rails_compat_vectors.rb"
    ):
        suites.add(
            "spinel_param_builder"
            if path.startswith("tests/params_vectors/")
            else "rails_compat_vectors_spinel"
        )
    return native, interpreter_only, suites


def archive_and_campfire_jobs(path, interpreter_only):
    """Select packaging and Campfire consumers, not every native runtime edit."""
    jobs = set()
    if path.startswith("runtime/spinel/scaffold/") and not interpreter_only:
        jobs.update((*CORE, "spinel-smoke", "build-site"))
    if path.startswith(("scripts/campfire-compare", "scripts/build-campfire-compare")):
        jobs.update(
            ("spinel-build", "campfire-spinel-build", "campfire-spinel-compare")
        )
    if path.startswith("scripts/campfire-db-differential"):
        jobs.update(("spinel-build", "campfire-spinel-db"))
    campfire_archive = (
        path.startswith(
            (
                "scripts/build-campfire-archive",
                "scripts/campfire-archive",
                "e2e/campfire/",
            )
        )
        or path == "scripts/campfire-docker-files"
    )
    shared_smoke = (
        path.startswith("e2e/") and not path.startswith("e2e/campfire/")
    ) or path in {
        "scripts/smoke",
        "scripts/ci-playwright-install",
        "scripts/ci-npm",
    }
    if campfire_archive or shared_smoke:
        jobs.update(
            (
                "spinel-build",
                "campfire-archive-build",
                "campfire-smoke",
                "campfire-smoke-docker",
            )
        )
    if shared_smoke:
        jobs.add("spinel-smoke")
    return jobs


def select(
    paths,
    *,
    full=False,
    spinel_lane=False,
    focus_extras=(),
    focus_jruby=False,
    focus_spinel=False,
    focus_compare=(),
    publish=False,
    project_scope=None,
    pull_request=False,
):
    focus_extras = tuple(focus_extras or ())
    focus_compare = tuple(focus_compare or ())
    # Publication always requires full mode — reject before any narrow lane
    # (focus / main Spinel) can silently drop publish=True.
    if publish and not full:
        raise ValueError("publication requires full validation mode")
    # Focus labels narrow the plan before path ownership or unknown-input
    # Spinel. ci:full still falls through to the full ledger below.
    if not full and (focus_extras or focus_jruby or focus_spinel or focus_compare):
        return focus_plan(focus_extras, focus_jruby, focus_spinel, focus_compare)
    if spinel_lane and not full:
        return finish(
            list(SPINEL_LANE),
            [],
            [],
            False,
            False,
            True,
            ["main/unknown: Ruby floor plus advisory Spinel suite"],
            spinel_tests=list(SPINEL_TESTS),
        )
    targets, smoke = set(), set()
    jobs_selected, spinel_tests = set(), set()
    wasm = site = spinel = False
    wasm_check = ""
    reasons = []
    for path in paths:
        # The module every suite names, not the file it presents: the owners below are keyed by the module.
        if path == "tests/support/emit_and_run/harness.rs":
            path = "tests/support/emit_and_run.rs"
        if path in {"src/ingest/public_file_server_config.rs", "src/ingest/json_response_config.rs"}:
            reasons.append(f"{path}: spinel-build and the native JSON response contract")
            spinel = True
            jobs_selected.update(CORE)
            spinel_tests.add("render_json_encoder_spinel")
        if path in {"runtime/ruby/action_controller/base.rb", "runtime/ruby/action_controller/base.rbs"}:
            targets.update(EXTRA_COMPARE_TARGETS)
            spinel_tests.add("render_json_encoder_spinel")
            reasons.append(f"{path}: shared controller runtime on every extra language")

        if path in {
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
            "tests/emit_and_run/data_record_siblings.rs",
            "tests/spinel_toolchain/data_record_siblings.rs",
            "tests/support/data_record_siblings.rs",
        }:
            reasons.append(f"{path}: unit and spinel-toolchain (file-level Data records)")
            spinel = True
            jobs_selected.update(CORE)
            spinel_tests.add("data_record_composition")
        if path in {
            "src/database.rs",
            "src/ingest/database_ownership.rs",
            "src/ingest/database_yml.rs",
            "src/ingest/expr.rs",
            "tests/database_routes.rs",
            "tests/spinel_toolchain/database_routes.rs",
            "tests/support/database_routes.rs",
        }:
            reasons.append(f"{path}: unit and spinel-toolchain (role and shard routes)")
            spinel = True
            jobs_selected.update(CORE)
        if path in {"tests/emit_and_run/class_body_calls.rs", "tests/support/class_body_calls.rs"}:
            reasons.append(f"{path}: unit (emit_and_run), spinel-toolchain (ordinary class-body calls)")
            spinel = True
            jobs_selected.update(CORE)
        if path in {"tests/constant_only_files_run.rs", "tests/support/constant_only_files.rs"}:
            reasons.append(f"{path}: unit and spinel-toolchain (files of constants alone)")
            spinel = True
            jobs_selected.update(CORE)
        if path in AFTER_INITIALIZE_BOOT_INPUTS:
            reasons.append(f"{path}: unit and spinel-toolchain (after_initialize boot order)")
            spinel = True
            jobs_selected.update(CORE)
        if path.startswith("tests/support/controller_content_type_writer/"):
            reasons.append(f"{path}: unit (controller_content_type_writer)")
        if path == "src/project.rs" and project_scope in PROJECT_BUILDERS.values():
            targets.update(("ruby", "jruby"))
            smoke.update(("ruby", "jruby"))
            if project_scope == "ruby-family":
                spinel = True
                jobs_selected.update(SPINEL)
                spinel_tests.update(SPINEL_TESTS)
            reasons.append(f"{path}: proven {project_scope} assembly bodies only")
            continue
        match = re.match(r"(?:src/emit/|runtime/)([^/.]+)(?:[/.]|$)", path)
        test = re.match(
            r"tests/(?:framework_tests_)?([a-z]+)_toolchain\.rs$|tests/framework_tests_([a-z]+)\.rs$",
            path,
        )
        target = (
            match[1]
            if match
            else next((v for v in test.groups() if v), None)
            if test
            else None
        )
        if path in JRUBY_BIND_INPUTS:
            targets.add("jruby")
            reasons.append(f"{path}: JDBC bind contract")
        native, interpreter_only, owned_tests = native_coverage(path)
        spinel_tests.update(owned_tests)
        if native or owned_tests:
            spinel = True
            jobs_selected.update(CORE)
        if native:
            reasons.append(f"{path}: native Spinel core")
        if path in SIDEKIQ_LIVE_INPUTS or path.startswith(("tests/sidekiq_push_live/", "tests/sidekiq_worker_live/", "tests/redis_cable_live/")):
            spinel = True
            jobs_selected.add("sidekiq-live")
            reasons.append(f"{path}: live Sidekiq gate")
        if path.startswith(PROBE_INPUTS):
            jobs_selected.add(PROBES)
            reasons.append(f"{path}: differential probes on TypeScript and Go")
        if target in TARGETS or target == "spinel":
            owners = (
                {"ruby", "jruby", "spinel"}
                if target in {"ruby", "spinel"} and not path.startswith("runtime/ruby/")
                else {target}
            )
            if (
                path.startswith(("runtime/ruby/", "runtime/spinel/"))
                or (path.startswith("tests/spinel") and path.endswith(".rs"))
                or path in {f"tests/{name}.rs" for name in SPINEL_TESTS}
            ):
                owners = set()  # Native framework coverage; no interpreted archives.
            if interpreter_only:
                owners = (
                    {"jruby"}
                    if path.endswith(("db_jruby.rb", "markly_jruby.rb"))
                    else {"ruby", "jruby"}
                )
            targets.update(owners - {"spinel"})
            smoke.update(owners - {"spinel"})
            spinel |= "spinel" in owners
            if owners:
                reasons.append(f"{path}: {', '.join(sorted(owners))}")
        elif target == "shared":
            full = True
            reasons.append(f"{path}: shared code generation")
        if path.startswith("wasm/"):
            wasm = True
            reasons.append(f"{path}: WASM/browser compiler")
        # Not only wasm/: the browser compiler is the whole crate with modules left out for wasm32, and a src/ change that named one of them reached main green (#3543).
        if not wasm_check and (path.startswith(("src/", ".github/actions/build-wasm/")) or path in {"Cargo.toml", "Cargo.lock", "build.rs"}):
            wasm_check = path
        if path.startswith(("site/", "docs/guide/")):
            site = wasm = True
        # The docs renderer and Progress build alone and offline, with no
        # compiler, fixture or WASM; publication renders them in
        # assemble-site. Other docs refresh with the next publication.
        if path.startswith("docs-site/"):
            jobs_selected.add("docs-site")
            reasons.append(f"{path}: docs site")
        if (
            path.startswith("e2e/") and not path.startswith("e2e/campfire/")
        ) or path in {
            "scripts/smoke",
            "scripts/ci-playwright-install",
            "scripts/ci-npm",
            "scripts/create-blog",
            "scripts/create-store",
            "bin/rh",
        }:
            smoke.update(TARGETS)
            spinel = True
        if (
            path.startswith(("tools/compare/", "tests/framework_test_support"))
            or path == "scripts/compare"
        ):
            targets.update(TARGETS)
            spinel = True
            jobs_selected.update(CORE)
            if path.startswith("tests/framework_test_support"):
                spinel_tests.add("framework_tests_spinel")
        archive_jobs = archive_and_campfire_jobs(path, interpreter_only)
        if archive_jobs:
            spinel = True
            jobs_selected.update(archive_jobs)
    if full:
        targets.update(TARGETS)
        smoke.update(TARGETS)
        wasm = site = spinel = True
        reasons.append("full validation requested")
        jobs_selected.update(SPINEL)
        jobs_selected.update(SPINEL_FULL_OR_PATH)
        jobs_selected.add(PROBES)
        spinel_tests.update(SPINEL_TESTS)
    if spinel:
        jobs_selected.add("spinel-build")
    jobs = list(BASE)
    extra = [t for t in EXTRA_COMPARE_TARGETS if t in targets]
    compare = [t for t in COMPARE_TARGETS if t in targets]
    floor_smoke = [t for t in FLOOR_SMOKE_TARGETS if t in smoke]
    extra_smoke = [t for t in EXTRA_COMPARE_TARGETS if t in smoke]
    if compare:
        jobs.append("compare")
    if extra:
        jobs.append("compare-extra")
    # Not on a push: the scheduled Full validation compiles every target there.
    shared = [path for path in paths if path.startswith(STRICT_COMPILE_INPUTS)] if pull_request else []
    # Only what the required compare builds is left out: a target compare-extra selected may fail there and stay green.
    strict_compile = [t for t in STRICT_COMPILE_TARGETS if t not in compare] if shared else []
    if strict_compile:
        jobs.append("strict-compile")
        reasons.append(f"{shared[0]}: shared by every target, so {', '.join(strict_compile)} must still compile")
    if "jruby" in targets:
        jobs.append("compare-jruby")
    if wasm or "typescript" in targets:
        jobs.append("browser-smoke-typescript")
    if wasm:
        jobs.extend(["build-wasm", "browser-smoke-ide"])
    elif wasm_check:
        # Not the release build: a check answers whether the crate still compiles for wasm32, in a fraction of the time.
        jobs.append("wasm-check")
        reasons.append(f"{wasm_check}: the browser compiler must still compile")
    if floor_smoke or extra_smoke or site:
        jobs.append("build-site")
    if floor_smoke:
        jobs.append("smoke")
    if extra_smoke:
        jobs.append("smoke-extra")
    if spinel_tests:
        jobs_selected.add("spinel-framework")
    if "spinel-smoke" in jobs_selected:
        jobs_selected.add("build-site")
    if "build-site" in jobs_selected and "build-site" not in jobs:
        jobs.append("build-site")
    if "build-site" in jobs or {"build-site", "campfire-archive-build"} & jobs_selected:
        jobs_selected.add("archive-results")
    jobs.extend(
        j
        for j in [*SPINEL, *SPINEL_FULL_OR_PATH, PROBES, "archive-results", "docs-site"]
        if j in jobs_selected
    )
    if publish:
        if not full:
            raise ValueError("publication requires full validation mode")
        jobs.append("assemble-site")
    plan = finish(
        jobs,
        extra,
        floor_smoke,
        wasm,
        site,
        spinel,
        reasons,
        publish,
        [t for t in SPINEL_TESTS if t in spinel_tests],
        smoke_extra=extra_smoke,
        compare=compare,
    )
    # (a shared code-generation path promotes the plan to full here, past the caller's labels)
    plan["full"] = full
    plan["strict_compile"] = strict_compile
    return plan


def positive_seconds(value):
    # A bound, not math.isfinite: a huge JSON integer overflows its float conversion; NaN and inf fail it too.
    return isinstance(value, (int, float)) and not isinstance(value, bool) and 0 < value < 86400


def load_spinel_timings(raw):
    """Recorded seconds per kind and test; anything malformed counts as unrecorded."""
    try:
        data = json.loads(raw) if raw.strip() else {}
    except ValueError:
        return {}
    if not isinstance(data, dict):
        return {}
    return {
        kind: {
            name: seconds
            for name, seconds in data[kind].items()
            if positive_seconds(seconds)
        }
        for kind in SPINEL_TIMING_STORED
        if isinstance(data.get(kind), dict)
    }


def spinel_timings_from_env():
    path = os.environ.get("CI_SPINEL_TIMINGS_FILE", "")
    # Not the kept seconds alone: the cache drops them once the repository is over its 10 GB, and every suite then
    # weighed the same until main had run them all again (2026-12-24, framework shards stopped at their budget for an hour).
    if path:
        return spinel_timings_over_committed(path)
    return load_spinel_timings(os.environ.get("CI_SPINEL_TIMINGS", ""))


def spinel_timings_over_committed(path, committed=SPINEL_TIMINGS_COMMITTED):
    """The kept seconds at path, and the committed ones for each test those lack."""
    def read(file):
        try:
            return load_spinel_timings(Path(file).read_text())
        except (OSError, UnicodeError):
            return {}
    kept, seeds = read(path), read(committed)
    return {kind: {**seeds.get(kind, {}), **kept.get(kind, {})} for kind in SPINEL_TIMING_STORED if kind in seeds or kind in kept}


def spinel_test_seconds(test, timings=None):
    recorded = (timings or {}).get("framework", {}).get(test)
    return recorded or SPINEL_TEST_SECONDS.get(test, SPINEL_TEST_DEFAULT_SECONDS)


def spinel_toolchain_seconds(test, timings=None):
    recorded = (timings or {}).get("toolchain", {}).get(test)
    return recorded or SPINEL_TOOLCHAIN_SECONDS.get(test, SPINEL_TOOLCHAIN_DEFAULT_SECONDS)


def spinel_toolchain_cpu(test, timings=None):
    """The CPU seconds recorded for test with its share of the shared builds, or None."""
    return (timings or {}).get(SPINEL_TOOLCHAIN_CPU, {}).get(test)


def spinel_budget(planned, floor, setup_minutes):
    """A shard's budget in seconds (see SPINEL_BUDGET_MARGIN) and its job's timeout-minutes, setup_minutes past it."""
    budget = min(max(math.ceil(planned * SPINEL_BUDGET_MARGIN), floor), SPINEL_BUDGET_CAP)
    if spinel_roll():
        budget = min(budget * SPINEL_ROLL_BUDGET_FACTOR, SPINEL_BUDGET_CAP)
    return {"budget": budget, "timeout_minutes": math.ceil(budget / 60) + setup_minutes + spinel_roll_minutes()}


def spinel_makespan(seconds, workers):
    """When `workers` finish jobs of these seconds started in this order, each by the first one free."""
    free = [0] * workers
    for s in seconds:
        free[free.index(min(free))] += s
    return max(free)


def spinel_framework_seconds(tests, timings=None):
    """A shard's planned seconds, as ci-spinel-framework.sh runs it: its suites longest recorded first (unrecorded last),
    each started as one of its parallel runs frees, and then those it runs alone."""
    recorded = (timings or {}).get("framework", {})
    beside = sorted((t for t in tests if t not in SPINEL_FRAMEWORK_SERIAL), key=lambda t: -recorded.get(t, 0))
    alone = [t for t in tests if t in SPINEL_FRAMEWORK_SERIAL]
    return spinel_makespan([spinel_test_seconds(t, timings) for t in beside], SPINEL_FRAMEWORK_PARALLEL) + sum(
        spinel_test_seconds(t, timings) for t in alone
    )


def spinel_framework_shards(tests, count=SPINEL_FRAMEWORK_SHARDS, timings=None):
    """Longest suite first onto the lightest shard; each shard keeps SPINEL_TESTS order, and has its budget.

    The budget starts once the shard's script does, so its job's limit is three minutes past it for the setup."""
    shards = [[] for _ in range(min(count, len(tests)) or 1)]
    loads = [0] * len(shards)
    for test in sorted(tests, key=lambda t: -spinel_test_seconds(t, timings)):
        i = loads.index(min(loads))
        shards[i].append(test)
        loads[i] += spinel_test_seconds(test, timings)
    return [
        {"shard": i, "tests": mine, **spinel_budget(spinel_framework_seconds(mine, timings), SPINEL_FRAMEWORK_BUDGET, 3)}
        for i, mine in enumerate([t for t in tests if t in shard] for shard in shards)
    ]


def spinel_toolchain_shard(tests, shard, count=SPINEL_TOOLCHAIN_SHARDS, timings=None, units=None):
    """This shard's tests: heaviest first onto the lightest shard that does not end the whole later, and longest first within it."""
    return spinel_toolchain_plan(tests, count, timings, units)[0][shard]


def spinel_toolchain_plan(tests, count=SPINEL_TOOLCHAIN_SHARDS, timings=None, units=None):
    """Each shard's tests, and the seconds each is planned to end at.

    A unit (tests one shared Spinel build would take, from spinel_bundle_plan) goes to one
    shard whole: split across shards, each part pays the build again. A shard is placed as
    ending once its CPU seconds are spread over its cores, and not before its longest item;
    its planned end is also no sooner than its threads take its tests in order, each the first
    one free (five 2000 s tests on four threads take 4000 s), and then the tail on the last."""
    loads = [0] * count
    longest = [0] * count
    tail = (timings or {}).get("toolchain", {}).get(SPINEL_TOOLCHAIN_TAIL, SPINEL_TOOLCHAIN_TAIL_SECONDS)
    loads[-1] = tail * SPINEL_TOOLCHAIN_THREADS
    present = set(tests)
    items = []
    taken = set()
    for unit in units or []:
        unit = sorted(t for t in unit if t in present and t not in taken)
        if unit:
            taken.update(unit)
            items.append(unit)
    items.extend([t] for t in tests if t not in taken)
    # A unit is one build. Its tests' recorded seconds are either their shares of it (#1781),
    # which sum to it, or what each paid compiling alone, which sum to many builds; one build
    # of n cases costs about its heaviest case's, a bit more per case. The lesser of the two.
    def cost(item):
        seconds = [spinel_toolchain_seconds(t, timings) for t in item]
        if not seconds:
            return 0
        return min(sum(seconds), max(seconds) * (1 + (len(item) - 1) / 8))
    # Not the wall seconds where every test has its CPU seconds: those of a unit already sum to its one build.
    def cpu(item):
        seconds = [spinel_toolchain_cpu(t, timings) for t in item]
        return sum(seconds) if all(seconds) else cost(item)
    def ends(i, item):
        load, most = loads[i] + cpu(item), max(longest[i], cost(item))
        # Not its longest item's own seconds alone: beside three others it runs at three quarters of its speed for as long as they last.
        return max(load / SPINEL_TOOLCHAIN_CORES, most + max(load - most, 0) / (3 * SPINEL_TOOLCHAIN_CORES))
    shards = [[] for _ in range(count)]
    for item in sorted(items, key=lambda item: (-cpu(item), item[0])):
        # Not the shard that would end first: beside one long test on one thread the others idled until every shard ended as late.
        # The lightest is taken of those that do not end the whole later. Not before each has an item: a shard without tests fails its job.
        last = max(ends(i, []) for i in range(count))
        i = min(range(count), key=lambda i: (bool(shards[i]), max(ends(i, item), last), loads[i], i))
        loads[i] += cpu(item)
        longest[i] = max(longest[i], cost(item))
        shards[i].extend(item)
    # Not by name order: the threads start the tests in this order, and a long test listed last starts after the
    # short ones and passes the shard's deadline (view_component's native build, about ten minutes).
    shards = [sorted(mine, key=lambda t: (-spinel_toolchain_seconds(t, timings), t)) for mine in shards]
    return shards, [
        max(
            spinel_makespan([spinel_toolchain_seconds(t, timings) for t in mine], SPINEL_TOOLCHAIN_THREADS)
            + (tail if i == count - 1 else 0),
            load / SPINEL_TOOLCHAIN_CORES,
            # Not its own seconds: the shard's other tests run beside it, and view_component's compile met its deadline there.
            most * SPINEL_TOOLCHAIN_THREADS / SPINEL_TOOLCHAIN_CORES,
        )
        for i, (mine, load, most) in enumerate(zip(shards, loads, longest))
    ]


def record_timing(kind, name, seconds, ok, timed_out=False, cpu=None, tests=()):
    if out := os.environ.get("CI_SPINEL_TIMINGS_OUT"):
        Path(out).parent.mkdir(parents=True, exist_ok=True)
        record = {"kind": kind, "name": name, "seconds": max(round(seconds), 1), "ok": ok}
        if timed_out:
            record["timed_out"] = True
        if cpu is not None:
            record["cpu"] = round(cpu, 1)
        # Not the name alone: a suite is recorded under its own, and the harness lists its tests.
        if not reused_builds(out).isdisjoint({name, *tests}):
            record["reused"] = True
        with open(out, "a") as f:
            f.write(json.dumps(record) + "\n")


def reused_builds(out):
    """The tests whose native build came from the store of kept binaries, as the harness lists them beside the records."""
    try:
        return set(Path(f"{out}.reused").read_text().splitlines())
    except (OSError, UnicodeError):
        return set()


def deadline_left():
    """Seconds until CI_SPINEL_DEADLINE (epoch seconds), or None when no deadline is set."""
    try:
        return int(os.environ["CI_SPINEL_DEADLINE"]) - time.time()
    except (KeyError, ValueError):
        return None


def reap(proc, left):
    """proc's exit status and the CPU seconds of it and the children it waited for (None once stopped at left)."""
    reaped = {}
    # Not proc.wait: it reaps the test without its rusage, the CPU seconds of the test and the spinel and cc it waited for.
    waiter = threading.Thread(target=lambda: reaped.update(zip(("pid", "raw", "usage"), os.wait4(proc.pid, 0))), daemon=True)
    waiter.start()
    waiter.join(left)
    if waiter.is_alive():
        os.killpg(proc.pid, signal.SIGKILL)
        waiter.join()
        proc.returncode = 124
        return 124, None
    proc.returncode = os.waitstatus_to_exitcode(reaped["raw"])
    return proc.returncode, reaped["usage"].ru_utime + reaped["usage"].ru_stime


def run_timed(kind, name, command, charged=0, charged_cpu=0, env=None, cases=None):
    start = time.monotonic()
    left = deadline_left()
    if left is not None and left <= 0:
        print(f"::error::{name} not started: past this shard's deadline")
        return 124
    # Its own process group: killing the test alone would leave its spinel and cc children on the CPUs.
    proc = subprocess.Popen(command, start_new_session=left is not None, env=env)
    status, cpu = reap(proc, left)
    if cpu is None:
        print(f"::error::{name} stopped at this shard's deadline")
    charged = charged() if callable(charged) else charged
    # 124 is timeout(1) stopping the command: its seconds are still worth recording.
    record_timing(kind, name, time.monotonic() - start + charged, status == 0, status == 124, cpu + charged_cpu if cpu is not None else None,
                  suite_tests(cases) if cases else ())
    return status


def cpu_of(command, out):
    """Run command and write its CPU seconds, with the children it waited for, to out as {"cpu": seconds}."""
    proc = subprocess.Popen(command)
    status, cpu = reap(proc, None)
    Path(out).parent.mkdir(parents=True, exist_ok=True)
    Path(out).write_text(json.dumps({"cpu": round(cpu, 1)}) + "\n")
    return status


def bundle_seconds():
    """Each test's share of the shared Spinel bundle compiles it took part in, written by spinel_bundle_build.

    A bundled test runs a prebuilt binary in well under a second; recording only that let the
    planner pile every bundled test onto one shard, which then paid all their compiles (#1781).
    """
    path = os.environ.get("RH_SPINEL_BUNDLE", "")
    try:
        data = json.loads((Path(path) / "seconds.json").read_text()) if path else {}
    except (OSError, UnicodeError, ValueError):
        return {}
    if not isinstance(data, dict):
        return {}
    return {name: seconds for name, seconds in data.items() if positive_seconds(seconds)}


def suite_tests(cases):
    """The tests whose cases a suite left in `cases` (RH_SPINEL_BUNDLE_COLLECT)."""
    tests = set()
    for path in Path(cases).glob("*.json"):
        try:
            tests.add(json.loads(path.read_text()).get("test"))
        except (OSError, UnicodeError, ValueError, AttributeError):
            continue
    return {t for t in tests if isinstance(t, str)}


def suite_bundle_seconds(cases):
    """The bundle seconds charged to the tests whose cases a suite left in `cases` (RH_SPINEL_BUNDLE_COLLECT).

    Read once the suite has ended, not when it starts: it starts while the bundle still builds.
    """
    charged = bundle_seconds()
    return sum(charged.get(t, 0) for t in suite_tests(cases))


def bundle_cpu_shares():
    """Each test's share of the shared builds' CPU seconds (cpu.json, by `cpu-of`), split as their seconds are."""
    seconds = bundle_seconds()
    path = os.environ.get("RH_SPINEL_BUNDLE", "")
    try:
        total = json.loads((Path(path) / "cpu.json").read_text()).get("cpu") if path else None
    except (OSError, UnicodeError, ValueError, AttributeError):
        return {}
    whole = sum(seconds.values())
    if not positive_seconds(total) or not whole:
        return {}
    return {name: total * share / whole for name, share in seconds.items()}


def run_tests(kind, tests, parallel, command):
    """Each test in its own process, so each one's seconds can be recorded."""
    charged, charged_cpu = bundle_seconds(), bundle_cpu_shares()
    with ThreadPoolExecutor(max_workers=max(parallel, 1)) as pool:
        statuses = list(pool.map(lambda t: run_timed(kind, t, [*command, t], charged.get(t, 0), charged_cpu.get(t, 0)), tests))
    failed = [t for t, status in zip(tests, statuses) if status != 0]
    # Not the shared build's failure as the test's: other cases' edits ride in that build, so the test is judged again alone.
    if failed and os.environ.get("RH_SPINEL_BUNDLE"):
        alone = {k: v for k, v in os.environ.items() if k != "RH_SPINEL_BUNDLE"}
        print(f"{len(failed)} failed beside a shared build; each runs again alone")
        with ThreadPoolExecutor(max_workers=max(parallel, 1)) as pool:
            # Not the retry's seconds alone: the shared build this test failed beside was paid for, and its failed record is not kept.
            again = list(pool.map(lambda t: run_timed(kind, t, [*command, t], charged.get(t, 0), charged_cpu.get(t, 0), env=alone), failed))
        failed = [t for t, status in zip(failed, again) if status != 0]
    print(f"{len(tests) - len(failed)} passed, {len(failed)} failed")
    for test in failed:
        print(f"::error::{test} failed")
    return bool(failed)


def merge_timings(previous, records, weight=0.5):
    """Each passing test's seconds averaged into its last value; failures keep the last value.

    A stopped test's seconds are a floor: they can raise its value, never lower it, so the slowest runs still count.
    So are a test's whose build was reused: the next change to its tree compiles it again.
    """
    merged = {kind: dict(previous.get(kind, {})) for kind in SPINEL_TIMING_STORED}
    def average(kind, name, seconds, timed_out, reused):
        last = merged[kind].get(name)
        if (timed_out or reused) and last and seconds <= last:
            return
        # Not a first value: with none recorded the plan has its own answer, and this would be no compile's seconds.
        if reused and not last:
            return
        merged[kind][name] = round(last + (seconds - last) * weight) if last else round(seconds)
    for record in records:
        kind, name, seconds = record.get("kind"), record.get("name"), record.get("seconds")
        if kind not in SPINEL_TIMING_KINDS or not isinstance(name, str):
            continue
        timed_out = record.get("timed_out") is True
        if (record.get("ok") is not True and not timed_out) or not positive_seconds(seconds):
            continue
        reused = record.get("reused") is True
        average(kind, name, seconds, timed_out, reused)
        # (a stopped test has no CPU seconds: it was killed, not reaped)
        if kind == "toolchain" and record.get("ok") is True and positive_seconds(record.get("cpu")):
            average(SPINEL_TOOLCHAIN_CPU, name, record["cpu"], False, reused)
    return {kind: seconds for kind, seconds in merged.items() if seconds or kind in SPINEL_TIMING_KINDS}


def finish(
    jobs,
    extra,
    smoke,
    wasm,
    site,
    spinel,
    reasons,
    publish=False,
    spinel_tests=None,
    *,
    smoke_extra=None,
    compare=None,
    focus_required=False,
    hard_spinel=False,
):
    smoke_extra = list(smoke_extra or [])
    compare = list(compare or [])
    archives = (
        ["blog", "spinel", *TARGETS, "typescript-worker", "futamura"]
        if site
        else [
            *smoke,
            *smoke_extra,
            *(["spinel"] if "spinel-smoke" in jobs else []),
        ]
    )
    # ci:spinel focus selects build-site / archive-results without spinel-smoke
    # (Campfire Spinel suite stays off). Still emit the spinel browse archive so
    # `roundhouse --archives` is never called with an empty list (#592).
    if hard_spinel and "build-site" in jobs and "spinel" not in archives:
        archives = [*archives, "spinel"]
    advisory = set(ADVISORY)
    if hard_spinel:
        # Focused CORE Spinel is merge-gate required for the fix round.
        advisory -= SPINEL_FOCUS_HARD
    if not focus_required:
        advisory |= LEDGER_EXTRAS & set(jobs)
    extras_advisory = bool(LEDGER_EXTRAS & advisory & set(jobs))
    # Workflow CoE for CORE / spinel-framework follows this flag.
    spinel_advisory = bool(SPINEL_FOCUS_HARD & advisory & set(jobs))
    return {
        "jobs": jobs,
        "required": [j for j in jobs if j not in advisory and j not in REPORTING],
        "advisory": sorted(advisory & set(jobs)),
        "extra_compare": extra,
        "compare": compare,
        "smoke": smoke,
        "smoke_extra": smoke_extra,
        "archives": archives,
        "wasm": wasm,
        "site": site,
        "spinel": spinel,
        "spinel_tests": spinel_tests or [],
        "spinel_framework_shards": spinel_framework_shards(spinel_tests or []),
        "publish": publish,
        "extras_advisory": extras_advisory,
        "spinel_advisory": spinel_advisory,
        "reasons": reasons,
    }


def git(*args):
    return subprocess.check_output(["git", *args])


def ensure_commit(sha):
    """Fetch a commit by SHA when the plan checkout is too shallow to see it."""
    try:
        git("cat-file", "-e", f"{sha}^{{commit}}")
    except subprocess.CalledProcessError:
        git("fetch", "--no-tags", "--depth=1", "origin", sha)
        git("cat-file", "-e", f"{sha}^{{commit}}")


def project_change_scope(before, after):
    """Narrow only body-only edits in known builders; all other bytes must match.

    This is not a Rust parser. Only indented bodies without raw strings or
    block comments qualify; unknown shapes/signatures/items do not narrow
    and stay on the Ruby floor.
    """
    pattern = re.compile(
        r"(?P<header>^fn (?P<name>"
        + "|".join(sorted(PROJECT_BUILDERS))
        + r")\([^{};]*\{\n)(?P<body>(?:[ \t]+[^\n]*\n|\n)*)^}\n",
        re.MULTILINE,
    )
    # Exclude function-looking text in Rust literals/comments. Block comments
    # (including nested ones) are deliberately unsupported, not half-parsed.
    literals = re.compile(
        r'//[^\n]*|\b[bc]?r(?P<hash>#+)"[\s\S]*?"(?P=hash)'
        r'|"(?:\\[\s\S]|[^"\\])*"'
        r"|'(?:\\(?:u\{[0-9a-fA-F]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])'"
        r"|/\*"
    )
    bodies = []
    skeletons = []
    for source in (before, after):
        found = {}
        excluded = list(literals.finditer(source))
        if any(token[0] == "/*" for token in excluded):
            return None
        lexical = literals.sub(lambda token: re.sub(r"[^\n]", " ", token[0]), source)

        def mask(match):
            if any(token.start() <= match.start() < token.end() for token in excluded):
                return match[0]
            prefix = lexical[: match.start()]
            if any(
                prefix.count(left) != prefix.count(right)
                for left, right in [("{", "}"), ("(", ")"), ("[", "]")]
            ):
                return match[0]  # Nested/macro input is not a top-level builder.
            name, body = match["name"], match["body"]
            code = "\n".join(
                line for line in body.splitlines() if not line.lstrip().startswith("//")
            )
            if name in found or re.search(r'(?<!\w)[bc]?r#*"|/\*', code):
                raise ValueError("ambiguous project assembly body")
            found[name] = body
            return match["header"] + "}\n"

        try:
            skeletons.append(pattern.sub(mask, source))
        except ValueError:
            return None
        bodies.append(found)
    if skeletons[0] != skeletons[1] or bodies[0].keys() != bodies[1].keys():
        return None
    changed = {name for name in bodies[0] if bodies[0][name] != bodies[1][name]}
    if changed:
        scopes = {PROJECT_BUILDERS[name] for name in changed}
        return "ruby-family" if "ruby-family" in scopes else "interpreted"
    return None


def changed_inputs(event, event_name, sha, *, need_project_scope=True):
    if not SHA.fullmatch(sha) or git("rev-parse", "HEAD").decode().strip() != sha:
        raise ValueError("checkout is not the event SHA")
    if event_name == "pull_request":
        pr = event["pull_request"]
        base, head = pr["base"]["sha"], pr["head"]["sha"]
        if not SHA.fullmatch(base) or not SHA.fullmatch(head):
            raise ValueError("PR event is missing base/head SHAs")
        parents = git("show", "-s", "--format=%P", "HEAD").decode().split()
        # Prefer the merge commit's first parent when this is the PR merge
        # tree: GitHub's merge ref can land on a newer main than the event's
        # base.sha. Do not fetch the fork head from origin; it is already a
        # parent of the merge commit, or HEAD itself.
        if len(parents) == 2 and parents[1] == head:
            base = parents[0]
        elif sha != head:
            raise ValueError("checkout is not the event's PR merge tree or head")
        ensure_commit(base)
    elif event_name == "push":
        base = event["before"]
        if not SHA.fullmatch(base) or base == "0" * 40:
            raise ValueError("no previous main tree")
        ensure_commit(base)
    else:
        return [], None
    # Renames become a deletion and addition; both ownership sets are selected.
    paths = [
        p.decode("utf-8")
        for p in git("diff", "--name-only", "--no-renames", "-z", base, sha).split(
            b"\0"
        )
        if p
    ]
    scope = None
    if need_project_scope and "src/project.rs" in paths:
        entries = [
            git("ls-tree", ref, "--", "src/project.rs").split() for ref in (base, sha)
        ]
        if all(entry and entry[0] == b"100644" for entry in entries):
            scope = project_change_scope(
                git("show", f"{base}:src/project.rs").decode("utf-8"),
                git("show", f"{sha}:src/project.rs").decode("utf-8"),
            )
    return paths, scope


def check_results(plan, needs, *, compact=False):
    if compact:
        # Compact gate only observes the publication floor jobs in its needs
        # graph. Spinel/full extras are enforced by ci-summary, not here.
        required = [job for job in PUBLICATION if job in plan["jobs"]]
    else:
        required = plan["required"]
    failures = [
        f"{j}: {needs.get(j, {}).get('result', 'missing')}"
        for j in required
        if needs.get(j, {}).get("result") != "success"
    ]
    if needs.get("plan", {}).get("result") != "success":
        failures.append("plan: no successful routing decision")
    if (
        not compact
        and needs.get("compact-required", {}).get("result") != "success"
    ):
        failures.append("compact-required: no successful baseline gate")
    # Advisory work never blocks the gate, but incomplete work is not complete.
    # Compact only claims completeness for the publication floor it can see.
    # Prefer the plan's advisory set (focus can harden CORE Spinel / extras);
    # older plan blobs without the field fall back to the static Spinel set.
    advisory = set(plan["advisory"]) if "advisory" in plan else set(ADVISORY)
    tracked = required if compact else plan["jobs"]
    complete = not failures and all(
        _advisory_complete(j, needs.get(j, {}), advisory, plan) for j in tracked
    )
    return failures, complete


def _advisory_complete(job, need, advisory, plan=None):
    """Whether one selected job counts as actually finished.

    Under continue-on-error, GitHub reports needs.*.result=success even when
    the job failed. Spinel advisory jobs expose an execution (or GC-mode)
    output from an always() receipt; require that. Matrix ledger extras
    (compare-extra / smoke-extra) cannot prove every cell passed via a
    single job output, so they never count as complete while advisory —
    merge still ignores them via plan["required"].
    """
    if need.get("result") != "success":
        return False
    if job not in advisory:
        return True
    if job in LEDGER_EXTRAS:
        return False
    keys = {
        "campfire-spinel-compare": ["default", "minor-gc", "verify-gen"],
        "spinel-toolchain": [f"shard-{i}" for i in range(SPINEL_TOOLCHAIN_SHARDS)],
        "spinel-framework": [
            f"shard-{s['shard']}"
            for s in (plan or {}).get("spinel_framework_shards", [])
        ]
        or ["execution"],
    }.get(job, ["execution"])
    return all(need.get("outputs", {}).get(key) == "success" for key in keys)


def publication_caller_allowed(repository, ref, event_name):
    """True only for scheduled / dispatched Full validation on canonical main."""
    return (
        repository == CANONICAL_REPOSITORY
        and ref == "refs/heads/main"
        and event_name in {"schedule", "workflow_dispatch"}
    )


def write_outputs(values):
    output = os.environ.get("GITHUB_OUTPUT")
    lines = "".join(
        f"{key}={json.dumps(value, separators=(',', ':')) if not isinstance(value, str) else value}\n"
        for key, value in values.items()
    )
    if output:
        with open(output, "a") as f:
            f.write(lines)
    print(lines, end="")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "command",
        choices=["plan", "gate", "compact-gate", "toolchain-shard", "toolchain-tests", "toolchain-budgets", "timed", "cpu-of", "run-tests", "merge-timings"],
    )
    parser.add_argument("--shard", type=int)
    parser.add_argument("--units")
    parser.add_argument("--kind", choices=SPINEL_TIMING_KINDS)
    parser.add_argument("--name")
    parser.add_argument("--charged", type=float, default=0)
    parser.add_argument("--charge-cases")
    parser.add_argument("--parallel", type=int, default=os.cpu_count() or 1)
    parser.add_argument("--previous")
    parser.add_argument("--records")
    parser.add_argument("--out")
    argv = sys.argv[1:]
    split = argv.index("--") if "--" in argv else len(argv)
    args = parser.parse_args(argv[:split])
    command = argv[split + 1 :]
    if args.command in ("toolchain-shard", "toolchain-budgets"):
        tests = [line.strip() for line in sys.stdin if line.strip()]
        units = json.loads(Path(args.units).read_text()) if args.units and Path(args.units).is_file() else None
        shards, seconds = spinel_toolchain_plan(tests, timings=spinel_timings_from_env(), units=units)
        if args.command == "toolchain-budgets":
            # Each shard's deadline is set as its job starts, so its job's limit is a minute past it.
            write_outputs({"budgets": [spinel_budget(s, SPINEL_TOOLCHAIN_BUDGET, 1) for s in seconds]})
            return False
        for test in shards[args.shard]:
            print(test)
        return False
    if args.command == "toolchain-tests":
        gems = os.environ.get("CI_SPINEL_GEMS") == "true"
        for line in sys.stdin:
            if line.strip() and (gems or not is_gem_toolchain_test(line.strip())):
                print(line.strip())
        return False
    if args.command == "timed":
        # The command's own status: the framework loop tells timeout(1)'s 124 from a failure.
        charged = (lambda: args.charged + suite_bundle_seconds(args.charge_cases)) if args.charge_cases else args.charged
        return run_timed(args.kind, args.name, command, charged, cases=args.charge_cases)
    if args.command == "cpu-of":
        return cpu_of(command, args.out)
    if args.command == "run-tests":
        tests = [line.strip() for line in sys.stdin if line.strip()]
        return run_tests(args.kind, tests, args.parallel, command)
    if args.command == "merge-timings":
        previous = spinel_timings_over_committed(args.previous)
        records = []
        for path in sorted(Path(args.records).glob("*.jsonl")) if Path(args.records).is_dir() else []:
            for line in path.read_text().splitlines():
                try:
                    record = json.loads(line)
                except ValueError:
                    continue
                if isinstance(record, dict):
                    records.append(record)
        merged = merge_timings(previous, records)
        Path(args.out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out).write_text(json.dumps(merged, indent=1, sort_keys=True) + "\n")
        print(f"merged {len(records)} records: " + ", ".join(f"{k} {len(v)}" for k, v in merged.items()))
        return False
    if args.command != "plan":
        raw_plan = os.environ.get("CI_PLAN", "")
        if not raw_plan.strip():
            # Plan cancelled/skipped leaves an empty output; do not crash the
            # gates or claim a green floor.
            write_outputs({"complete": False})
            print("::notice::No plan output (cancelled or skipped); incomplete")
            return True
        plan = json.loads(raw_plan)
        failures, complete = check_results(
            plan,
            json.loads(os.environ["CI_NEEDS"]),
            compact=args.command == "compact-gate",
        )
        write_outputs({"complete": complete})
        for failure in failures:
            print(f"::error::{failure}")
        return bool(failures)
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    event_name = os.environ["GITHUB_EVENT_NAME"]
    pr = event.get("pull_request", {})
    baseline = os.environ.get("CI_SPINEL_BASELINE", "")
    if baseline and not SHA.fullmatch(baseline):
        raise ValueError("invalid Spinel baseline")
    coverage = parse_coverage_labels(
        # Not ci:spinel alone: a PR labeled ci:gems must not meet a failure the roll never ran.
        {label["name"] for label in pr.get("labels", [])} | ({CI_GEMS} if baseline else set()),
        env_full=os.environ.get("CI_FULL") == "true",
    )
    marker = full_marker_commit(event, event_name, os.environ.get("GITHUB_REF"))
    full = coverage.full or marker is not None
    focus_extras = coverage.focus_extras
    focus_jruby = coverage.focus_jruby
    focus_spinel = coverage.focus_spinel
    focus_compare = coverage.focus_compare
    any_focus = bool(focus_extras or focus_jruby or focus_spinel or focus_compare)
    # Advisory full Spinel suite for unknown changed inputs only (not every
    # main push). Ordinary main/PR runs use path ownership; Full / ci:full /
    # [ci full] still select the broad suite. PR `ci:spinel` is focus_plan.
    spinel_lane = False
    reason = None
    try:
        # project_scope only narrows path selection; full / focus / spinel
        # short-circuit before that, so skip the expensive project.rs body
        # scan there.
        paths, project_scope = changed_inputs(
            event,
            event_name,
            os.environ["GITHUB_SHA"],
            need_project_scope=not full and not any_focus and not spinel_lane,
        )
    except (KeyError, ValueError, UnicodeError, subprocess.CalledProcessError) as e:
        paths, project_scope = [], None
        if full:
            reason = f"Unknown changed inputs: {e}; running full validation"
        elif any_focus:
            reason = (
                f"Unknown changed inputs: {e}; "
                "focus labels keep BASE+selected lanes"
            )
        else:
            spinel_lane = True
            reason = (
                f"Unknown changed inputs: {e}; "
                "Ruby+Spinel only (extra-language SDKs not selected)"
            )
    publish = os.environ.get("CI_PUBLISH") == "true"
    if publish and not publication_caller_allowed(
        os.environ["GITHUB_REPOSITORY"],
        os.environ["GITHUB_REF"],
        event_name,
    ):
        raise ValueError("publication is only allowed by canonical main's full caller")
    plan = select(
        paths,
        full=full,
        spinel_lane=spinel_lane,
        focus_extras=focus_extras,
        focus_jruby=focus_jruby,
        focus_spinel=focus_spinel,
        focus_compare=focus_compare,
        publish=publish,
        project_scope=project_scope,
        pull_request=event_name == "pull_request",
    )
    if reason:
        plan["reasons"].append(reason)
    if marker is not None and not coverage.full:
        plan["reasons"].append(f"{CI_FULL_MARKER} in commit {marker[:12]}".rstrip())
    apply_gem_suites(plan, full or plan.get("full", False) or coverage.gems)
    if baseline:
        roll_plan(plan)
    timings = spinel_timings_from_env()
    plan["spinel_framework_shards"] = spinel_framework_shards(plan["spinel_tests"] or [], timings=timings)
    if not any(timings.values()):
        plan["reasons"].append("No recorded Spinel test seconds: shards balanced by the static tables")
    spinel = os.environ.get("CI_SPINEL_REVISION", "")
    if plan["spinel"] and not spinel:
        spinel = pinned_spinel()
    if spinel and not SHA.fullmatch(spinel):
        raise ValueError("invalid Spinel revision")
    if baseline:
        plan["reasons"].append(f"Spinel roll: {spinel[:12]} against the pinned {baseline[:12]}")
    write_outputs(
        {
            "plan": plan,
            "jobs": plan["jobs"],
            "extra-compare": plan["extra_compare"],
            "compare": plan["compare"],
            "strict-compile": plan.get("strict_compile", []),
            "spinel-tests": plan["spinel_tests"],
            "spinel-gems": plan["spinel_gems"],
            "spinel-framework-shards": plan["spinel_framework_shards"],
            # Not the two wall kinds alone: each toolchain shard plans from this, on its CPU seconds where recorded.
            "spinel-timings": {
                kind: timings.get(kind, {}) for kind in SPINEL_TIMING_STORED if kind in SPINEL_TIMING_KINDS or timings.get(kind)
            },
            "smoke": plan["smoke"],
            "smoke-extra": plan["smoke_extra"],
            "extras-advisory": plan["extras_advisory"],
            "spinel-advisory": plan["spinel_advisory"],
            "archives": ",".join(plan["archives"]),
            "wasm": plan["wasm"],
            "site": plan["site"],
            "publish": plan["publish"],
            "spinel-revision": spinel,
        }
    )
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        Path(summary).write_text(
            "## Selected CI coverage\n\n```json\n"
            + json.dumps(plan, indent=2)
            + "\n```\n"
        )
    return False


if __name__ == "__main__":
    raise SystemExit(main())
