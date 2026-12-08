# 実行境界（基準設計§7.2）

| 手順/barrier | 先に保存するもの | 成功応答 / 復旧 |
|---|---|---|
| 1 受付 | request key+digest、実効設定、期限、session入力順 | commit後のみ受付。重複は元Run、別payloadはConflict |
| 2 所有権移管 | generation+lease、Run revision | commit後claim返却、その後get。古い読取を再利用しない |
| 3 照合 | 未完了operation・予約・失効・既存結果 | 新規判断前にlookup。結果不明を未実行とみなさない |
| 4 実行許可 | 現在policy、descriptor/account版、期限、共有枠 | 不許可は新規I/Oなし。model/tool/compaction/子/retry共通 |
| 5 I/O前intent | request全体、ID/digest、attempt、価格、全階層予約 | begin commit後のみmark_sent。mark_sent commit後のみI/O。送信と外部の原子transactionは仮定しない |
| 6 Record result | Result, external ID, usage, settlement and slot state | Identical duplicates are no-ops. On recording failure, use lookup before replay. Unknown usage retains the reservation. Recording a completed provider send releases the concurrency permits. |
| 7 checkpoint | protocol状態、公開履歴、operation cursor、context版 | CAS commit後次判断。結果保存済み/CP未保存なら台帳結果を再適用 |
| 8 確定 | 検証hash/入力版/設定版、安定completion ID、Run終端 | Finalizer後CAS。Artifact seal、Run、業務反映・配送は別receipt |

A worker can provide a shared `DispatchStop` through `Policy::dispatch_stop`.
Request it when drain starts, and use the same signal for the
`Runtime::drive_claimed` step predicate. When dispatch has committed and a stop
wins before invocation or managed body release, the store reopens the intent
under the current claim, preserves its reservation and frees its send slot.
The next claim resumes from the saved intent under the ordinary send fence.
For tracked HTTP, `ManagedSend::begin_body` orders first body release against
the stop request. An already released body follows the existing grace and
reconciliation path. Custom tracked adapters call `authorize_tracked` and
withhold the required first body frame unless `begin_body` succeeds.

NotFound再送は、同じscope・retention内の未実行保証がある場合だけ。同じrequest bytes、output cap、attempt、予約を再利用する。Lookup後に所有権・取消・deadline・認可を再検査する。古いowner更新はOwnershipLost。遅延外部応答は破棄せず現ownerのlookupへ収束させる。任意外部サービスのexactly-onceは保証しない。別Run間の効果key/digestは業務ownerが冪等処理し、runtimeの操作台帳とは別に検証する。

取消・期限後は新規送信を止める。lookup/record/settlement/cleanupは業務開始と別の継続経路。停止不能・未知料金・残diskは終端Runと独立して未完了を残す。保存失敗の注入はtransaction適用前に失敗させ、部分更新を残さない。MemoryStoreのclone共有はworker再生成を試験するだけでOS再起動を試験しない。

## Recovering an unknown model outcome

Use the saved result first. When an attempt has a retrievable provider response
ID, poll that response at intervals within the recovery deadline. Verify its
identity and usage before applying the result and settling the attempt. Pending
and transient retrieval failures keep the attempt and its reservation intact.
An authoritative proof that an attempt was unsent follows the existing
proven-unsent recovery contract.

If retrieval cannot resolve the outcome, the host may permit one additional
physical send for a model call without application side effects through
`Policy::allow_model_outcome_retry`, which defaults to false. A compaction
model call is eligible under the same policy. Use the same logical operation
and resume from its saved checkpoint. The additional send
requires a distinct attempt, an independent reservation against every ancestor
account, available capacity, time remaining, and a current uncancelled claim.
Every account in the chain must permit spending while the original attempt
remains unknown through `AccountPolicy::continue_with_unknown`. The original
attempt retains its reservation.

An outcome retry has a 120-second window measured from the first attempt,
capped by the absolute run deadline and the per-send timeout. This allows
for a 20-second first send, 60 seconds for lease takeover, a 20-second retry,
and 20 seconds for scheduling and persistence. A shorter run deadline leaves
less time for recovery. `RetryPolicy.max_elapsed` governs ordinary retries
authorized by a received failure.

Record the additional attempt and its send authorization durably so concurrent
resumes or a worker handoff cannot exceed the send limit. Fence result
application so the logical operation advances once. Late evidence for the
original attempt may settle its reservation without changing the result already
adopted for the logical operation.

Report a terminal outcome with the reason for stopping when the host has not
authorized another send, a budget or deadline prevents dispatch, cancellation
intervenes, or the additional send also has an unknown outcome. Keep unresolved
usage available for operator settlement after termination. When the additional
attempt cannot be reserved within the budget, report `BudgetReached`
(`budget_reached` in the service status) and keep the original attempt available
for usage lookup.

2b: copyの入力はWorkspaceSnapshot全体で固定する。回収mergeは現行snapshot完全一致と各file期待revisionの双方を検査し、write/deleteを1回commitする。保存済みデータを古いcopyで上書きしない。2dは[ExecutionBackend](execution.md)を追加。OS process backendと試験用FakeExecutionBackendを提供し、実隔離確認には実行環境制約がある。Artifact確定は現在のmanifest/hashとstore保存evidence・必要validator版をnamespace transactionで確認する。DataFinalizerのcompletion保存後、2aのRunStore.finalizeがRun終端を別に保存する。安定IDで再照会でき、業務owner反映の代わりにはしない。

## 検証不合格と修正（rt-3c）

検証の失敗結果は`passed=false`のreceiptと構造化diagnostics。`Validator::repairable`がseverity/codeを業務方針に照らして判定する。権限拒否・保存障害・receiptのhash/根拠版/構成版/検証器版不一致はErrorであり修正候補にしない。driverは最終候補でもreceiptを照合してから分類する。

修正可能なら、候補・失敗receipt・開始時刻・修正回数・次のprotocol状態・モデル入力へ追加する診断を一つのcheckpoint CASで保存してmachine waitに移る。実行slotは解放し、hostの通常の再pollで再開する。checkpoint失敗時は追加モデルを呼ばない。Worker再起動でも同じ修正番号のoperation keyを用い、送信済み呼出しは通常のlookup経路で照合する。修正結果は毎回Validatorへ戻し、古いreceiptを転用しない。

`RepairPolicy`の回数/経過時間上限はhostが供給し、既定はどちらもNone（回数上限を設けない方針）。無進展回数上限は既定Some(3)、用途ごとにNoneで無効化またはSome(N)で置換できる。RepairPolicy全体をcheckpointに固定し、再開時の差替えを拒否する。Runの予算・期限・取消・所有権・認可は常時適用する。経過時間上限は次のpoll開始時にも照合し、修正モデル呼出しのtimeoutにも反映する。候補での上限到達/修正不能は最新候補とreceiptを`last_validation`へ保存して理由付きFailed、予算/Run期限は既存の終端理由へ収束する。無料確定を許す口座でも追加LLMは`dispatch`の通常予約対象。保存障害・証跡不整合はErrorとしてhostへ返し、成功や修正待ちへ変換しない。

予約拒否Waitはstateを保存してdriveを返す。待機中にDB transaction・lock・実行slotを保持しない。hostは期限内に再pollし、同じ許可検査/全祖先予約を繰り返す。Shrinkは`max(接続先min_max_output_tokens, host min_output_budget_tokens)`を満たす予約枠だけを採用する。
