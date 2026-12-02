# Driver observation and host approval

## Observe a run

Return an `ObservationStream` from `Policy::observations` and subscribe before
calling `Runtime::drive`. The driver publishes run and turn lifecycle events
and operation items. One host turn corresponds to one Run, even when it takes
several model calls or worker claims. Item IDs are operation IDs. An item starts
with its persisted intent, updates as reviews and sends are recorded, and
completes when its result settles. Unknown external outcomes can keep an item
open after the Run ends. A Run or turn ends as completed, failed, cancelled or
interrupted.

Use `committed_observations` to rebuild the committed view from the Run and
operation ledger when connecting or after a subscriber lags. Subscribe first,
then merge notifications with the snapshot by Run, operation and event kind.
The snapshot groups each item's lifecycle deterministically. Live sequence
numbers are stream-local and snapshot sequence numbers are snapshot-local.
Consumers can use RunStore and OperationStore to retrieve state or results
under the host's access rules. The host should scope a stream to the lifetime of
its observed runs, since the stream retains lifecycle identities to suppress
duplicates. `ObservationStream::delta` lets the host publish transient display
data for an active item. Deltas may be dropped. Model adapters that return a
single committed reply provide lifecycle observations without token deltas.

## Review a send

Return an ordered chain from `Policy::approval_routes` for operations that
require approval and implement `Policy::review` to obtain a response for the
supplied request ID. The route name can identify a person, automated reviewer or
other host-configured destination. Bind the response to the request before
returning it. Dropping the review future closes the host wait. A reviewer
disconnect is represented by returning `None`.

Each request binds the operation and input digest, principal, Run, catalog
identity, claim generation, intended send and absolute deadline. The catalog
identity is the pinned operation scope where present, or the Run configuration
version. The ledger records each route and resolution, including the reason
for escalation. Use a reason suitable for durable audit metadata. Approval
waits happen between store calls. A reviewer can allow one send, deny, or
escalate. Each route has a timeout and can forward expiry to the next reviewer.
An exhausted chain closes the review. Late responses cannot authorize sends.
The driver rechecks the claim, phase and permission before the store atomically
checks the budget and consumes the specific permit with the send fence. The
existing proof and settlement rules govern recovery. A committed operation never
requires another approval or another send. A locally rejected never-sent
operation settles at zero usage.

## Cancel

`Runtime::request_cancellation` records acceptance under the active claim and
closes admission. Pending reviews close in the cancellation transaction.
`Runtime::cancel` also asks adapters to stop and reconciles outstanding work.
`RunRecord::cancellation_status` reports acceptance or confirmed stop from
persisted state. Confirmation requires an external stop receipt or a run with
nothing to stop. Cleanup and settlement have separate receipts.
