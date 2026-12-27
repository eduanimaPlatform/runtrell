# Migrating tool outcome evidence

Tool adapters can return
`ExternalResult::operation_unknown(context.operation.clone(), context.attempt, boundary)`
from invocation. Use `OperationBoundary::CommitReplyLost` when the commit was
issued or observed and its reply was lost. Use
`OperationBoundary::ReceiptUnverified` when an observed receipt cannot be
validated against the operation. Both cases require evidence of the specific
boundary from the adapter or the service.

During lookup, return the same typed result in `Lookup::Found` when the service
reports such evidence. Continue to return `Lookup::Unavailable` for a failed
lookup and a known result for a confirmed rejection. A missing reply to a
lookup does not establish a commit or a receipt problem. Keep querying the
original operation and attempt while its effect is unresolved. When a same-claim
tool send has no saved result, the `dispatch` error for `Lookup::Unavailable`
changes from `Error::UsageUnknown` to `Error::Pending("external reconciliation")`.
Callers should continue reconciliation using the original operation ID and attempt
number.

The runtime records `OperationBoundary::DispatchInterrupted` when a successor
cannot resolve a send released by an earlier claim and finds no saved result
or proof of non-execution. A matching authoritative observation can resolve
that uncertainty. The stores validate the original operation, attempt, and
send state when recording boundary evidence. Custom stores should call
`Operation::accepts_result_update` with the current attempt in the same
transaction that saves the result or observation. This checks the binding and
selects evidence against the latest saved data in that transaction. Keep
authoritative `Applied` or `Failed` outcomes, including those still awaiting
usage, ahead of operation-boundary evidence and acceptance.
The boundary order is `ReceiptUnverified`, `CommitReplyLost`, then
`DispatchInterrupted`, from strongest to weakest.

Custom stores should call `Operation::retain_unsettled_result` for adopted
results that are still awaiting settlement. When `accepts_result_update`
returns `Ok(false)`, call `Operation::retain_additional_acceptance` in the same
transaction to save the first tool receipt ID alongside stronger boundary
evidence. A saved `Operation::accepted_external_id` prevents proof-based replay,
including when acceptance arrives after boundary evidence. Update explicit
`Operation` struct literals to initialize the optional field. PostgreSQL
deployments provision a fresh schema version 13 with the new attempt column.

Update exhaustive matches on `AmbiguityEvidence` to handle
`OperationBoundary { operation, attempt, boundary }`. When projecting a tool
outcome, read this evidence from the dispatch result or the recorded
`Operation`. Run terminal text is a summary. The existing
`AmbiguityReason` remains available for coarse classification. Consumers which
deserialize operation results should deploy support for the new evidence before
writers emit it. PostgreSQL stores it in the existing result JSON.
