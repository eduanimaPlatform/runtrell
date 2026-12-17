# Requirements trace

Baseline: Runtrell `v0.13.0-rc.17` (`baf49c9`).

The [requirements catalog](../requirements/catalog.json) and
[execution-service contract](execution-service.md#acceptance-tests) define the
acceptance criteria. The tables include baseline source evidence and follow-up
acceptance results on the rc.17 development branch.

- **done** — A named test, CI check or commit covers the requirement at its stated boundary.
- **open** — A specific acceptance test, combined scenario or result is missing.
- **environment-bound** — Acceptance requires privileged Linux, macOS, a live provider or a target deployment.

Entries that record a passing run identify the tested environment.
Consumer-side rows require evidence from the
adopting system. The release also requires a complete result set for the 31
agent evaluations, including failure classifications and zero inconclusive or
incomplete evaluations. That result set is open and sits outside the catalog,
execution-service and protocol row counts.

Regenerate with `cargo run -p xtask -- trace`.

## Done

| ID | Scope | Status | rc.17 evidence or remaining acceptance |
| --- | --- | --- | --- |
| A01 | core | done | CI locked workspace build, test and public examples `support_decision` and `alternate_host`. |
| A02 | core | done | [`u01_structured_judgment_no_workspace_or_runner_and_insufficient_is_non_success`](../../crates/runtrell-testkit/tests/runtime.rs) and [`standard_file_tools_use_dispatch_no_vm_and_current_policy`](../../crates/runtrell-testkit/tests/data_tools.rs). |
| A04 | core | done | [`hard_resource_requirements_are_rejected_before_acquisition`](../../crates/runtrell/tests/execution.rs). |
| A05 | core | done | [`sustained_asymmetric_queue_enforces_both_limits_and_expires_waiters`](../../crates/runtrell-testkit/tests/acceptance_load.rs) exercises sustained refill and queue expiry. [`mixed_service_load_preserves_fifo_child_progress_and_capacity_bounds`](../../crates/runtrell-postgres/tests/acceptance_load.rs) exercises principal and global active limits. Additional evidence: [`queue_backpressure_timeout_round_robin_and_priority_are_bounded`](../../crates/runtrell-testkit/tests/runtime.rs). |
| A06 | core | done | [`all_paid_paths_use_dispatch_and_cannot_reset_parent_budget_or_deadline`](../../crates/runtrell-testkit/tests/runtime.rs) and [`child_join_yields_single_run_permit_and_resumes_parent_with_shared_paid_budget`](../../crates/runtrell-testkit/tests/runtime.rs). |
| A08 | optional | done | [`a08_cancel_during_acquisition_and_late_environment_is_never_started`](../../crates/runtrell-testkit/tests/execution.rs) and [`a08_environment_created_after_cancellation_is_discovered_and_destroyed`](../../crates/runtrell-testkit/tests/execution.rs). |
| A09 | core | done | [`u03_lost_tool_reply_recovers_original_operation_without_resend`](../../crates/runtrell-testkit/tests/runtime.rs) and [`outcome_matrix_postgres`](../../crates/runtrell-providers/tests/support/outcomes.rs). Consumer effect ownership is tracked in U03 and U04. |
| A10 | core | done | [`takeover_rejects_stale_result_and_recycled_execution_observation`](../../crates/runtrell-testkit/tests/acceptance_load_execution.rs) covers stale writes and a recycled execution reference at post-destruction lookup. [`rejects_late_release_from_a_different_runtime_version`](../../crates/runtrell-testkit/tests/acceptance_load_execution.rs) rejects a late response with the same Run and operation ID before release or cost settlement. Additional evidence: [`stale_result_and_checkpoint_are_fenced_after_lease_renew_and_handoff`](../../crates/runtrell-testkit/tests/fences.rs). |
| A11 | core | done | [`truncated_http_body_after_compaction_holds_usage_without_dispatching_a_write`](../../crates/runtrell-providers/tests/http.rs) and [`automatic_context_compaction_resumes_from_committed_summary`](../../crates/runtrell-testkit/tests/driver_loop.rs). |
| A12 | core | done | [`validation_rejects_old_evidence_and_forged_receipt`](../../crates/runtrell/tests/data.rs). |
| A16 | core | done | [`changed_runtime_is_rejected_and_its_unused_environment_is_reclaimable`](../../crates/runtrell/tests/execution.rs), the `alternate_host` example and the [backend contract suite](../../crates/runtrell/tests/backend_contract.rs). |
| A17 | optional | done | [`killed_owner_is_replaced_in_another_container`](../../crates/runtrell-postgres/tests/service_oci.rs) interrupts a staged save and checks the committed Workspace and Artifact after replacement. |
| A18 | core | done | [`cancellation_enforces_stop_deadline_while_execution_output_save_is_blocked`](../../crates/runtrell-testkit/tests/acceptance_load_save.rs) races a blocked Artifact save against another Sandbox stop in the same Run. It checks the stop deadline, retained reservations and disk, admission closure, and late settlement. Additional evidence: [`a18_reclaimed_resources_and_unknown_cost_have_distinct_run_states`](../../crates/runtrell-testkit/tests/execution.rs). |
| A19 | core | done | [`compaction_cas_keeps_new_history_and_provenance`](../../crates/runtrell/tests/data.rs) and [`cancelled_unsent_compaction_releases_reservations_after_reopen`](../../crates/runtrell-postgres/tests/storage_contracts.rs). |
| A20 | core | done | [`truncated_http_body_after_compaction_holds_usage_without_dispatching_a_write`](../../crates/runtrell-providers/tests/http.rs) and [`replay_proof_cannot_survive_worker_handoff_without_new_lookup`](../../crates/runtrell-testkit/tests/fences.rs). |
| A21 | core | done | [`local_two_instances_cas_and_namespace_concurrency`](../../crates/runtrell/tests/data.rs) and [`save_conflict_preserves_newer_workspace_and_artifact`](../../crates/runtrell-testkit/tests/standard_tools.rs). |
| A22 | optional | done | [`a22_stale_workspace_copy_and_other_run_are_rejected`](../../crates/runtrell-testkit/tests/execution.rs) and [`save_conflict_preserves_newer_workspace_and_artifact`](../../crates/runtrell-testkit/tests/standard_tools.rs). |
| A23 | core | done | [`sql_failure_at_start_checkpoint_cancel_and_finalize_is_not_success`](../../crates/runtrell-postgres/tests/postgres.rs) and [`atomic_claim_rollback_and_generation_handoff`](../../crates/runtrell-postgres/tests/service_queue.rs). Deployed publication is tracked in ES-06. |
| A24 | core | done | [`admitted_run_is_executed_and_visible_over_both_transports`](../../crates/runtrell-service/tests/conformance.rs) pauses SSE consumption through a real worker publication, reconnects and replays the completion. Additional evidence: [`durable_dual_transport_conformance`](../../crates/runtrell-service/tests/conformance.rs). |
| A25 | optional | done | [`u07_triggers_new_runs_input_order_and_session_cas`](../../crates/runtrell-testkit/tests/runtime.rs) and [`session_order_waits_before_any_business_io`](../../crates/runtrell-testkit/tests/fences.rs). |
| A28 | core | done | [`pending_credential_refresh_is_dropped_at_the_send_deadline`](../../crates/runtrell-providers/tests/support/openai_images.rs) verifies that a pending credential refresh is dropped without sending or retaining its reservation. [`unattended_interaction_refusals`](../../crates/runtrell-testkit/src/acceptance_boundary_unattended.rs) covers MCP input and interactive setup refusal. |
| ARC-01 | core | done | The `alternate_host` example composes the public contracts. [`external_workspace_and_derived_bodies_round_trip_through_postgres_metadata`](../../crates/runtrell-postgres/tests/external_body.rs) covers independent body storage. |
| ARC-02 | core | done | The `alternate_host` and `support_decision` public library examples run in CI. |
| ARC-03 | core | done | The `alternate_host` example supplies host components. [`standard_file_tools_use_dispatch_no_vm_and_current_policy`](../../crates/runtrell-testkit/tests/data_tools.rs) covers dispatch through the common runtime. |
| ARC-04 | core | done | CI locked workspace build, tests and public examples use public sources and local fixtures. |
| ARC-05 | core | done | The `alternate_host` example uses public types. [`opaque_model_continuation_survives_response_run_and_restore`](../../crates/runtrell-protocol/tests/host_contract.rs) covers provider-state opacity. |
| ARC-06 | core | done | [`business_key_is_independent_of_service_receipts_and_embedded_admission`](../../crates/runtrell-service/tests/conformance.rs) and [`external_workspace_and_derived_bodies_round_trip_through_postgres_metadata`](../../crates/runtrell-postgres/tests/external_body.rs) and the [backend contract suite](../../crates/runtrell/tests/backend_contract.rs). Deployment handoff and wake are tracked in ES-02 and ES-10. |
| ARC-07 | core | done | [`hard_resource_requirements_are_rejected_before_acquisition`](../../crates/runtrell/tests/execution.rs) and [`changed_runtime_is_rejected_and_its_unused_environment_is_reclaimable`](../../crates/runtrell/tests/execution.rs). |
| DATA-01 | core | done | [`u05_context_budget_permission_and_tenant_are_separate`](../../crates/runtrell-testkit/tests/runtime.rs) and [`local_two_instances_cas_and_namespace_concurrency`](../../crates/runtrell/tests/data.rs). |
| DATA-02 | core | done | [`standard_file_tools_use_dispatch_no_vm_and_current_policy`](../../crates/runtrell-testkit/tests/data_tools.rs) and [`external_workspace_body_is_verified_and_not_serialized`](../../crates/runtrell/tests/external_workspace.rs). |
| DATA-03 | core | done | [`successful_finalization_is_staged_fenced_and_validated`](../../crates/runtrell-postgres/tests/transaction.rs) and [`sql_failure_at_start_checkpoint_cancel_and_finalize_is_not_success`](../../crates/runtrell-postgres/tests/postgres.rs). |
| DATA-04 | core | done | [`artifact_basis_config_version_and_validator_are_bound`](../../crates/runtrell/tests/data.rs) and [`save_conflict_preserves_newer_workspace_and_artifact`](../../crates/runtrell-testkit/tests/standard_tools.rs). |
| DATA-05 | core | done | [`external_output_is_bounded_stable_and_artifact_is_immutable`](../../crates/runtrell/tests/data.rs), [`pagination_search_limits_and_retention`](../../crates/runtrell/tests/data.rs), and [`pg_document_view_selects_pages_and_attaches_fixed_workspace_and_artifact_versions`](../../crates/runtrell-providers/tests/support/documents.rs). Commit `063b71c` covers external bodies in search. |
| DATA-06 | core | done | [`reopened_store_tracks_independent_class_capacity_expiry_and_deletion`](../../crates/runtrell/tests/isolation_retention.rs) checks all five classes in one namespace through reopen, capacity, expiry and deletion policy. Additional evidence: [`reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace`](../../crates/runtrell/tests/data.rs). |
| DATA-07 | core | done | [`random_artifact_stage_preserves_explicit_write_sharing_contract`](../../crates/runtrell/tests/backend_contract.rs) and [`spawn_child_refences_after_policy_and_requires_current_authorization`](../../crates/runtrell-testkit/tests/runtime.rs). |
| DATA-08 | core | done | [`workspace_copy_is_fixed_and_collected_files_merge_with_same_base`](../../crates/runtrell-testkit/tests/execution.rs), [`a22_stale_workspace_copy_and_other_run_are_rejected`](../../crates/runtrell-testkit/tests/execution.rs), and [`execution_rejects_undeclared_outputs_without_overwriting_workspace`](../../crates/runtrell-testkit/tests/standard_tools.rs). |
| ES-01 | service | done | [`atomic_claim_rollback_and_generation_handoff`](../../crates/runtrell-postgres/tests/service_queue.rs) and [`one_worker_reaches_two_fake_model_calls_before_either_returns`](../../crates/runtrell-postgres/tests/service_queue.rs). |
| ES-03 | service | done | [`durable_dual_transport_conformance`](../../crates/runtrell-service/tests/conformance.rs) and [`business_key_is_independent_of_service_receipts_and_embedded_admission`](../../crates/runtrell-service/tests/conformance.rs). |
| ES-05 | service | done | [`durable_dual_transport_conformance`](../../crates/runtrell-service/tests/conformance.rs) covers full-queue rejection and recovery across HTTP and gRPC. |
| ES-08 | service | done | [`durable_dual_transport_conformance`](../../crates/runtrell-service/tests/conformance.rs) and [`admitted_run_is_executed_and_visible_over_both_transports`](../../crates/runtrell-service/tests/conformance.rs) and [`storage_failure_status_and_retry_hint_follow_error_class`](../../crates/runtrell-service/src/transport.rs). |
| F01 | core | done | The [snapshot inventory](../../docs/adoption/snapshot-files.json), [test map](../../docs/adoption/test-map.md) and CI `xtask hashes` step trace source paths and provenance. |
| F02 | core | done | CI locked workspace build and test resolve the adopted components from workspace paths. |
| F04 | core | done | CI builds and runs the `alternate_host` and `support_decision` examples with public fixtures. |
| F05 | core | done | The `alternate_host` example demonstrates host composition. [`validator_tool_and_output_wrapper_use_common_dispatch`](../../crates/runtrell-testkit/tests/data_tools.rs) covers shared dispatch. |
| FORK-01 | core | done | The [adoption manifest](../../docs/adoption/adoption-manifest.md) and [test map](../../docs/adoption/test-map.md) record the source and fixtures checked through CI `xtask hashes`. |
| FORK-02 | core | done | The upstream independence policy is recorded in [Origin and licenses](../../README.md#origin-and-licenses). CI `xtask hashes` binds verification to the pinned snapshot. |
| FORK-03 | core | done | Commit `063b71c` changes local Workspace and phase contracts. [`incompatible_runtime_startup_preserves_the_queued_run`](../../crates/runtrell-postgres/tests/connect.rs) checks schema compatibility at the local boundary. |
| FORK-04 | core | done | CI locked workspace build and test cover local dependency resolution. See the [workspace manifest](../../Cargo.toml). |
| FORK-05 | core | done | CI pins the toolchain and OCI base separately from workspace packages. The [dependency inventory](../../docs/adoption/dependency-licenses.md) records separate dependencies. |
| FORK-06 | core | done | CI `xtask hashes` checks source headers, pinned paths and license text against the [snapshot inventory](../../docs/adoption/snapshot-files.json). |
| FORK-07 | core | done | CI runs workspace unit, integration and doctests. The [test map](../../docs/adoption/test-map.md) records inherited and adapted coverage. |
| FORK-08 | core | done | Commit `baf49c9` pins the release and [compatibility manifest](../../docs/adoption/consumer-compatibility.json). CI checks package inventory and consumer pins. |
| FORK-09 | core | done | The [upstream independence policy](../../README.md#origin-and-licenses) assigns maintenance to the project. Commit `8e84498` records an independent runtime fix. |
| PAR-01 | core | done | [`one_worker_reaches_two_fake_model_calls_before_either_returns`](../../crates/runtrell-postgres/tests/service_queue.rs) and [`model_tool_compaction_and_recovery_on_small_stack`](../../crates/runtrell-testkit/tests/driver_stack.rs). |
| PAR-02 | core | done | [`model_and_tool_capacity_above_eight_is_enforced`](../../crates/runtrell-postgres/tests/capacity_settings.rs) and [`capacity_wait_is_eligible_only_when_matching_permits_are_free`](../../crates/runtrell-postgres/tests/service_queue.rs). |
| PAR-03 | core | done | [`queue_backpressure_timeout_round_robin_and_priority_are_bounded`](../../crates/runtrell-testkit/tests/runtime.rs) and [`existing_queue_scopes_apply_lower_limits_and_drain_entries`](../../crates/runtrell-postgres/tests/capacity_settings.rs). |
| PAR-04 | core | done | [`unrelated_budget_and_capacity_progress_while_other_rows_are_locked`](../../crates/runtrell-postgres/tests/postgres.rs) and [`concurrent_queue_workers_take_each_entry_once_and_skip_locked_entry`](../../crates/runtrell-postgres/tests/postgres.rs). |
| PAR-05 | core | done | On PostgreSQL 18.6, [`runnable_children_share_a_run_slot_with_other_sources_and_tenants`](../../crates/runtrell-postgres/tests/acceptance_load.rs) saturated the tenant ChildRun permits across eight rounds and rejected an excess root from the busy principal. After the parent yielded, two children and three peer roots from another source in the same tenant and from a second tenant competed for one global Run slot. Both peer lanes progressed with children queued, and a child claimed the slot while the same-tenant peer lane still had work. The children ran in registration order, the parent joined both, and the next round reused the permits. The configured admission limits leave room for a peer root at child saturation. The suite also covers root-only load and child occupancy in root admission. |
| PAR-06 | core | done | [`repeated_overload_http_stops_after_three_attempts_with_all_unknowns_held`](../../crates/runtrell-providers/tests/http.rs), [`retry_after_beyond_total_elapsed_never_sends_again`](../../crates/runtrell-testkit/tests/retry.rs), and [`late_retry_is_bounded_by_original_total_elapsed_deadline`](../../crates/runtrell-testkit/tests/retry.rs). |
| REC-01 | core | done | [`repair_checkpoint_reopens_with_independent_pool_and_runtime`](../../crates/runtrell-postgres/tests/postgres.rs) and [`deadline_retry_worker_move_does_not_reset_original_contract`](../../crates/runtrell-testkit/tests/runtime.rs). |
| REC-02 | core | done | [`killed_owner_is_replaced_in_another_container`](../../crates/runtrell-postgres/tests/service_oci.rs) and [`incompatible_runtime_startup_preserves_the_queued_run`](../../crates/runtrell-postgres/tests/connect.rs). |
| REC-03 | core | done | [`atomic_claim_rollback_and_generation_handoff`](../../crates/runtrell-postgres/tests/service_queue.rs), [`stale_result_and_checkpoint_are_fenced_after_lease_renew_and_handoff`](../../crates/runtrell-testkit/tests/fences.rs), and [`stale_response_is_durable_observation_without_settlement`](../../crates/runtrell-postgres/tests/postgres.rs). |
| REC-04 | core | done | [`u03_lost_tool_reply_recovers_original_operation_without_resend`](../../crates/runtrell-testkit/tests/runtime.rs) and [`outcome_retry_is_fenced_once_and_preserves_both_reservations`](../../crates/runtrell-postgres/tests/suite/retry.rs). |
| REC-07 | core | done | [`storage_retry_class_distinguishes_postgres_failures`](../../crates/runtrell-postgres/tests/storage_observation.rs), [`host_receipt_classifies_repairs_and_keeps_infrastructure_errors_separate`](../../crates/runtrell-testkit/tests/driver_loop.rs), and [`outcome_matrix_postgres`](../../crates/runtrell-providers/tests/support/outcomes.rs). |
| REC-08 | core | done | [`sql_failure_at_start_checkpoint_cancel_and_finalize_is_not_success`](../../crates/runtrell-postgres/tests/postgres.rs), [`atomic_claim_rollback_and_generation_handoff`](../../crates/runtrell-postgres/tests/service_queue.rs), and [`worker_stop_at_body_gate_preserves_the_same_intent`](../../crates/runtrell-testkit/tests/driver_loop.rs). |
| RES-01 | core | done | [`model_and_tool_capacity_above_eight_is_enforced`](../../crates/runtrell-postgres/tests/capacity_settings.rs) and [`default_policy_either_axis_exact_limit_refuses_finalization`](../../crates/runtrell-testkit/tests/runtime.rs). |
| RES-02 | core | done | [`managed_allowance_settles_atomically_across_pools`](../../crates/runtrell-postgres/tests/settlement.rs) and [`completed_sends_release_shared_capacity_before_budget_settlement`](../../crates/runtrell-postgres/tests/settlement.rs). |
| RES-03 | core | done | [`deadline_retry_worker_move_does_not_reset_original_contract`](../../crates/runtrell-testkit/tests/runtime.rs) and [`retryable_failed_unknown_usage_keeps_reservation_then_recovers_original_attempt`](../../crates/runtrell-testkit/tests/retry.rs). |
| RES-05 | core | done | [`selectable_account_policies`](../../crates/runtrell-testkit/tests/budget.rs), [`default_policy_unsafe_next_model_reservation_exhausts_shared_request_account`](../../crates/runtrell-testkit/tests/fences.rs), and [`execution_budget_deadline_and_cancel_prevent_acquisition`](../../crates/runtrell-testkit/tests/standard_tools.rs). |
| RUN-01 | core | done | [`admitted_run_is_executed_and_visible_over_both_transports`](../../crates/runtrell-service/tests/conformance.rs) and [`durable_dual_transport_conformance`](../../crates/runtrell-service/tests/conformance.rs). |
| RUN-02 | core | done | [`repair_can_use_tools_without_reusing_previous_operation_keys`](../../crates/runtrell-testkit/tests/repair.rs) and [`tool_and_final_validation_share_observed_repair_progress`](../../crates/runtrell-providers/tests/support/completion.rs). |
| RUN-03 | core | done | [`u02_search_business_query_then_validated_answer`](../../crates/runtrell-testkit/tests/runtime.rs) and [`u01_structured_judgment_no_workspace_or_runner_and_insufficient_is_non_success`](../../crates/runtrell-testkit/tests/runtime.rs). |
| RUN-04 | core | done | [`host_limits_budget_and_deadline_stop_without_extra_calls`](../../crates/runtrell-testkit/tests/repair.rs), [`partial_stream_failure_keeps_content_and_cannot_be_a_successful_turn`](../../crates/runtrell-protocol/tests/host_contract.rs), and [`child_join_preserves_failed_outcome_instead_of_promoting_admission_to_success`](../../crates/runtrell-testkit/tests/runtime.rs). |
| RUN-06 | core | done | [`truncated_http_body_after_compaction_holds_usage_without_dispatching_a_write`](../../crates/runtrell-providers/tests/http.rs) and [`compaction_preserves_new_read_ranges_and_stops_before_another_stalled_summary`](../../crates/runtrell-providers/tests/support/completion.rs). |
| RUN-07 | core | done | [`json_syntax_candidate_survives_worker_loss_and_revalidation`](../../crates/runtrell-testkit/tests/repair.rs), [`tool_schema_diagnostics_obey_tool_input_correction_limit`](../../crates/runtrell-testkit/tests/driver_loop.rs), and [`truncated_http_body_after_compaction_holds_usage_without_dispatching_a_write`](../../crates/runtrell-providers/tests/http.rs). |
| RUN-08 | optional | done | [`session_order_waits_before_any_business_io`](../../crates/runtrell-testkit/tests/fences.rs) and [`u07_triggers_new_runs_input_order_and_session_cas`](../../crates/runtrell-testkit/tests/runtime.rs). Consumer trigger integration is tracked in U07. |
| SBX-01 | core | done | [`standard_file_tools_use_dispatch_no_vm_and_current_policy`](../../crates/runtrell-testkit/tests/data_tools.rs) and [`execution_budget_deadline_and_cancel_prevent_acquisition`](../../crates/runtrell-testkit/tests/standard_tools.rs). |
| SBX-03 | core | done | [`cancellation_during_acquisition_never_starts_payload`](../../crates/runtrell-testkit/tests/standard_tools.rs), [`lost_acquisition_response_is_found_and_cancelled_without_second_execution`](../../crates/runtrell-testkit/tests/execution.rs), and [`execution_model_call_copies_only_selected_inputs_saves_and_reclaims`](../../crates/runtrell-testkit/tests/standard_tools.rs). |
| SBX-05 | core | done | [`execution_model_call_copies_only_selected_inputs_saves_and_reclaims`](../../crates/runtrell-testkit/tests/standard_tools.rs) and [`killed_owner_is_replaced_in_another_container`](../../crates/runtrell-postgres/tests/service_oci.rs). |
| SBX-06 | core | done | [`isolated_execution_distinguishes_failure_and_uncertainty_without_fallback`](../../crates/runtrell-testkit/tests/acceptance_boundary_execution.rs) compares failure receipts and lookup uncertainty, including original-environment reconciliation without replacement. [`a27_environment_is_private_and_failed_isolation_never_runs_payload`](../../crates/runtrell/tests/execution.rs) checks the real launcher failure path. Additional evidence: [`hard_resource_requirements_are_rejected_before_acquisition`](../../crates/runtrell/tests/execution.rs). |
| SBX-08 | core | done | [`hard_resource_requirements_are_rejected_before_acquisition`](../../crates/runtrell/tests/execution.rs) and [`selected_execution_reports_capability_diagnostics_but_disabled_does_not`](../../crates/runtrell-testkit/tests/standard_tools.rs). |
| SEC-01 | core | done | [`durable_dual_transport_conformance`](../../crates/runtrell-service/tests/conformance.rs) checks unauthorized status, watch, result and cancel across both transports. [`service_scopes_shared_input_body_budget_and_replay_to_the_authenticated_source`](../../crates/runtrell-service/tests/conformance/acceptance_boundary.rs) exercises target checks for bodies, artifacts and paid operations. Additional evidence: [`argument_policy_is_pinned_in_definition_and_enforced_per_call`](../../crates/runtrell-testkit/tests/standard_tools.rs). |
| SEC-05 | core | done | Passed on Linux: [loopback provider echoes](../../crates/runtrell-providers/tests/support/output_redaction.rs) are absent from saved receipts, Artifact bytes and output references, and the owner can read the Artifact. A distinct Run in the same tenant targeting the owner's namespace with `Access::for_actor` receives `PermissionDenied`. [Stream event redaction](../../crates/runtrell-protocol/src/run/streamed/tests.rs) passed. On PostgreSQL 18.6, [storage log canaries](../../crates/runtrell-postgres/tests/storage_observation.rs) verified safe adapter tracing from real errors and filtering of SQLx query and notice fields. Deployment-owned PostgreSQL server logging is outside this evidence. [Managed image rejection](../../crates/runtrell-providers/tests/support/openai_images.rs) covers prompt, diagnostic, access and expiry behavior. |
| SEC-07 | core | done | [`resumed_run_cannot_replay_cached_input_or_reconcile_with_revoked_credential`](../../crates/runtrell-testkit/tests/acceptance_boundary_resume.rs) combines revoked data access and credential authorization with settled replay and held reservations after Run takeover. Additional evidence: [`revoked_input_blocks_replay_of_settled_repair_failure`](../../crates/runtrell-testkit/tests/data_tools.rs). |
| TOOL-01 | core | done | [`selected_catalog_is_filtered_by_run_policy`](../../crates/runtrell-testkit/tests/standard_tools.rs) and the `alternate_host` example. |
| TOOL-02 | core | done | [`argument_policy_is_pinned_in_definition_and_enforced_per_call`](../../crates/runtrell-testkit/tests/standard_tools.rs), [`invalid_tool_input_returns_schema_pointers_without_invocation`](../../crates/runtrell-testkit/tests/repair.rs), and [`attempt_identity_retry_fencing_and_constraints`](../../crates/runtrell-postgres/tests/storage_contracts.rs). |
| TOOL-03 | core | done | [`attempt_identity_retry_fencing_and_constraints`](../../crates/runtrell-postgres/tests/storage_contracts.rs), [`u03_lost_tool_reply_recovers_original_operation_without_resend`](../../crates/runtrell-testkit/tests/runtime.rs), and [`tool_failures_preserve_stop_and_reconciliation_boundaries`](../../crates/runtrell-postgres/tests/postgres.rs). |
| TOOL-04 | core | done | [`loopback_host_tool_confirms_stop_before_collecting_and_settling_once`](../../crates/runtrell-providers/tests/http.rs) drives another Run while the replacement is polling the original job. Additional evidence: [`bounded_tool_timeout_keeps_unknown_cost_and_records_separate_stop`](../../crates/runtrell-testkit/tests/runtime.rs). |
| TOOL-05 | core | done | [`standard_file_tools_use_dispatch_no_vm_and_current_policy`](../../crates/runtrell-testkit/tests/data_tools.rs), [`all_paid_paths_use_dispatch_and_cannot_reset_parent_budget_or_deadline`](../../crates/runtrell-testkit/tests/runtime.rs), and [`mcp_tool_is_never_sent_without_an_approval_route`](../../crates/runtrell-testkit/tests/standard_protocols.rs). |
| TOOL-06 | core | done | The `alternate_host` example covers Rust extension registration. [`official_mcp_peer_dispatches_one_approved_stdio_call`](../../crates/runtrell-testkit/tests/standard_protocols.rs) and [`loopback_host_tool_confirms_stop_before_collecting_and_settling_once`](../../crates/runtrell-providers/tests/http.rs) cover adapters. |
| TOOL-07 | core | done | [`selected_catalog_is_filtered_by_run_policy`](../../crates/runtrell-testkit/tests/standard_tools.rs) and [`mcp_list_change_invalidates_existing_catalog_binding`](../../crates/runtrell-testkit/tests/standard_protocols.rs). |
| TOOL-08 | core | done | [`undeclared_tools_run_in_order_and_competing_workspace_write_loses_cas`](../../crates/runtrell-testkit/tests/acceptance_load.rs) checks ordering of undeclared custom tools and conflicting Workspace writes. Additional evidence: [`save_conflict_preserves_newer_workspace_and_artifact`](../../crates/runtrell-testkit/tests/standard_tools.rs). |
| VAL-01 | core | done | [`validator_tool_and_output_wrapper_use_common_dispatch`](../../crates/runtrell-testkit/tests/data_tools.rs) and [`diagnostic_locations_and_workspace_validator_cannot_self_certify`](../../crates/runtrell/tests/data.rs). |
| VAL-02 | core | done | [`diagnostic_locations_and_workspace_validator_cannot_self_certify`](../../crates/runtrell/tests/data.rs) and [`invalid_tool_input_returns_schema_pointers_without_invocation`](../../crates/runtrell-testkit/tests/repair.rs). |
| VAL-03 | core | done | [`machine_schema_and_host_rubric_review_bind_the_same_candidate`](../../crates/runtrell-testkit/tests/acceptance_boundary_validation.rs) combines schema and host rubric review and verifies that only the reviewed candidate can be finalized. |
| VAL-04 | core | done | [`artifact_basis_config_version_and_validator_are_bound`](../../crates/runtrell/tests/data.rs) and [`validation_rejects_old_evidence_and_forged_receipt`](../../crates/runtrell/tests/data.rs). |
| VAL-05 | core | done | [`diagnostic_locations_and_workspace_validator_cannot_self_certify`](../../crates/runtrell/tests/data.rs) and [`same_validator_finalizer_contract_for_artifact_and_structured_judgment`](../../crates/runtrell-testkit/tests/data_tools.rs). |
| VAL-06 | core | done | [`json_syntax_host_limits_stop_without_extra_calls`](../../crates/runtrell-testkit/tests/repair.rs) and [`candidate_and_diagnostics_survive_worker_loss_and_revalidation`](../../crates/runtrell-testkit/tests/repair.rs). |

## Environment-bound

| ID | Scope | Status | rc.17 evidence or remaining acceptance |
| --- | --- | --- | --- |
| A03 | optional | environment-bound | Privileged Linux Python suite must confirm reservation, selected script execution, saved output and reclamation. [`linux_python_workspace_output_is_saved_before_cleanup`](../../crates/runtrell/tests/linux_execution.rs). |
| A07 | optional | environment-bound | Privileged Linux must validate runtime limits, descendants, output and independent reclamation under concurrent load. [`linux_concurrent_runs_reclaim_independently`](../../crates/runtrell/tests/linux_execution.rs). |
| A13 | core | environment-bound | Privileged Linux and macOS must confirm filesystem and process boundaries. Target deployment must exercise network policy and credential isolation alongside cross-Run authorization. |
| A14 | optional | environment-bound | Privileged Linux acquisition crash suite and [`linux_backend_process_crash`](../../crates/runtrell/tests/linux_execution.rs) must confirm repeatable reclamation after interruption. |
| A27 | optional | environment-bound | Target deployment must show that reused execution environments share only authorized read-only resources and carry no private state or credentials between Runs. |
| ES-02 | service | environment-bound | Target deployment must verify shutdown grace, no new claim after stop and prompt handoff or recovery after lease expiry. [`one_worker_advances_two_runs_and_drains_without_claiming_a_third`](../../crates/runtrell-postgres/tests/service_queue.rs) and [`killed_owner_is_replaced_in_another_container`](../../crates/runtrell-postgres/tests/service_oci.rs). |
| ES-10 | service | environment-bound | Target deployment must demonstrate zero-to-active wake, dropped and duplicate wake, interrupted storage, rescan without duplicate work, and measured scale-out. [`periodic_rescan_recovers_a_missing_capacity_notification`](../../crates/runtrell-postgres/tests/service_queue.rs) and [`two_workers_finish_the_same_batch_faster_when_run_slots_limit`](../../crates/runtrell-postgres/tests/service_queue.rs) cover fixture paths. |
| F03 | core | environment-bound | Target deployment must exercise schema 11 startup, incompatible Runtime rejection and old Run disposition during rollout. [`incompatible_runtime_startup_preserves_the_queued_run`](../../crates/runtrell-postgres/tests/connect.rs). |
| OPS-01 | core | environment-bound | Need deployed telemetry showing one correlation chain through Run, model, tool, attempt, external job, execution, Artifact and usage. |
| OPS-02 | core | environment-bound | Need deployment telemetry for queueing, utilization, retry, terminal reason and outstanding cleanup. The ES-10 scenario supplies the workload. |
| OPS-03 | core | environment-bound | Need deployment evidence of bounded telemetry volume under load and enforcement of viewing and retention policy. |
| OPS-04 | core | environment-bound | Need deployed Run records tying together SDK, tool, profile, model, execution runtime, validator and schema versions. [`frozen_request_is_bound_to_runtime_snapshot_and_offline_policy`](../../crates/runtrell/tests/python.rs) covers the request pin. |
| OPS-06 | core | environment-bound | Need target rollout and drain evidence, including reasoned closure or compatible resumption of old Runs. [`one_worker_advances_two_runs_and_drains_without_claiming_a_third`](../../crates/runtrell-postgres/tests/service_queue.rs). |
| OPS-07 | core | environment-bound | CI defines recovery and isolation fixtures. Need rc.17 privileged Linux and macOS results and deployment fault-injection evidence for update compatibility. |
| OPS-08 | core | environment-bound | Need a deployed image and artifact inventory tied to source, toolchain, dependency versions and licenses, plus rebuild and rollout evidence. |
| REC-05 | core | environment-bound | Privileged Linux must confirm descendant stop and reclamation. [`child_cancel_keeps_unknown_paid_work_and_lifetime_slot_until_recovered`](../../crates/runtrell-testkit/tests/runtime.rs) covers child accounting. Live provider stop and settlement need acceptance where supported. |
| REC-06 | core | environment-bound | Privileged Linux must pass the `linux-acquisition` crash suite and [`linux_cancel_descendants_and_recover_without_registry`](../../crates/runtrell/tests/linux_execution.rs). |
| RES-04 | core | environment-bound | Privileged Linux must verify actual limit enforcement with [`linux_limits_and_boundaries`](../../crates/runtrell/tests/linux_execution.rs). macOS must run the Seatbelt boundary suite for its advertised limits. |
| RUN-05 | core | environment-bound | Live providers must confirm supported capability, usage, limits and failure semantics. [`managed_background_resumes_on_an_independent_postgres_pool`](../../crates/runtrell-providers/tests/http.rs) is loopback evidence. Generic attachments use the synchronous route. |
| SBX-02 | optional | environment-bound | Privileged Linux and macOS must confirm supported isolation boundaries with the required CI suites. |
| SBX-04 | optional | environment-bound | Privileged Linux Python must confirm selected inputs, runtime pin, saved output and network policy. [`python_tool_uses_selected_script_and_pinned_runtime_only_when_configured`](../../crates/runtrell-testkit/tests/standard_tools.rs) covers selection. |
| SBX-07 | optional | environment-bound | Privileged Linux must confirm descendant stop and independent recovery. macOS must confirm Seatbelt boundaries and save/reclaim for its supported profile. Reconciliation must retain unsettled expenses. |
| SEC-03 | core | environment-bound | Target deployment must demonstrate scoped credential injection and exclusion of privileged credentials from arbitrary code execution. |
| SEC-04 | core | environment-bound | Privileged Linux and macOS must confirm filesystem boundaries. Target deployment must validate permitted network egress and control-plane isolation. |
| SEC-06 | core | environment-bound | Target execution backends must verify that untrusted code stays outside the runtime process. Privileged Linux and macOS supply isolation evidence for supported profiles. |
| U08 | optional | environment-bound | Privileged Linux must exercise the pinned optional scenario end to end, including lazy acquisition, boundary enforcement, forced cleanup and unresolved-cost retention. |

## Open

| ID | Scope | Status | rc.17 evidence or remaining acceptance |
| --- | --- | --- | --- |
| A26 | core | open | [`changed_sandbox_binding_cannot_replace_a_revoked_retained_process`](../../crates/runtrell-testkit/tests/acceptance_boundary_execution.rs) checks binding and retained-process revocation after ownership changes. [`revocation_during_acquire_stops_the_bound_environment`](../../crates/runtrell-testkit/tests/acceptance_boundary_execution.rs) and the [registered execution tests](../../crates/runtrell-testkit/tests/acceptance_execution_revocation.rs) cover revocation during acquire and after takeover. Remaining: observe physical stop and resource reclamation of the bound execution after grant revocation during acquisition and after takeover on each advertised target backend. The Linux profile requires privileged namespace and cgroup administration. Additional evidence: [`catalog_change_cannot_route_saved_call_to_different_account`](../../crates/runtrell-testkit/tests/fences.rs), [`lookup_then_revocation_prevents_resend_and_cached_results_require_policy`](../../crates/runtrell-testkit/tests/fences.rs). |
| ES-04 | service | open | [`mixed_service_load_preserves_fifo_child_progress_and_capacity_bounds`](../../crates/runtrell-postgres/tests/acceptance_load.rs) exercises sustained FIFO, principal and cross-kind provider quotas, child progress, pool connections and preparation byte reservations. The local PostgreSQL 18.6 case passed. Remaining: run the mixed-load trial on the target deployment with two independent pools and record eligible wait, RSS, CPU, pool use and renewal responsiveness against its predeclared bounds. Additional evidence: [`rotation_skips_saturated_lanes_and_preserves_equal_priority_fifo`](../../crates/runtrell-postgres/tests/service_queue.rs), [`child_progresses_when_parent_yields_the_only_run_slot`](../../crates/runtrell-postgres/tests/service_queue.rs). |
| ES-06 | service | open | [`lost_owner_receipt_is_recovered_from_another_container`](../../crates/runtrell-postgres/tests/service_oci/receipt.rs) covers stale writes and finalization, shared body restore, lost receipt, single publication and settlement. Both OCI process-loss cases passed on Linux with PostgreSQL 18.6. Remaining: repeat the lost-reply trial in the target deployment with a distinct replacement worker, shared storage and the target publication and settlement journals. Additional evidence: [`killed_owner_is_replaced_in_another_container`](../../crates/runtrell-postgres/tests/service_oci.rs), [`stale_result_and_checkpoint_are_fenced_after_lease_renew_and_handoff`](../../crates/runtrell-testkit/tests/fences.rs). |
| ES-07 | service | open | [`racing_takeover_dispatch_and_finalization_preserves_cancelled_job_settlement`](../../crates/runtrell-postgres/tests/acceptance_load.rs) combines the durable race, repeated cancellation, stop and collection. The local PostgreSQL 18.6 case passed. Remaining: race cancellation with dispatch and finalization on the deployed execution backend and record physical stop, collection and one settlement after takeover. Additional evidence: [`cancellation_racing_dispatch_preserves_the_operation_for_settlement`](../../crates/runtrell-postgres/tests/service_queue.rs), [`loopback_host_tool_confirms_stop_before_collecting_and_settling_once`](../../crates/runtrell-providers/tests/http.rs). |
| ES-09 | service | open | [`service_scopes_shared_input_body_budget_and_replay_to_the_authenticated_source`](../../crates/runtrell-service/tests/conformance/acceptance_boundary.rs) composes authenticated actors and sources with shared inputs, scoped bodies and artifacts, accounts, credential authorization and replay revocation. The local PostgreSQL 18.6 case passed. Remaining: run the arbitrary-code fixture in the deployed isolation profile and verify denied access to restricted inputs, other Runs, credentials and the control plane. |
| RES-06 | core | open | [`sandbox_capacity_is_held_during_acquisition_and_unconfirmed_cleanup`](../../crates/runtrell-testkit/tests/acceptance_load_execution.rs) passed on Linux with simultaneous acquisition and unconfirmed cleanup filling both permits. Cancellation reclaimed one permit and a contender ran while the other permit remained held. Remaining: measure management headroom under physical saturation on a target host and include idle prewarmed environments if the host supplies a pool. [`a18_reclaimed_resources_and_unknown_cost_have_distinct_run_states`](../../crates/runtrell-testkit/tests/execution.rs) covers separate release conditions. |
| RES-07 | core | open | [`openai_paid_routes_inventory_matches_reservations_and_wire_sends`](../../crates/runtrell-providers/tests/support/openai_images.rs) inventories completion, compaction, image and reviewer attempts on one budget, matching provider sends to dispatch records. [Gemini and OpenRouter reviewer cases](../../crates/runtrell-providers/tests/http.rs) passed on Linux, matching one priced reservation and settlement to one loopback send per Run with a review prompt. Remaining: verify the automatically launched reviewer path for Gemini and OpenRouter, complete the per-route inventory across managed compaction and media and verify live provider billing for any retries performed upstream. Loopback send counts cover adapter traffic. [`compaction_is_charged_and_preserves_contract`](../../crates/runtrell-testkit/tests/data_tools.rs) and [`all_paid_paths_use_dispatch_and_cannot_reset_parent_budget_or_deadline`](../../crates/runtrell-testkit/tests/runtime.rs) cover runtime-controlled paths. |
| SEC-02 | core | open | [`linux_execution_tool_saves_and_reclaims`](../../crates/runtrell/tests/linux_execution.rs) and [`macos_execution_tool_saves_and_reclaims`](../../crates/runtrell/tests/execution.rs) run [`exercise`](../../crates/runtrell/tests/support/execution_tool.rs) to check generated files and tool arguments cannot alter control or budget state. Remaining: execute the required Linux isolation cases with the CI namespace, tmpfs and writable delegated cgroup v2 setup, and execute the Seatbelt cases on macOS. Additional evidence: [`diagnostic_locations_and_workspace_validator_cannot_self_certify`](../../crates/runtrell/tests/data.rs). |

## Consumer-side

| ID | Scope | Status | rc.17 evidence or remaining acceptance |
| --- | --- | --- | --- |
| A15 | host | environment-bound | Consumer deployment must record a pinned rebuild, schema initialization, treatment of old Runs and drain. [`incompatible_runtime_startup_preserves_the_queued_run`](../../crates/runtrell-postgres/tests/connect.rs) covers startup rejection. |
| F06 | host | open | Need each consumer's pin-check result, locked build and application compatibility suite. `test_manifest_matches_workspace_release` validates the manifest. |
| FORK-10 | host | open | Need a consumer dependency and source inventory showing that public extension contracts replaced duplicate runtime code. The pin checker covers dependency resolution. |
| OPS-05 | host | environment-bound | Need deployment rollout inventory matching each consumer's running artifact with the checked source pin and package set. |
| U01 | host | open | Need consumer acceptance for structured judgment, stale evidence and publication without execution startup. [`u01_structured_judgment_no_workspace_or_runner_and_insufficient_is_non_success`](../../crates/runtrell-testkit/tests/runtime.rs). |
| U02 | host | open | Need consumer acceptance for authorized search and lookup, verified citations, saving and deduplicated delivery. [`u02_search_business_query_then_validated_answer`](../../crates/runtrell-testkit/tests/runtime.rs). |
| U03 | host | open | Need consumer proof that an applied business effect with a lost reply reconciles by its original ID and records authoritative acknowledgment. [`u03_lost_tool_reply_recovers_original_operation_without_resend`](../../crates/runtrell-testkit/tests/runtime.rs). |
| U04 | host | open | Need consumer proof of one effect across duplicate events, different Runs and replacement workers, including rejection of a changed payload under the same business key. |
| U05 | host | open | Need consumer isolation evidence covering private data, shared account policy and revoked access between successive Runs. [`u05_context_budget_permission_and_tenant_are_separate`](../../crates/runtrell-testkit/tests/runtime.rs). |
| U06 | host | open | Need consumer evidence that changed source revisions or corrected inputs invalidate the old decision before publication. [`validation_rejects_old_evidence_and_forged_receipt`](../../crates/runtrell/tests/data.rs) covers local receipts. |
| U07 | host | open | Need consumer acceptance across API, event, schedule and appended input, preserving order and terminal history. [`u07_triggers_new_runs_input_order_and_session_cas`](../../crates/runtrell-testkit/tests/runtime.rs). |
| U09 | host | open | Need consumer evidence for account allocation, cumulative limits, pricing and measured versus unknown usage across Runs. [`all_paid_paths_use_dispatch_and_cannot_reset_parent_budget_or_deadline`](../../crates/runtrell-testkit/tests/runtime.rs) covers runtime limits. |


<!-- supplemental-evidence -->

## Execution service acceptance

The service clauses extend the catalog at the admission, worker and deployment
boundaries. The ES rows above report their acceptance status. The
[CI workflow](../../.github/workflows/ci.yml) defines the PostgreSQL workspace
suite and the separate OCI process-loss case.

| Catalog ID | Service acceptance |
| --- | --- |
| RUN-01 | ES-03, ES-08 |
| PAR-01 | ES-01 |
| PAR-03 | ES-01, ES-04, ES-05 |
| PAR-05 | ES-04 |
| SEC-01 | ES-09 |
| REC-03 | ES-01, ES-02, ES-06 |
| REC-05 | ES-07 |
| OPS-02 | ES-04, ES-10 |
| ARC-06 | ES-02, ES-10 |

### Model outcome recovery acceptance

The [HTTP provider suite](../../crates/runtrell-providers/tests/http.rs)
covers loopback response truncation after compaction, background retrieval on
an independent PostgreSQL pool and host-tool stop, collection and settlement.
Live acceptance must verify the supported model and media routes, usage and
pricing, cancellation or polling, and failure classification. See the
[provider contract](providers.md) for route limits.

### Release candidate isolation results

The [CI workflow](../../.github/workflows/ci.yml) and
[required suite inventory](../../crates/xtask/src/isolation.rs) define privileged
Linux default and Python runs, the three Linux acquisition crash cases, and
the two macOS Seatbelt cases. Acceptance requires the tagged runs to execute
and pass every required test. Seatbelt must reject requests for descendant
support before acquisition, consistent with its advertised capability.

## Standard protocol interoperability

The Linux contracts job exercises the initial public protocol surfaces against
pinned upstream SDKs. The catalog IDs identify the parts of each requirement
that these tests exercise. The pinned peers are
[agent-client-protocol 5.6.1 and rmcp 3.12.0](../../crates/runtrell-testkit/Cargo.toml),
[a2a-sdk 1.0.3](../../tools/protocol-interop/a2a/requirements.txt), and
[@vscode/debugadapter-testsupport 1.68.0](../../tools/protocol-interop/dap/vendor/SHA256SUMS).

| Protocol | Requirement | Test | Status | rc.17 evidence or remaining acceptance |
| --- | --- | --- | --- | --- |
| ACP v1 agent | RUN-01, TOOL-05 | [`acp_v1_official_sdk_completes_approved_prompt`](../../crates/runtrell-testkit/tests/standard_protocols.rs) | done | Passed on Linux with agent-client-protocol 5.6.1. The SDK received exactly one permission request for the prompted session, selected `AllowOnce`, and completed the prompt. The operation named by the request recorded `AllowOnce` and one send. |
| MCP 2026-07-28 stdio client | TOOL-02, TOOL-05, TOOL-06 | [`official_mcp_peer_dispatches_one_approved_stdio_call`](../../crates/runtrell-testkit/tests/standard_protocols.rs) | done | Passed on Linux with rmcp 3.12.0. The peer discovered the dated revision and dispatched one approved call over stdio. |
| A2A 1.0 text server | RUN-01, A24, SEC-01 | [`a2a_v1_python_sdk_reads_text_results_over_jsonrpc_and_sse`](../../crates/runtrell-testkit/tests/a2a_sdk.rs) | done | Passed on Linux with a2a-sdk 1.0.3 on Python 3.12.16. The SDK discovered the Agent Card, received the SSE text outcome and retrieved the final task with GetTask. |
| Read-only DAP launch | RUN-01, SEC-02 | [`dap_microsoft_debug_client_read_only_launch`](../../tools/protocol-interop/dap/launch.cjs) | done | Passed on Linux with @vscode/debugadapter-testsupport 1.68.0. The peer verified launch ordering, stop-scoped reads and continuation to termination. |

## Worker preparation memory

The external Workspace and document fixtures exercise verified body reads,
cached ranges and fixed-version document inputs. Image fixtures cover
admission limits and settlement after paid failures.

- [`external_workspace_body_is_verified_and_not_serialized`](../../crates/runtrell/tests/external_workspace.rs)
- [`pg_document_view_selects_pages_and_attaches_fixed_workspace_and_artifact_versions`](../../crates/runtrell-providers/tests/support/documents.rs)
- [`image_count_byte_and_transport_limits_preserve_paid_usage_or_prevent_send`](../../crates/runtrell-providers/tests/support/images.rs)
