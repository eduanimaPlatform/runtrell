# Failure matrix

| Failure | Admission and ownership | Before intent | Intent to I/O | Result to checkpoint | Finalization and transfer |
|---|---|---|---|---|---|
| Worker stops | Look up the same key or reacquire the lease | No I/O | Look up the original operation before any resend | Reapply the ledger result to the checkpoint | Look up the receipt and prevent duplicate finalization |
| Storage fails | Return no success | No I/O | No I/O before the send barrier completes | Look up the result and report no success | Success requires a committed CAS |
| Stream disconnects | Run lifetime is independent | Partial arguments stay unexecuted | Retain unknown usage | Discard partial candidates | Retry notification without restarting the Run |
| External response is lost | Return the original Run | Not applicable | Preserve Unknown and its reservation | Settle through lookup by original ID | Track acceptance and application separately |
| Cancellation races | Save the request | Block new work | Block new sends and continue existing lookups | Continue recording results and cost | The first committed cancellation or finalization wins |
| Deadline expires | End with a reason | Block new I/O | Continue lookup and cleanup | Retain unsettled cost | Block new finalization and reconcile existing receipts |
| Owner is stale | Reject the generation | Reject | Recheck after lookup and reject the send | Reconcile late results under the current owner | Reject checkpoint, finalization, and transfer |
| Duplicate start or event | Return the original Run only if key and digest match | Reuse the operation ID | Reuse the attempt, reservation, and host effect key | Identical results are a no-op. Different results conflict | Look up the completion ID |

Failed compaction preserves the current checkpoint. If input arrives during
compaction, revision CAS rejects the stale summary and preserves the new input.
Cancellation, stop confirmation, reclamation, and settlement are separate records.
Timeouts leave unknown outcomes intact. External NotFound also leaves the outcome
unknown when its scope or guarantee window is missing.

Exact replacement rejects zero or multiple matches, stale digests, binary or
non-UTF-8 content, empty matches, and exceeded limits, with a reason. A batch of
edits commits only if every edit succeeds. Each expected digest for the same file
is checked against its initial content, and old-text replacements are applied in
order to the staged content. Local state rejects symlinks, hard links, and
non-regular files. Storage failure yields no success response. Compaction checks
the entire initial ContextState and its revision and high-water mark. An
intervening append, incomplete reply, or summary with tool calls prevents the save.
Reopening a staged write leaves it Staged. Finalized artifacts reject replacement
or resealing for another completion.
