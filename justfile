test:
    cargo test --workspace --all-targets --no-fail-fast

# Match CI's persistence-enabled test configuration.
test-persistence:
    cargo nextest run --workspace --tests --examples --features persistence,statistics,compact_str,triomphe,ordermap --no-fail-fast

# Run the imported persistence tests without accumulators, including bulk certification.
test-persistence-core:
    cargo nextest run --lib --test 'salsa_*' --no-default-features --features macros,inventory,persistence,rayon,salsa_unstable --no-fail-fast

test-manual-registration:
    cargo nextest run --workspace --tests --no-fail-fast --no-default-features --features macros

test-docs:
    cargo test --workspace --doc

test-fork: test-persistence test-persistence-core test-manual-registration test-docs

miri:
    cargo +nightly miri test --no-fail-fast

# Exercise memo access, snapshots, replay, spilling, swapping, and removal under Miri.
miri-memos:
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --features persistence --test salsa_exclusive_memos --test salsa_memo_layer --test salsa_forget --test salsa_deferred_deletion --test salsa_eviction -- --test-threads=1
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --features persistence --lib -- detach_one_memo_preserves_other_slots_and_drops_each_value_once owned_replacement validity_tests restoration_tests function::delete::tests function::outputs::tests interned::slot::tests variant_search_tests field_inspection_tests publication_tests slot_lifecycle_tests --skip a_restored_set_is_numbered_as_the_edges_it_has --test-threads=1
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --features persistence --test salsa_variant_lifetimes -- --test-threads=1
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --features persistence --test persistence_restore_errors -- malformed_memo_keys zero_memo_ids --test-threads=1
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --features persistence --test salsa_database_views -- --test-threads=1
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --features persistence --test salsa_accumulator_persistence -- binary_snapshots_preserve_payloads_and_summaries transparent_contributor_links_restore_without_replay unordered_restored_sets_cannot_stand_in_for_ordered_contributor_links --test-threads=1
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --features persistence --test salsa_accumulator_persistence -- historical_snapshot_encoding_preserves_typed_errors_and_call_sites historical_snapshot_decoding_preserves_typed_errors_and_call_sites reused_native_variants_validate_argument_tuples_in_later_revisions native_output_owners_reenter_after_variant_retirement --test-threads=1
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --features persistence --test salsa_accumulator_persistence -- output_guards_keep_identical_identities_separate_between_creators restored_output_owner_variants_reuse_persisted_field_guards live_output_owner_variants_require_unchanged_fields_and_ownership --test-threads=1
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --features persistence --test salsa_spill_write_errors -- --test-threads=1
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --features persistence --test salsa_keyed -- --test-threads=1
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --features persistence --test erasure_miri --test retained --test tracked_fn_orphan_escape_hatch --test tracked_fn_on_tracked_specify -- --test-threads=1
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --features persistence,salsa_unstable --test memory-usage -- --test-threads=1

# Run the persistence benchmarks locally; CodSpeed runs them only on salsa-rs/salsa.
bench-persistence:
    cargo bench --features persistence --bench persistence --bench memo_layers --bench spill --bench accumulator_persistence

shuttle:
    RUSTFLAGS="--cfg shuttle" cargo nextest run --test parallel --target-dir target/shuttle

all: test miri
