# Requirements trace

Baseline: Runtrell `v0.13.0-rc.6` (`ec20c3d`).

Source criteria are in the [requirements catalog](../requirements/catalog.json) and
[execution-service contract](execution-service.md#acceptance-tests). Verified refers
to the named local contract or fixture boundary. Designed includes partial implementation
and lists the remaining acceptance condition. Linux status refers to privileged test
execution on this baseline. Consumer-side requires evidence from the adopting system.

Regenerate with `cargo run -p xtask -- trace`.

## Verified

| ID | Scope | Evidence at rc.6 and remaining acceptance |
|---|---|---|
| A01 | core | `support_decision` and `alternate_host` in [public host examples](../../crates/runtrell-testkit/examples), plus the [runtime integration suite](../../crates/runtrell-testkit/tests/runtime.rs). |
| A04 | core | `hard_resource_requirements_are_rejected_before_acquisition` in [execution](../../crates/runtrell/tests/execution.rs) and [shared execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs). |
| A12 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| A19 | core | `automatic_context_compaction_resumes_from_committed_summary` and `tool_schema_diagnostics_obey_tool_input_correction_limit` in [driver_loop](../../crates/runtrell-testkit/tests/driver_loop.rs). |
| A21 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| A22 | optional | `hard_resource_requirements_are_rejected_before_acquisition` in [execution](../../crates/runtrell/tests/execution.rs) and [shared execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs). |
| ARC-02 | core | `support_decision` and `alternate_host` in [public host examples](../../crates/runtrell-testkit/examples), plus the [runtime integration suite](../../crates/runtrell-testkit/tests/runtime.rs). |
| ARC-03 | core | `support_decision` and `alternate_host` in [public host examples](../../crates/runtrell-testkit/examples), plus the [runtime integration suite](../../crates/runtrell-testkit/tests/runtime.rs). |
| ARC-04 | core | `support_decision` and `alternate_host` in [public host examples](../../crates/runtrell-testkit/examples), plus the [runtime integration suite](../../crates/runtrell-testkit/tests/runtime.rs). |
| ARC-05 | core | `support_decision` and `alternate_host` in [public host examples](../../crates/runtrell-testkit/examples), plus the [runtime integration suite](../../crates/runtrell-testkit/tests/runtime.rs). |
| DATA-01 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| DATA-02 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| DATA-03 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| DATA-04 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| DATA-05 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| DATA-07 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| DATA-08 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| ES-01 | service | `atomic_claim_rollback_and_generation_handoff` and `one_worker_reaches_two_fake_model_calls_before_either_returns` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs). |
| ES-03 | service | `durable_dual_transport_conformance`, `business_key_is_independent_of_service_receipts_and_embedded_admission` and `admitted_run_is_executed_and_visible_over_both_transports` in [conformance](../../crates/runtrell-service/tests/conformance.rs). |
| ES-05 | service | `durable_dual_transport_conformance`, `business_key_is_independent_of_service_receipts_and_embedded_admission` and `admitted_run_is_executed_and_visible_over_both_transports` in [conformance](../../crates/runtrell-service/tests/conformance.rs). |
| ES-08 | service | `durable_dual_transport_conformance`, `business_key_is_independent_of_service_receipts_and_embedded_admission` and `admitted_run_is_executed_and_visible_over_both_transports` in [conformance](../../crates/runtrell-service/tests/conformance.rs). |
| F01 | core | `xtask hashes`, [snapshot provenance](../adoption/snapshot-files.json), and `opaque_model_continuation_survives_response_run_and_restore` in [host_contract](../../crates/runtrell-protocol/tests/host_contract.rs), plus inherited protocol tests and doctests. |
| F02 | core | `xtask hashes`, [snapshot provenance](../adoption/snapshot-files.json), and `opaque_model_continuation_survives_response_run_and_restore` in [host_contract](../../crates/runtrell-protocol/tests/host_contract.rs), plus inherited protocol tests and doctests. |
| F04 | core | `support_decision` and `alternate_host` in [public host examples](../../crates/runtrell-testkit/examples), plus the [runtime integration suite](../../crates/runtrell-testkit/tests/runtime.rs). |
| F05 | core | `support_decision` and `alternate_host` in [public host examples](../../crates/runtrell-testkit/examples), plus the [runtime integration suite](../../crates/runtrell-testkit/tests/runtime.rs). |
| FORK-01 | core | `xtask hashes`, [snapshot provenance](../adoption/snapshot-files.json), and `opaque_model_continuation_survives_response_run_and_restore` in [host_contract](../../crates/runtrell-protocol/tests/host_contract.rs), plus inherited protocol tests and doctests. |
| FORK-02 | core | `xtask hashes`, [snapshot provenance](../adoption/snapshot-files.json), and `opaque_model_continuation_survives_response_run_and_restore` in [host_contract](../../crates/runtrell-protocol/tests/host_contract.rs), plus inherited protocol tests and doctests. |
| FORK-03 | core | `xtask hashes`, [snapshot provenance](../adoption/snapshot-files.json), and `opaque_model_continuation_survives_response_run_and_restore` in [host_contract](../../crates/runtrell-protocol/tests/host_contract.rs), plus inherited protocol tests and doctests. |
| FORK-04 | core | `xtask hashes`, [snapshot provenance](../adoption/snapshot-files.json), and `opaque_model_continuation_survives_response_run_and_restore` in [host_contract](../../crates/runtrell-protocol/tests/host_contract.rs), plus inherited protocol tests and doctests. |
| FORK-05 | core | `xtask hashes`, [snapshot provenance](../adoption/snapshot-files.json), and `opaque_model_continuation_survives_response_run_and_restore` in [host_contract](../../crates/runtrell-protocol/tests/host_contract.rs), plus inherited protocol tests and doctests. |
| FORK-06 | core | `xtask hashes`, [snapshot provenance](../adoption/snapshot-files.json), and `opaque_model_continuation_survives_response_run_and_restore` in [host_contract](../../crates/runtrell-protocol/tests/host_contract.rs), plus inherited protocol tests and doctests. |
| FORK-07 | core | `xtask hashes`, [snapshot provenance](../adoption/snapshot-files.json), and `opaque_model_continuation_survives_response_run_and_restore` in [host_contract](../../crates/runtrell-protocol/tests/host_contract.rs), plus inherited protocol tests and doctests. |
| FORK-08 | core | `xtask hashes`, [snapshot provenance](../adoption/snapshot-files.json), and `opaque_model_continuation_survives_response_run_and_restore` in [host_contract](../../crates/runtrell-protocol/tests/host_contract.rs), plus inherited protocol tests and doctests. |
| FORK-09 | core | `xtask hashes`, [snapshot provenance](../adoption/snapshot-files.json), and `opaque_model_continuation_survives_response_run_and_restore` in [host_contract](../../crates/runtrell-protocol/tests/host_contract.rs), plus inherited protocol tests and doctests. |
| RUN-01 | core | [Runtime and recovery suites](../../crates/runtrell-testkit/tests), including `u03_lost_tool_reply_recovers_original_operation_without_resend`. Service-specific extensions are tracked under ES. |
| RUN-03 | core | [Runtime and recovery suites](../../crates/runtrell-testkit/tests), including `u03_lost_tool_reply_recovers_original_operation_without_resend`. Service-specific extensions are tracked under ES. |
| RUN-04 | core | [Runtime and recovery suites](../../crates/runtrell-testkit/tests), including `u03_lost_tool_reply_recovers_original_operation_without_resend`. Service-specific extensions are tracked under ES. |
| SBX-01 | core | `hard_resource_requirements_are_rejected_before_acquisition` in [execution](../../crates/runtrell/tests/execution.rs) and [shared execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs). |
| SBX-08 | core | `hard_resource_requirements_are_rejected_before_acquisition` in [execution](../../crates/runtrell/tests/execution.rs) and [shared execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs). |
| TOOL-01 | core | [Runtime and recovery suites](../../crates/runtrell-testkit/tests), including `u03_lost_tool_reply_recovers_original_operation_without_resend`. Service-specific extensions are tracked under ES. |
| TOOL-03 | core | [Runtime and recovery suites](../../crates/runtrell-testkit/tests), including `u03_lost_tool_reply_recovers_original_operation_without_resend`. Service-specific extensions are tracked under ES. |
| TOOL-06 | core | [Runtime and recovery suites](../../crates/runtrell-testkit/tests), including `u03_lost_tool_reply_recovers_original_operation_without_resend`. Service-specific extensions are tracked under ES. |
| TOOL-07 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| TOOL-08 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| VAL-01 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| VAL-02 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| VAL-04 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| VAL-05 | core | `local_two_instances_cas_and_namespace_concurrency` and `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [storage tests](../../crates/runtrell/tests), plus `validation_rejects_old_evidence_and_forged_receipt` in [data](../../crates/runtrell/tests/data.rs). |
| VAL-06 | core | `automatic_context_compaction_resumes_from_committed_summary` and `tool_schema_diagnostics_obey_tool_input_correction_limit` in [driver_loop](../../crates/runtrell-testkit/tests/driver_loop.rs). |

## Implemented, Linux execution pending

| ID | Scope | Evidence at rc.6 and remaining acceptance |
|---|---|---|
| REC-05 | core | `linux_cancel_descendants_and_recover_without_registry` in [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and `linux_acquisition_crash_after_cgroup`, `linux_acquisition_crash_after_mount`, `linux_acquisition_crash_before_identity_record` in [linux.rs](../../crates/runtrell/src/execution/linux.rs) passed at rc.2. Privileged execution at rc.6 remains unconfirmed. REC-05 also needs combined stop, collection and settlement. |
| REC-06 | core | `linux_cancel_descendants_and_recover_without_registry` in [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and `linux_acquisition_crash_after_cgroup`, `linux_acquisition_crash_after_mount`, `linux_acquisition_crash_before_identity_record` in [linux.rs](../../crates/runtrell/src/execution/linux.rs) passed at rc.2. Privileged execution at rc.6 remains unconfirmed. REC-05 also needs combined stop, collection and settlement. |
| SBX-07 | optional | `linux_cancel_descendants_and_recover_without_registry` in [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and `linux_acquisition_crash_after_cgroup`, `linux_acquisition_crash_after_mount`, `linux_acquisition_crash_before_identity_record` in [linux.rs](../../crates/runtrell/src/execution/linux.rs) passed at rc.2. Privileged execution at rc.6 remains unconfirmed. REC-05 also needs combined stop, collection and settlement. |

## Designed

| ID | Scope | Evidence at rc.6 and remaining acceptance |
|---|---|---|
| A02 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| A03 | optional | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| A05 | core | `rotation_skips_saturated_lanes_and_preserves_equal_priority_fifo` and `child_progresses_when_parent_yields_the_only_run_slot` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs). Cross-operation quota and pool contracts exist. Sustained mixed load and combined resource measurements remain. |
| A06 | core | [Shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs) and [PostgreSQL capacity tests](../../crates/runtrell-postgres/tests/postgres.rs). Host pricing, quota and cross-operation settlement acceptance remains. |
| A07 | optional | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| A08 | optional | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| A09 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| A10 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| A11 | core | `json_syntax_candidate_survives_worker_loss_and_revalidation` in [repair](../../crates/runtrell-testkit/tests/repair.rs) and `recovered_partial_model_reply_is_charged_once_without_dispatch_or_completion` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs). Actual stream truncation combined with compaction remains. |
| A13 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| A14 | optional | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| A16 | core | [Backend contract suite](../../crates/runtrell/tests/backend_contract.rs) and public `alternate_host` example. Full capability substitution and composed service evidence remain open. |
| A17 | optional | `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [data](../../crates/runtrell/tests/data.rs). Loss during a save, all-class retention and operational revocation remain. |
| A18 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| A20 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| A23 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| A24 | core | `a2a_v1_python_sdk_reads_text_results_over_jsonrpc_and_sse` in [a2a_sdk](../../crates/runtrell-testkit/tests/a2a_sdk.rs) and [runtime tests](../../crates/runtrell-testkit/tests/runtime.rs). The broader late-result and effect boundary remains. |
| A25 | optional | `u07_triggers_new_runs_input_order_and_session_cas` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs). Application trigger and session contention acceptance remains. |
| A26 | core | `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [data](../../crates/runtrell/tests/data.rs). Loss during a save, all-class retention and operational revocation remain. |
| A27 | optional | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| A28 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| ARC-01 | core | [Backend contract suite](../../crates/runtrell/tests/backend_contract.rs) and public `alternate_host` example. Full capability substitution and composed service evidence remain open. |
| ARC-06 | core | `one_worker_advances_two_runs_and_drains_without_claiming_a_third` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs) and `killed_owner_is_replaced_in_another_container` in [service_oci](../../crates/runtrell-postgres/tests/service_oci.rs). At rc.6 OCI restores the checkpoint. Shared workspace and artifact bodies, and deployed shutdown timing, remain. |
| ARC-07 | core | [Backend contract suite](../../crates/runtrell/tests/backend_contract.rs) and public `alternate_host` example. Full capability substitution and composed service evidence remain open. |
| DATA-06 | core | `reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace` in [data](../../crates/runtrell/tests/data.rs). Loss during a save, all-class retention and operational revocation remain. |
| ES-02 | service | `one_worker_advances_two_runs_and_drains_without_claiming_a_third` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs) and `killed_owner_is_replaced_in_another_container` in [service_oci](../../crates/runtrell-postgres/tests/service_oci.rs). At rc.6 OCI restores the checkpoint. Shared workspace and artifact bodies, and deployed shutdown timing, remain. |
| ES-04 | service | `rotation_skips_saturated_lanes_and_preserves_equal_priority_fifo` and `child_progresses_when_parent_yields_the_only_run_slot` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs). Cross-operation quota and pool contracts exist. Sustained mixed load and combined resource measurements remain. |
| ES-06 | service | `killed_owner_is_replaced_in_another_container` in [service_oci](../../crates/runtrell-postgres/tests/service_oci.rs) and [transaction tests](../../crates/runtrell-postgres/tests/transaction.rs). Combined data restoration, external effects, publication and settlement remain. |
| ES-07 | service | `cancellation_racing_claim_closes_new_work` and `cancellation_racing_dispatch_preserves_the_operation_for_settlement` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs). Combined physical stop, collection and settlement remain. |
| ES-09 | service | `durable_dual_transport_conformance` in [conformance](../../crates/runtrell-service/tests/conformance.rs) and [runtime fixtures](../../crates/runtrell-testkit/tests/runtime.rs). Shared data, credentials, cache, retention and revocation need composed host acceptance. |
| ES-10 | service | `two_workers_finish_the_same_batch_faster_when_run_slots_limit` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs) and [service metrics](../../crates/runtrell-postgres/src/service.rs#L311). Deployment zero-to-active wake, lost wake, interrupted storage and scaling remain. |
| F03 | core | `incompatible_runtime_startup_preserves_the_queued_run` in [connect](../../crates/runtrell-postgres/tests/connect.rs). Deployment rollout, drain and reasoned closure of old Runs remain. |
| OPS-01 | core | `cancellation_racing_dispatch_preserves_the_operation_for_settlement` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs) and [adoption records](../adoption). Deployed monitoring, retention, updates and handoff remain. |
| OPS-02 | core | `cancellation_racing_dispatch_preserves_the_operation_for_settlement` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs) and [adoption records](../adoption). Deployed monitoring, retention, updates and handoff remain. |
| OPS-03 | core | `cancellation_racing_dispatch_preserves_the_operation_for_settlement` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs) and [adoption records](../adoption). Deployed monitoring, retention, updates and handoff remain. |
| OPS-04 | core | `cancellation_racing_dispatch_preserves_the_operation_for_settlement` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs) and [adoption records](../adoption). Deployed monitoring, retention, updates and handoff remain. |
| OPS-06 | core | `incompatible_runtime_startup_preserves_the_queued_run` in [connect](../../crates/runtrell-postgres/tests/connect.rs). Deployment rollout, drain and reasoned closure of old Runs remain. |
| OPS-07 | core | `cancellation_racing_dispatch_preserves_the_operation_for_settlement` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs) and [adoption records](../adoption). Deployed monitoring, retention, updates and handoff remain. |
| OPS-08 | core | `cancellation_racing_dispatch_preserves_the_operation_for_settlement` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs) and [adoption records](../adoption). Deployed monitoring, retention, updates and handoff remain. |
| PAR-01 | core | `rotation_skips_saturated_lanes_and_preserves_equal_priority_fifo` and `child_progresses_when_parent_yields_the_only_run_slot` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs). Cross-operation quota and pool contracts exist. Sustained mixed load and combined resource measurements remain. |
| PAR-02 | core | `rotation_skips_saturated_lanes_and_preserves_equal_priority_fifo` and `child_progresses_when_parent_yields_the_only_run_slot` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs). Cross-operation quota and pool contracts exist. Sustained mixed load and combined resource measurements remain. |
| PAR-03 | core | [Shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs) and [PostgreSQL capacity tests](../../crates/runtrell-postgres/tests/postgres.rs). Host pricing, quota and cross-operation settlement acceptance remains. |
| PAR-04 | core | `rotation_skips_saturated_lanes_and_preserves_equal_priority_fifo` and `child_progresses_when_parent_yields_the_only_run_slot` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs). Cross-operation quota and pool contracts exist. Sustained mixed load and combined resource measurements remain. |
| PAR-05 | core | [Shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs) and [PostgreSQL capacity tests](../../crates/runtrell-postgres/tests/postgres.rs). Host pricing, quota and cross-operation settlement acceptance remains. |
| PAR-06 | core | `rotation_skips_saturated_lanes_and_preserves_equal_priority_fifo` and `child_progresses_when_parent_yields_the_only_run_slot` in [service_queue](../../crates/runtrell-postgres/tests/service_queue.rs). Cross-operation quota and pool contracts exist. Sustained mixed load and combined resource measurements remain. |
| REC-01 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| REC-02 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| REC-03 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| REC-04 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| REC-07 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| REC-08 | core | [Transaction and child_restart suites](../../crates/runtrell-postgres/tests) cover transaction rollback, commit, and process restart. Storage failover and the deployed publication boundary remain. |
| RES-01 | core | [Shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs) and [PostgreSQL capacity tests](../../crates/runtrell-postgres/tests/postgres.rs). Host pricing, quota and cross-operation settlement acceptance remains. |
| RES-02 | core | [Shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs) and [PostgreSQL capacity tests](../../crates/runtrell-postgres/tests/postgres.rs). Host pricing, quota and cross-operation settlement acceptance remains. |
| RES-03 | core | [Shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs) and [PostgreSQL capacity tests](../../crates/runtrell-postgres/tests/postgres.rs). Host pricing, quota and cross-operation settlement acceptance remains. |
| RES-04 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| RES-05 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| RES-06 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| RES-07 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| RUN-02 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| RUN-05 | core | `managed_background_resumes_on_an_independent_postgres_pool` and [HTTP suite](../../crates/runtrell-providers/tests/http.rs) cover wire behavior and recovery. Provider-side semantics, remaining mask behavior and background attachment handling remain. |
| RUN-06 | core | `json_syntax_candidate_survives_worker_loss_and_revalidation` in [repair](../../crates/runtrell-testkit/tests/repair.rs) and `recovered_partial_model_reply_is_charged_once_without_dispatch_or_completion` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs). Actual stream truncation combined with compaction remains. |
| RUN-07 | core | `json_syntax_candidate_survives_worker_loss_and_revalidation` in [repair](../../crates/runtrell-testkit/tests/repair.rs) and `recovered_partial_model_reply_is_charged_once_without_dispatch_or_completion` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs). Actual stream truncation combined with compaction remains. |
| RUN-08 | optional | `u07_triggers_new_runs_input_order_and_session_cas` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs). Application trigger and session contention acceptance remains. |
| SBX-02 | optional | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| SBX-03 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| SBX-04 | optional | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| SBX-05 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| SBX-06 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| SEC-01 | core | `durable_dual_transport_conformance` in [conformance](../../crates/runtrell-service/tests/conformance.rs) and [runtime fixtures](../../crates/runtrell-testkit/tests/runtime.rs). Shared data, credentials, cache, retention and revocation need composed host acceptance. |
| SEC-02 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| SEC-03 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| SEC-04 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| SEC-05 | core | `durable_dual_transport_conformance` in [conformance](../../crates/runtrell-service/tests/conformance.rs) and [runtime fixtures](../../crates/runtrell-testkit/tests/runtime.rs). Shared data, credentials, cache, retention and revocation need composed host acceptance. |
| SEC-06 | core | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| SEC-07 | core | `durable_dual_transport_conformance` in [conformance](../../crates/runtrell-service/tests/conformance.rs) and [runtime fixtures](../../crates/runtrell-testkit/tests/runtime.rs). Shared data, credentials, cache, retention and revocation need composed host acceptance. |
| TOOL-02 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| TOOL-04 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| TOOL-05 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |
| U08 | optional | [Execution contracts](../../crates/runtrell-testkit/src/execution_contracts.rs), [linux_execution](../../crates/runtrell/tests/linux_execution.rs) and [standard tools suite](../../crates/runtrell-testkit/tests/standard_tools.rs). Combined resource, credential, cancellation and backend-loss acceptance remains. |
| VAL-03 | core | `u03_lost_tool_reply_recovers_original_operation_without_resend` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs), [retry and recovery suites](../../crates/runtrell-testkit/tests), plus `outcome_matrix_postgres` in [provider outcome fixtures](../../crates/runtrell-providers/tests/support/outcomes.rs). Full external-effect ownership, capability differences and combined machine/quality validation remain. |

## Not started

| ID | Scope | Evidence at rc.6 and remaining acceptance |
|---|---|---|

## Consumer-side

| ID | Scope | Evidence at rc.6 and remaining acceptance |
|---|---|---|
| A15 | host | `incompatible_runtime_startup_preserves_the_queued_run` in [connect](../../crates/runtrell-postgres/tests/connect.rs). Rebuild and exercise upgrade, drain and rejection in the consumer. |
| F06 | host | `cargo package --workspace --list --locked` and [adoption records](../adoption). At rc.6 consumer release tracking, pin compatibility and duplicate-runtime removal lack a combined check. |
| FORK-10 | host | `cargo package --workspace --list --locked` and [adoption records](../adoption). At rc.6 consumer release tracking, pin compatibility and duplicate-runtime removal lack a combined check. |
| OPS-05 | host | `cargo package --workspace --list --locked` and [adoption records](../adoption). At rc.6 consumer release tracking, pin compatibility and duplicate-runtime removal lack a combined check. |
| U01 | host | `u01_*` through `u07_*` and `u09_*` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs) and [shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs). Consumer authorization, durable effect confirmation, formal publication and accounting require end-to-end evidence. |
| U02 | host | `u01_*` through `u07_*` and `u09_*` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs) and [shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs). Consumer authorization, durable effect confirmation, formal publication and accounting require end-to-end evidence. |
| U03 | host | `u01_*` through `u07_*` and `u09_*` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs) and [shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs). Consumer authorization, durable effect confirmation, formal publication and accounting require end-to-end evidence. |
| U04 | host | `u01_*` through `u07_*` and `u09_*` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs) and [shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs). Consumer authorization, durable effect confirmation, formal publication and accounting require end-to-end evidence. |
| U05 | host | `u01_*` through `u07_*` and `u09_*` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs) and [shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs). Consumer authorization, durable effect confirmation, formal publication and accounting require end-to-end evidence. |
| U06 | host | `u01_*` through `u07_*` and `u09_*` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs) and [shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs). Consumer authorization, durable effect confirmation, formal publication and accounting require end-to-end evidence. |
| U07 | host | `u01_*` through `u07_*` and `u09_*` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs) and [shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs). Consumer authorization, durable effect confirmation, formal publication and accounting require end-to-end evidence. |
| U09 | host | `u01_*` through `u07_*` and `u09_*` in [runtime](../../crates/runtrell-testkit/tests/runtime.rs) and [shared budget contracts](../../crates/runtrell-testkit/src/budget_contracts.rs). Consumer authorization, durable effect confirmation, formal publication and accounting require end-to-end evidence. |


<!-- supplemental-evidence -->

## Execution service acceptance

The catalog's `execution_service` clauses extend existing IDs at the service boundary.
The catalog rows above cover the base requirements. The ES rows cover the service boundary. The
[execution service acceptance tests](execution-service.md#acceptance-tests) span admission, workers and deployment.
The [admission conformance suite](../../crates/runtrell-service/tests/conformance.rs)
exercises ES-03, ES-05 and ES-08 with disposable PostgreSQL, plus the admission
side of ES-07. The same suite drives an admitted Run through the worker and a
scripted model, then compares status, result and ordered notifications across
both transports. The suite covers the fixed body and media type, digest validation, and replay conflicts. A scoped admission test checks that each transport supplies the
validated wire idempotency key to host policy and preserves the runtime request
key across claims and retries, while keeping service roots outside the A2A task boundary. The [worker queue suite](../../crates/runtrell-postgres/tests/service_queue.rs)
covers claims, fairness, concurrency, resource limits, cancellation, shutdown and recovery.
The worker model fixture and the [PostgreSQL slot tests](../../crates/runtrell-postgres/tests/postgres.rs)
check shared provider saturation across operation kinds and independent stores.
The [embedded runtime fixture](../../crates/runtrell-testkit/tests/runtime.rs) verifies
model and image-tool dispatch wait and recovery using the same quota group. The
[OCI recovery test](../../crates/runtrell-postgres/tests/service_oci.rs)
covers checkpoint takeover after a process dies. Deployment wake, scaling
and host-specific isolation require deployment and host acceptance.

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


## 2e追加証拠（2026-10-25）

RegisterBackend / Program::Registers / Instruction / evaluate / fuelを意図した仕様変更として撤去。信頼済み計算は通常Rust Toolの共通dispatchを使用する。testkit lifecycle 12件の条件をFakeExecutionBackendへ移し、capability試験1件を含む13件が成功。VM fuel/独自整数出力の2試験は仕様とともに廃止し、processの制限試験を維持した。

PgStoreのExecutionLedgerをschema 2の同じ0001へ追加。Memory/Pg共通6件ずつで固定Workspace入力、CAS/取消、独立receipt、新ledger/backend clientによるpending再発見・重複回収、registry全喪失Unknown、dispatch再生成後の二重精算防止を検証。Pg固有SQL rollback/2client CASも成功。A14・REC-06の台帳部分の証拠であり、backend実体再識別・実OS process/DB killの達成とはしない。削除未確認scratchの非採用/非削除と別Runからの開始拒否もprocess試験で確認。

当時の全workspaceは631 passed / 0 failed / 1 ignored。指定7検証コマンドは全て成功。ignored実隔離はClaudeによるsandbox外成功のユーザー報告を記録し、本Codex実行では再実行していない。rootディレクトリ一覧が読めるSeatbeltの制約はexecution.mdへ明記。当時の状態別件数は50検証済み/82設計済み/2未着手。現在の分類・受入範囲による集計は上表を参照する。

## 2c-fix追記：schema 2で確認した範囲（2026-10-25）

上表は`cargo run -p xtask -- trace`による要件全体の状態を維持する。以下は実PostgreSQL adapterで追加確認した範囲であり、各要件全体の達成や2dの受入を宣言しない。正本は[PostgreSQL設計](postgres.md)。

| ID | schema 2の実装・実DB証拠 | 全体として残る確認 |
|---|---|---|
| PAR-01 | Run単位の行と限定読込み。独立Runのlock保持中にも別Runが更新可能 | 大規模・長期負荷、実Worker fleetの運用 |
| PAR-02 | 全7kindのglobal/tenant/Run permit、既存Pgの各上限試験 | 2dの実資源強制・実接続先の受入は別job |
| PAR-03 | 有限queue/permit、Backpressure、QueueTimeout、取消時除去。共通suiteとPg試験 | 本番の待機・負荷方針 |
| PAR-04 | 口座ID昇順lock。48 Runの共有祖先予約20成功/28拒否、重複確保・deadlockなし。独立口座と占有permitのlock中にも別tenantが進行 | 実process/DB kill、failover、持続的な大量負荷 |
| PAR-05 | 保存済みtenant巡回と優先連続数、tenant別容量。16 Worker/64 entryの重複なし | queue順序決定は専用policy行のSKIP LOCKEDで一つずつ。競合時Noneは再pollが必要。巨大tenant集合での公平性測定 |
| PAR-06 | 共通retry 2件×2 backend、元attempt/価格/期限/保証scopeを保持 | 実providerのrate limit・障害集中時の測定 |
| RES-01 | 瞬間permitと累積Amountを別表化。既存の各階層上限試験 | CPU/RAM等の厳密な実効上限は2d側 |
| RES-02 | 全祖先の予約/精算とattempt/slotを同一transactionで確定。同値二重精算no-op/異値拒否 | 広域failover等の運用耐久性 |
| RES-03 | budget entries/unknown/警告閾値を耐久保存。別pool/Runtime・再open・結果照合試験 | DB kill/disk喪失は未検証 |
| REC-03 | Run行lock、generation/lease fence、旧owner拒否、late_resultsの独立保存。共通fences/recoveryとPg固有試験 | 実Worker kill下の回復、接続先側のfence |
| REC-08 | 受付/claim/intent/送信/結果/checkpoint/finalizeのCOMMIT barrier。SQL失敗rollback、保存future中断時の非受付 | COMMIT応答喪失/電源断/replica failoverの実障害試験 |

schema 2追加当時のworkspace実行は609 passed / 0 failed / 1 ignored。Memory/Pg共通51件ずつ（102件）とPg固有24件は全件成功、ignoreなし。ignore 1件は2d側の実隔離ホストを要する`real_isolation_loop_output_fork_env_and_workspace_boundaries`。adapterの成功へ読み替えない。小規模な並行試験の時間記録はpostgres.md参照（性能検証ではない）。追記は再生成時にも保持する。

<!-- rt-3b-evidence -->
### rt-3b: 主力 Linux と任意 Python（Linux 実行未検証）

SBX-01/02/03/04/06/07/08、RES-04、REC-05/06、SEC-02/03/04、U08: `execution/linux.rs` の cgroup v2＋bubblewrap＋bounded tmpfs、耐久管理記録・inode/mount ID・operation lock・inventory/pending request 照合、`execution/python.rs` の既定無効 feature を追加。共通の原子予約・重複精算防止・不明予約保持・owner fence・保存 CAS は維持。具体値は host が供給する。

新規 `runtrell/tests/linux_execution.rs` は Linux cfg＋ignore。CPU/RAM/PID/disk・隔離・子孫停止・process 再起動・Python 保存の実試験は本 macOS sandbox では未実行。Linux target 未導入により cross-check も未完了。通常 OS と feature 試験を Linux 実証済みの証拠にしない。累積 CPU は監視閾値で厳密な無超過を保証しない。現在の実証先は標準GitHub-hosted Linux VM。Dockerでの実行は必須条件ではない。詳細と受入境界は [execution](execution.md)。

### rt-3a2 共通料金と出力枠

RES-01/02/03/05/07、RUN-05、U09: `api.rs`のUsage.total、Price.cost/estimate、ModelLimits.estimate/capと`budget.rs`のcap_for_policyが、内数/画像交差、整数料金の一度の切上げ、overflow拒否、入力上界+出力枠の予約を共通提供する。技術指定下限min_max_output_tokensとhost品質枠下限min_output_budget_tokensを区別し、実生成量の下限としない。`runtrell/tests/pricing.rs`とMemory/Pg共通`budget_contracts::driver_policies`で検証する。原子予約・精算/不明予約保持/owner fence/保存完了は既存契約を維持。具体的な価格と品質値はhost責任。provider形式変換は任意の公開[provider adapter](providers.md)が提供する。

### rt-3e: 受入前の契約と未完了項目（2026-10-25）

要件全体の状態は本変更で昇格させない。以下の部分証拠は、2026-10-25に使い捨てPostgreSQLを指定したローカル`cargo test --workspace`と個別試験で確認した範囲。Hosted CI・Linux本番条件の実証とは分ける。assertionと意図した能力変更は[test-map](../adoption/test-map.md)参照。

| 対象 | 試験名とローカル証拠 | 残る受入境界 |
|---|---|---|
| RES-02/03、PAR-04、A06 | Memory/Pg共通`model_quote_race`。修正前は送信要求21相当に対し予約10で両backendとも失敗。修正後は未送信で待機し、再開時の要求と予約が同じquoteで一致 | 実providerや長時間の競合負荷は未検証 |
| REC-03/08、RES-02/03 | Memory/Pg共通`preparation_and_physical_evidence`と`external_job_preparation`が成功。初回準備失敗時は予約/送信なし、既存Unknownは元proof/予約保持。adapter世代不一致、期限切れ送信拒否、元期限を延長しない新attempt、外部jobの同proof再送、成功/失敗の物理送信証拠保存を確認 | 実接続先の世代・owner・lease照合はadapter責任。実サービス統合は別受入 |
| PAR-01/04、DATA-01、VAL-01/05 | `heterogeneous_runs_yield_during_async_storage_and_sync_evidence_io`が成功。6 Run、異種Tool、実際にawaitするfake WorkspaceStore、worker 1本、同期検証/確定中のheartbeat進行 | 大量・長時間の性能やblocking poolの本番容量は未実証 |
| VAL-06、RUN-07 | Pg固有`repair_checkpoint_reopens_with_independent_pool_and_runtime`が成功。最初のpool/Runtimeを終了して別pool/Runtimeから候補・未解決diagnosticを読み、修正→再検証→確定。追加のモデル操作も予約/精算する | rt-4aでJSON_SYNTAXの位置付きdiagnostic・生候補の保存・自律修正を追加。`json_syntax_repair_reopens_with_independent_pool_and_runtime`で別pool/Runtimeから再開、一度だけ精算。成果物bytesは共通構文診断器とhost保存adapterを利用 |
| SBX-07、REC-05/06、RES-04 | Linux fixtureのnative Unix `--no-run`は成功。停止直後のMemory未解放とunmount/cgroup削除後の解放をassert。`linux_concurrent_runs_reclaim_independently`を追加し必須CI名へ登録 | rt-4bで事前ResourcePlanと取得途中の再照合・回収、3つの子process crash試験を追加。実装済み・Linux未実行。Unknown隔離と予約保持を維持。Linux実行証拠を得るまで無人本番運用を有効化しない |
| SBX-07（macOS能力） | `real_isolation_loop_output_fork_env_and_workspace_boundaries`の必須契約を明示拒否へ変更。requires_descendantsは取得前Unsupported、Seatbeltのfork禁止を維持 | 本改訂のSeatbelt実行は未確認。macOSの子孫一括回収は提供せず、成功を主張しない |

Linux targetのcross-checkはtarget未導入（E0463: core/std不在）で失敗し、インストールは行っていない。Unixでfixtureを型検査できてもLinux固有実装のtarget build成功ではない。Linux必須一覧はintegration default 8件／python 9件に加え、rt-4bのtest-only取得crash unit 3件（両feature）。macOS必須一覧は上記Seatbelt 1件。新しいHosted結果・privileged実行結果を得るまでLinux試験を検証済みにしない。最小権限の本番管理サービスは[execution](execution.md)の条件で別途受入する。


ローカルDB環境の追加記録: 通常条件のworkspace試験は成功したが、その後の再実行ではPostgres契約試験32件がStorageで失敗した。単独再実行でも、PostgreSQLの`could not resize shared memory segment ... to 33554432 bytes: No space left on device`を確認した。Docker操作・DB初期化・schema削除は行わず、接続ごとの`PGOPTIONS='-c max_parallel_workers_per_gather=0 -c max_parallel_maintenance_workers=0'`でDB内部の並列workerを無効化した単独再検証は成功。これは同じ使い捨てDBへの接続設定であり、アプリ側の複数Run/clientの並行試験やtransactionのassertionは変更していない。通常環境での失敗を成功扱いにしない。


最終再検証ではPGOPTIONSだけでも全件成功にはならなかった。`track_counts=off`も加え、libtestを4並列にした実行はPostgres契約108成功/3失敗（接続時のSQLSTATE 53100・同じ共有メモリ不足）、1並列にした実行も109成功/2 Storage失敗で終了した。後者で今回追加したmodel quote・モデル/外部job準備・物理証拠の試験は成功したが、最終workspace全件成功を確認したとは扱わない。先行のworkspace全件成功（683成功・6 ignored）と、この最終DB環境制約を区別する。DataStore検証APIの最終整理後はdata 21件/backend_contract 3件が別途成功。DB環境回復後とHosted CIでの再検証が残る。環境調査用の一時診断出力コードは撤去済み。

### rt-3f：安定IDのraw-byte Artifact保存

DATA-01/02/03/04、REC-08、A17/A23の部分証拠として、`ArtifactStore::stage_named/staged/save`と`ArtifactSpec`を公開。所有namespace内の同ID・同bytes・同metadataは元のArtifactRefへ収束し、差異はConflict。data schema 3にmedia typeを保存し、WorkspaceStoreとの標準ツール構成を維持する。

`backend_contract`の`stable_raw_bytes_memory_local_external_contract`、`stable_raw_bytes_recovers_lost_stage_and_save_responses_without_republication`、`stable_raw_bytes_checks_tokens_and_metadata_before_publication`で再取得、異bytes/metadata拒否、stage/save後の再open、別tenant/Run/Agent拒否、範囲取得、応答喪失と部分uploadからの同ID回復、再commitなしのno-op、偽造token拒否を検証する。既存assertionを弱めず、全要件の状態は昇格させない。PostgreSQLの制御台帳は変更なし。追加の`local_stable_raw_bytes_survive_process_exit_at_stage_and_save`は子process終了（デストラクタなし）から別processで復元する。SIGKILL・電源断・実外部保存adapterの耐久性/性能は残る。


## rt-4b：取得途中の孤立実体回収

REC-05/06・SBX-07は**実装済み・Linux未実行**。backendはExecutionLedger intent保存後、実体作成前に所有Run・operation・予定資源とpath・管理directory inode・boot/mount namespaceを永続保存する。取得途中のcgroupは専用subtreeと事前intent、scratchは加えてtmpfs sourceを照合し、既保存inode/mount IDの不一致は隔離する。reconcileはledgerの固定requestと所有Runを照合する。owner fenceと原子予約・重複精算防止は変更しない。

実行証拠：`cargo test -p runtrell --lib execution::linux::tests`は8 passed / 0 failed / 3 ignored。`cargo check --tests --workspace --features runtrell/python`はmacOS nativeで成功。`cargo test -p xtask`は5 passed。macOS単体`precreation_intent_is_discoverable_without_resource_identities`、`precreation_recovery_confirms_absence_and_reclaims_idempotently`、`mount_provenance_rejects_foreign_source_type_and_stacked_mounts`が成功。事前intentの再発見、実体未作成の停止確認、Memory/Disk/Volumeの段階的解放、冪等性、所有不明cgroupの保持、mount由来の照合を確認した。

Linux必須試験は`execution::linux::tests::linux_acquisition_crash_after_cgroup`、`linux_acquisition_crash_after_mount`、`linux_acquisition_crash_before_identity_record`。子processのexit 73と実際の作成/mountをassertし、新backendのinventory・ledger照合・停止・unmount/cgroup削除・全資源receipt・重複回収・所有不明のcgroup/mountの非採用/非削除を検査する。macOSではcompileのみ。Linux実行・Hosted実行・受入完了は未確認。このbackendの無人本番運用はこの受入完了まで無効、コード実行を使わない処理とは分離する。CIは両featureの`linux-acquisition`必須一覧と名前ごとのok/非skipを照合する。

### rt-4a：JSON構文エラーの自律修正（2026-10-26）

基準HEADは`d43cb384ce99e35df50ab75cd1095f29c995d007`、証拠は今回の未commit作業ツリーに対するローカル実行。RUN-07のJSON構文エラーを修正経路から除外していた記載を置換した。VAL-06は下記のhost方針とMemory/Pg契約試験の範囲で検証済み。RUN-07全体と本番接続・全配備構成の受入は区別する。

- `json_syntax_positions_cover_multibyte_eof_and_trailing_input`、`checkpoint_json_hash_ignores_object_key_order`：2件とも成功。行/byte列/offset、UTF-8・EOF・後続文字と、JSONB再読取りに耐える再帰object整列hash（array順を保持）。
- `json_syntax_candidate_survives_worker_loss_and_revalidation`、`json_syntax_host_limits_stop_without_extra_calls`、`repeated_json_syntax_failure_stops_at_host_repair_count`、Memoryの`json_artifact_syntax_repairs_with_new_runtime`：4件とも成功。候補・位置・原因をcheckpointへ保存して修正・再検証、修正不能/回数/時間/予算/期限で理由付き終了。
- Pg固有`json_syntax_repair_reopens_with_independent_pool_and_runtime`：成功。最初のpool/Tokio Runtimeを終了し、別pool・PgStore・Runtimeで候補と診断・使用量4 tokenを再読取り。通常予約を伴う追加モデル操作後は2操作とも精算済み・合計8 token、再開側モデル呼出し1回。終端Runの再driveでも同じ結果・使用量を維持。
- Pgの`json_artifact_syntax_repairs_with_new_runtime`：成功。複数キーのArtifactRef候補、Artifact ID付き診断、新Runtimeで修正された成果物の再検証、2回の通常予約と一度ずつの精算。成果物bytesはMemory DataStoreへ実保存し、Pgは制御checkpoint/台帳を保存する。外部Artifact保存adapterや本番Providerの実証とはしない。

位置はparserの1起算行/byte列（空入力の列は0）と0起算byte offset。instance treeが存在しない不正JSONに項目pointerを推測せずroot pointerを使う。構文エラーの候補は生文字列Valueとしてreceiptに結び付ける。保存失敗・権限・hash/bytes不一致は修正可能な構文エラーへ変換しない。既存の予約原子性、結果不明予約の保持、owner fence、精算・保存完了のassertionは変更しない。

最終検証：指定の使い捨てPostgres接続で`cargo test --workspace`がdoctest込み703成功・0失敗・10 ignored（Linux/実隔離環境試験）。rt-4a追加8ケースは全て成功。`cargo build --workspace --locked`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --check`、`cargo run -p xtask -- trace`、`cargo run -p xtask -- hashes`、`cargo run -p xtask -- api-doc`、`git diff --check`も成功。hashesは74件の帰属/headerとMIT licenseを確認、RIG_SNAPSHOT未指定のため元snapshot source hash照合は0件。Hosted・本番Provider・外部保存adapterとLinux実隔離の受入を主張しない。旧版hash/checkpointの互換層・データ移行は追加していない。

## rt-5：任意公開ツールの組立てとモデル向け実行

TOOL-01/02/07/08、ARC-03/07、SEC-01/02/07はstandard_tools::ToolSetとConfigDiagnostic、pin_catalog/dispatch、ExecutionToolの開始/保存時再認可で接続する。DATA-04/05/08、SBX-01/03/07/08、A03/04/08/18/22/26はExecutionTool、既存controller、ExecutionLedger、全Workspace CASとArtifact保持を使う。fake受入はtestkit/tests/standard_tools.rs、実backend受入はtest-mapのrt-5を参照。実隔離の変更後Hosted成功は未確認であり、要件全体の検証済み数を増やさない。

## Earlier runtime acceptance evidence

These results precede the rc.7 additions below. Each result covers the boundary exercised by its fixture. The catalog's overall
statuses still apply to the full requirements.

| Requirement | Implementation | Test | Result and remaining acceptance |
| --- | --- | --- | --- |
| RUN-07 | Embedded driver and operation reconciliation | [`recovered_partial_model_reply_is_charged_once_without_dispatch_or_completion`](../../crates/runtrell-testkit/tests/runtime.rs) | Linux passed. The replacement owner reconciled an incomplete fake model reply once. The tool stayed unsent and the Run ended without a completion. Provider wire truncation and context compaction remain separate. |
| REC-03 | Embedded driver and operation reconciliation | [`recovered_partial_model_reply_is_charged_once_without_dispatch_or_completion`](../../crates/runtrell-testkit/tests/runtime.rs) | Linux passed for MemoryStore ownership and lookup. Durable takeover with external publication remains open. |
| VAL-04 | Local namespace backend and evidence binding | [`reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace`](../../crates/runtrell/tests/data.rs) | Linux passed. After reopening, a workspace edit invalidated the old evidence and current evidence was accepted. |
| DATA-06 | Local namespace backend and class retention | [`reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace`](../../crates/runtrell/tests/data.rs) | Linux passed for log and checkpoint retention through two reopens. Retention, capacity and deletion across all classes in a deployed store remain open. |
| A17 | Local namespace backend reopen | [`reopened_local_store_enforces_class_expiry_and_revalidates_changed_workspace`](../../crates/runtrell/tests/data.rs) | Linux passed for reopening a saved workspace and checkpoint. Sandbox loss during a save remains open. |
| REC-05 (ES-07) | PostgreSQL dispatch and settlement | [`cancellation_racing_dispatch_preserves_the_operation_for_settlement`](../../crates/runtrell-postgres/tests/service_queue.rs) | PostgreSQL 18 passed. The extended fixture observes settlement independently of cancellation. Stop and reclamation have their own fixtures. |
| OPS-02 | PostgreSQL `service_metrics` | [`cancellation_racing_dispatch_preserves_the_operation_for_settlement`](../../crates/runtrell-postgres/tests/service_queue.rs) | PostgreSQL 18 passed. The fixture covers the uncertain operation count during cancellation and its clearance after settlement. Deployment metric export and sustained-load observation remain open. |
| OPS-06 | PostgreSQL startup schema checks | [`incompatible_runtime_startup_preserves_the_queued_run`](../../crates/runtrell-postgres/tests/connect.rs) | The fixture covers refusing schema 10 and reclaiming the original queued Run after restoring the schema 11 marker. Rollout and reasoned closure of incompatible Runs remain open. |
| A15 | PostgreSQL startup schema checks | [`incompatible_runtime_startup_preserves_the_queued_run`](../../crates/runtrell-postgres/tests/connect.rs) | PostgreSQL 18 passed. The fixture covers startup refusal with queued work. It uses a version-marker fixture. Consumer rollout and old Run closure remain open. |
| F03 | PostgreSQL startup schema checks | [`incompatible_runtime_startup_preserves_the_queued_run`](../../crates/runtrell-postgres/tests/connect.rs) | PostgreSQL 18 passed. This exercises the schema boundary without a consumer upgrade. |
| RUN-01 (ES-08) | Shared execution-service notification contract | [`admitted_run_is_executed_and_visible_over_both_transports` and `durable_dual_transport_conformance`](../../crates/runtrell-service/tests/conformance.rs) | PostgreSQL 18 passed for gRPC streaming and HTTP/SSE with a scripted host. |
| ARC-06 (ES-02) | PostgreSQL service queue and checkpoint recovery | [`killed_owner_is_replaced_in_another_container`](../../crates/runtrell-postgres/tests/service_oci.rs) | Linux with Docker and PostgreSQL 18 passed. After the original container was killed, a replacement restored the checkpoint under a new lease and the old ownership was rejected. Shared Workspace and Artifact bodies remain open. |

The Linux contracts job runs the ignored OCI process-loss test explicitly.
The macOS Seatbelt job also runs the local storage and embedded reply fixtures.

### Model outcome recovery acceptance

These cases trace the
[model recovery contract](execution-boundary.md#recovering-an-unknown-model-outcome)
and the [OpenAI Responses execution modes](providers.md#openai-responses-execution-mode).
The [Memory](../../crates/runtrell-testkit/tests/model_outcome.rs) and
[PostgreSQL](../../crates/runtrell-postgres/tests/model_outcome.rs) entry
points share the `model_outcome_recovery` contract. The
[provider fixtures](../../crates/runtrell-providers/tests/http.rs) exercise the
OpenAI wire behavior over loopback HTTP. `outcome_matrix_memory` and
`outcome_matrix_postgres` cover classification.
`managed_background_reserves_before_submit_and_settles_only_once` and
`managed_background_resumes_on_an_independent_postgres_pool` cover retrieval.

| Requirement | Scenario | Evidence to verify |
| --- | --- | --- |
| A09, A20, REC-03/04, OPS-07 | Worker loss after dispatch is recorded and before the model result is saved | The new worker observes `RecoveryUnconfirmed` on failed lookup. Prior tool operations remain applied and the original reservation remains held. |
| REC-07, RES-03, OPS-02 | Transport and usage classification | Pre-send failure, possible write, lost or malformed response, and missing usage produce their respective outcomes. Only known usage can settle an attempt. |
| REC-03/04, PAR-06, OPS-01 | Managed background retrieval across ownership change | One POST, durable response ID, interval polling, verified response identity, and one application and settlement of the final result. |
| A06, REC-04/07, RES-02/03, OPS-02 | Retrieval unavailable | With host permission, distinct attempt IDs and reservations allow one additional send across concurrent resumes. Budget, deadline, cancellation, or another unknown outcome stops execution with a reason while the original reservation remains held. |

### Release candidate isolation results

CI run
47308072092 for commit `909118d` verified every named test in the Linux
default (9 plus 3 acquisition), Linux Python (10 plus 3 acquisition), and
macOS Seatbelt (2) suites. Those results cover the release candidate commit.
The rc.6 baseline requires its own privileged execution evidence.

| Requirement | Implementation | Named tests | Result |
| --- | --- | --- | --- |
| REC-05 | Linux execution backend and supervisor | `linux_cancel_descendants_and_recover_without_registry`, `linux_stop_unconfirmed_is_durable_and_recoverable` | Linux default and Python passed. |
| REC-06 | Linux execution acquisition and recovery | `linux_acquisition_crash_after_cgroup`, `linux_acquisition_crash_after_mount`, `linux_acquisition_crash_before_identity_record` | Linux default and Python passed and all execution groups were reclaimed. |
| SBX-07 | Linux execution backend, macOS Seatbelt and execution tool | `linux_cancel_descendants_and_recover_without_registry`, `linux_execution_tool_saves_and_reclaims`, `macos_execution_tool_saves_and_reclaims` | Linux default, Linux Python and macOS passed their respective cases. |

## Standard protocol interoperability

The Linux contracts job exercises the initial public protocol surfaces against
pinned upstream SDKs. The catalog IDs identify the parts of each requirement
that these tests exercise. The pinned peers are
[agent-client-protocol 5.6.1 and rmcp 3.12.0](../../crates/runtrell-testkit/Cargo.toml),
[a2a-sdk 1.0.3](../../tools/protocol-interop/a2a/requirements.txt), and
[@vscode/debugadapter-testsupport 1.68.0](../../tools/protocol-interop/dap/vendor/SHA256SUMS).

| Protocol | Requirement | Test | Result |
| --- | --- | --- | --- |
| ACP v1 agent | RUN-01, TOOL-05 | [`acp_v1_official_sdk_completes_approved_prompt`](../../crates/runtrell-testkit/tests/standard_protocols.rs) | Linux passed. The SDK client opened a session, authorized one tool call, and received the final text. |
| MCP 2026-07-28 stdio client | TOOL-02, TOOL-05, TOOL-06 | [`official_mcp_peer_dispatches_one_approved_stdio_call`](../../crates/runtrell-testkit/tests/standard_protocols.rs) | Linux passed. The SDK server advertised the dated revision and supplied a tool that was discovered and called once after approval. |
| A2A 1.0 text server | RUN-01, A24, SEC-01 | [`a2a_v1_python_sdk_reads_text_results_over_jsonrpc_and_sse`](../../crates/runtrell-testkit/tests/a2a_sdk.rs) | Linux passed. The SDK discovered the Agent Card, submitted a text task, received its outcome over SSE, and retrieved its result with GetTask. |
| Read-only DAP launch | RUN-01, SEC-02 | [`dap_microsoft_debug_client_read_only_launch`](../../tools/protocol-interop/dap/launch.cjs) | Linux passed. The SDK drove stdio launch, observed configuration before launch acknowledgement, read stop-scoped data, and continued to termination. |

## rc.7 acceptance additions

| Requirement | Test or check | Boundary |
| --- | --- | --- |
| REC-03, ARC-06, ES-02, ES-06 | [`killed_owner_is_replaced_in_another_container`](../../crates/runtrell-postgres/tests/service_oci.rs) | The replacement OCI process uses the new claim generation and restores the persisted Workspace revision and Artifact body through the shared data backend. Deployment shutdown timing and external publication still need acceptance. |
| RUN-06, RUN-07, A11 | [`truncated_http_body_after_compaction_holds_usage_without_dispatching_a_write`](../../crates/runtrell-providers/tests/http.rs) | Early EOF in a real loopback HTTP response after compaction preserves the committed summary and unresolved reservation. Subsequent reconciliation does not replay or apply the truncated tool call. |
| REC-05, OPS-02, ES-07 | [`loopback_host_tool_confirms_stop_before_collecting_and_settling_once`](../../crates/runtrell-providers/tests/http.rs) | A host Tool uses real loopback HTTP to launch, confirm remote stop, collect and settle the observed usage once. This covers the host Tool path. Provider-managed remote stop requires its own contract. |
| REC-03, ES-02 | [`renewal_reports_pool_timeout_and_can_retry_before_expiry`](../../crates/runtrell-postgres/tests/storage_observation.rs) | A PostgreSQL pool timeout reaches the host as `TransientStorage`. The same generation renews within the confirmed lease. A closed pool returns `Storage`. |
| F06, FORK-10, OPS-05 | [`test_manifest_matches_workspace_release` and lockfile checker tests](../../tools/test-check-consumer-pin.py) | The [adoption check](../adoption/consumer-compatibility.md) covers crate versions and Git resolution. Each consumer verifies workflow acceptance, duplicate implementation removal and the deployed artifact. |

## rc.8 acceptance additions

| Requirement | Test or check | Boundary |
| --- | --- | --- |
| REC-03, ES-01, ES-02, ES-10 | [Worker queue tests](../../crates/runtrell-postgres/tests/service_queue.rs) | The worker retries transient claim failures and retries transient renewal failures within the confirmed lease. The handler stops at expiry and a replacement can claim the Run. Permanent claim and renewal failures reach the worker caller. |
| REC-07, ES-08 | [Transport failure tests](../../crates/runtrell-service/src/transport.rs) | Pool timeout and closed-pool failures produce different statuses and retry metadata in HTTP and gRPC. |
| REC-07 | [Image tool tests](../../crates/runtrell-testkit/tests/images.rs) | Preparation distinguishes transient and permanent storage failures before provider dispatch. |

## Worker preparation memory

- [Body read contracts](../../crates/runtrell/tests/external_workspace.rs)
  exercise admission before source calls, first-read verification, cached
  ranges, and cancellation while blocking I/O holds the reservation.
- [Attachment contracts](../../crates/runtrell/tests/attachments.rs) exercise
  PDF selection rebuilding with a reservation equal to the worker capacity
  and transferring part of the reservation to a new owner.
- [Document view contracts](../../crates/runtrell/tests/document_view_budget.rs)
  cover source admission for local image and PDF preparation.
- [Image contracts](../../crates/runtrell-testkit/tests/images.rs) exercise
  aggregate admission for model inputs and image edits and retention until the
  prepared payload is dropped.
