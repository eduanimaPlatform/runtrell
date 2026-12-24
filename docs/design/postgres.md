# PostgreSQL adapter (schema 12)

Phase seals are stored on the Run row. The seal transaction retires previous
attempt payloads under the Run lock, releases the old claim and slot, and queues
the handoff. Late observations and reclaimed execution rows are scrubbed in the
same transaction. Child admission uses the same parent lock and scopes identity
to the current phase. The seal and final completion check descendant state
under that parent lock before allowing the conversation to close. See [Intermediate finalization](completion.md#intermediate-finalization).

## Connection pools

Create pools passed to the PostgreSQL adapter or execution service with
`runtrell_postgres::pool_options()`, then apply the host's limits and connection
settings. The release hook discards sessions that still have an open or
failed transaction after pending SQLx work is flushed. The hook sends one
standalone PostgreSQL `DO` statement in PL/pgSQL. The pool role needs the default
`USAGE` privilege on that language. Keep the release hook and leave new
sessions idle after connection setup.

Standalone store transitions use their own transaction as the rollback
boundary. Host-supplied transactions retain an operation savepoint. Service
dispatch retains a savepoint per candidate so a rejected candidate releases
its locks and provisional writes before dispatch considers the next one.

## Service capacity waits

Schema 10 applies `0007_capacity_wait.sql` to add
`service_runs.capacity_scopes`. The service remembers the operation's
required permit scopes when an intent fails for capacity. The claim query
checks these scopes before ordering eligible work, so workers do not restore
blocked Runs on each scan. Permit allocation remains atomic and fences still
check the claim generation. Admission and permit releases send PostgreSQL
notifications on commit. Workers use a dedicated listener connection and
recheck the durable queue on a timer. The notification connection needs
PostgreSQL session affinity for `LISTEN`.

## Model outcome recovery

`PgStore::initialize` applies `0006_outcome_retry.sql` when provisioning the schema.
The migration adds `attempts.superseded_by_outcome_retry`, which records that a
separately reserved attempt can supply the logical result. The original attempt
remains available for reconciliation. Read-only `PgStore::connect` checks for
the column, so initialize the schema with an owner role before connecting
workers. Transcript erasure and phase handoff still require complete settlement
of the original attempt.

## Owner commands

`initialize` applies `0001.sql`, then the additive `0002_owner_receipts.sql` and
`0003_erasure.sql` in its
schema-initialization transaction. An owner
must initialize this extension before deploying the new adapter; read-only
`connect` requires `owner_receipts` and the Run `erasure` column and never installs them.

## Run erasure

The host-authorized `erase_run` locks the root and descendants in breadth-first
parent order. It validates terminal state, expired ownership, confirmed or
unneeded cleanup and settlement, settled attempts, and reclaimed execution
inventory before changing the tree. The first synchronous transaction marks
each Run `pending`, scrubs Run and attempt bodies, deletes late results and
reclaimed executions, and releases leftover lifetime slots and queue permits.
`pending` fences normal Run access and execution/late-result writers. The host's
complete idempotent `RunPayloadStore` then erases every tree member; only after
that succeeds does a second transaction mark them `done`. A failure leaves
`pending` for retry with the same complete backend set. See
[Run erasure](erasure.md) for the ownership boundary and retained accounting data.
The erasure role needs USAGE on the schema and SELECT on `schema_config` to
attach through `PgStore::connect`. Grant it SELECT and UPDATE on `runs`,
`attempts`, and `capacity_slots`, plus SELECT on `attempt_accounts`. It needs
SELECT and DELETE on `late_results`, `executions`, `slots`, and `queue_entries`,
and UPDATE(`key`) on `slots` to lock slot rows. Grant SELECT and UPDATE(`receipt`)
on `owner_receipts` and EXECUTE on `erase_receipt_payload(jsonb)` for redaction.
The trigger permits only the deterministic redaction for the matching
`pending` Run. Ordinary workers retain their SELECT/INSERT-only receipt
privileges.

`owner_receipts(key PRIMARY KEY, receipt JSONB)` stores causal evidence,
independent of subsequent Run state. The adapter INSERTs/SELECTs these rows and,
during Run erasure, redacts opaque SVG provider JSON from settlement receipts.
The UPDATE/DELETE trigger permits only the exact deterministic redaction while
the matching Run is `pending`; it rejects other rewrites, including identical values. Runtime owner
roles need SELECT and INSERT on this table, in addition to the Run, attempts,
accounts, session and slot privileges their transitions already require. Inspection
needs SELECT only; hosts must authorize tenant access. Do not grant receipt
DELETE/TRUNCATE to runtime roles. Grant UPDATE only to the trusted erasure role.
Schema administration remains a trusted
host responsibility, including retention (no receipt GC API is provided).

Both owner operations serialize by schema + command key using a transaction advisory
lock before reading the receipt, including an absent key. An existing receipt is
checked and returned without consulting or locking the current Run or accounts.
For a new key, the established session → Run → sorted budget account lock order
is retained, and outstanding operations and relevant slots are loaded under the
Run lock. Resume evaluates cancellation/revision/hold/claim/deadline/operations and
budget checks after acquiring those locks, then saves the effect and receipt in
that transaction. Other Runs/keys do not share a global owner lock.

`resume_held_in` and `settle_recovered_in` use the same transition as the standalone
methods. They release a savepoint on success, leaving outer COMMIT/ROLLBACK to the
host, so a host audit INSERT may commit with the runtime effect/receipt. Errors roll
back that savepoint. Standalone methods use READ COMMITTED; hosts using stronger
isolation must handle serialization errors/retry their outer transaction. Receipt
lookup after a crash does not imply the outer transaction committed until the
receipt is visible from an independent connection.

The attempt record stores model and compaction input as JSON text inside the
request column. Reading an attempt restores the input from that text so that
JSONB key ordering and numeric normalization cannot change bytes used by a
recovery proof.

Storage failure events are emitted at the PostgreSQL adapter boundary. Each event records a static operation identifier, a five-character SQLSTATE when available, an allowlisted failure class, and a generated correlation ID for that diagnostic event. The public storage errors carry no diagnostic payload; hosts must attach a safe request/run correlation field on the active tracing span when they need to group events across a request. The adapter does not log SQL text, bound values, database message or DETAIL, error Display/Debug output, connection strings, or input data.

`Error::TransientStorage` covers every `sqlx::Error::Io`, including name
resolution failures and unexpected EOF when a connection closes. It also covers
pool acquisition timeout and selected SQLSTATEs for connection loss or temporary
unavailability, lock unavailability, serialization failure, and deadlock.
`Error::Storage` covers permanent or unclassified failures, including a closed
pool, configuration, TLS, protocol and decode errors, and constraint violations.
The service worker keeps polling after transient claim acquisition failures and
returns permanent failures to the host. Lease renewal retries transient failures
with a short backoff bounded by the last confirmed lease deadline, including time
spent waiting on storage. A successful renewal updates that deadline. At expiry
the worker drops the handler future and makes no further renewal attempt.
Takeover uses the persisted lease expiry, which can be later if renewal committed
without confirmation. PostgreSQL preserves pending reconciliation and capacity
accounting across the fenced takeover.
A permanent storage error during renewal stops the handler and is returned to
the host. For other writes, classify replay safety
separately and look up the stable operation identity when the outcome is unknown.

The ERROR event target is `runtrell_postgres::storage`, with the fixed message `storage failure` and fields `operation`, `sqlstate` (empty when unavailable), `class`, and `correlation_id` (UUID). Classes are limited to `constraint`, `data_exception`, `transaction`, `connection`, `database`, `pool`, `configuration`, `decode`, `serialization`, and `conversion`.

The host owns the `PgPool` and tracing subscriber. It must disable sqlx statement logging on its connection options and filter out sqlx's own log targets from ordinary logs; those upstream events can contain SQL or PostgreSQL NOTICE text outside this adapter's control. Keep `runtrell_postgres::storage` enabled. No dynamic identifiers or request values may be passed as adapter operation names.

For example, a `tracing_subscriber::filter::Targets` filter can set `sqlx` to `LevelFilter::OFF` while enabling `runtrell_postgres::storage` at `LevelFilter::ERROR`. The `sqlx` target prefix covers query and `sqlx::postgres::notice` events. `storage_canary_host_filter_suppresses_sqlx_query_and_notice` exercises this at a TRACE default level with both canary SQL and a PostgreSQL warning.

Provision database schema version 12 in an empty schema. The Run and checkpoint wire schema remains version 1.

Call `PgStore::initialize` with a schema owner role to apply migrations, store
the capacity configuration and seed shared permits in one transaction. To
change capacity on an existing schema of the same version, stop processes
using the old configuration and call `initialize` with the new settings. Then
attach all processes with the new settings. Held permits count against the new
limit until released by their normal lifecycle. Parked capacity waits are
eligible to retry with the new settings.

Schema names use ASCII letters, digits and underscores, begin with a letter
or underscore, have at most 63 bytes and cannot begin with `pg_`. The adapter
validates and quotes identifiers and binds values. The host supplies the pool
and manages the PostgreSQL deployment.

Schema 11 adds the nullable `runs.settlement_retry` record. A terminal
Run with outstanding settlement is immediately eligible for its first recovery
claim. Each such claim records the earliest time of the next claim and doubles
the interval, starting at 4 seconds and capped at 120 seconds. A live lease
still takes precedence. The PostgreSQL service scheduler skips these Runs
until they are due. An embedded host can pass its Unix millisecond clock to
`PgStore::recovery_candidates(now)`. A direct claim made before the stored time
returns `Error::Pending("terminal settlement")`. When all operations settle,
the store clears the retry record. Operation reservations, lookup evidence,
and owner-authorized settlement retain their existing lifecycle.

## 接続専用入口（connect）と必要権限

`connect(pool, schema, capacity)` verifies schema version 12 and matching
capacity in `schema_config`. It checks for the required tables and columns
through the PostgreSQL catalog. A missing required table or column returns
`NotFound`. Initialize version 12 in a fresh schema.

| 状況 | 結果 |
|---|---|
| schemaまたはtable、`schema_config`行が無い | `NotFound` |
| schemaへのUSAGE、または`schema_config`のSELECTが無い | `PermissionDenied` |
| version differs from 11 | `Unsupported("postgres schema")` |
| 渡したCapacityが保存済みと異なる | `Conflict` |
| schema識別子が不正 | `Invalid`（SQL実行前） |

connect自体に必要な権限は次の2つだけで、CREATE・ALTER・ownership・superuserは不要。

- 対象schemaへの`USAGE`
- `<schema>.schema_config`への`SELECT`

接続後のstoreでoperationを呼ぶには、そのoperationが触れるtableへの権限が別に要る（例: `get`は`runs`のSELECT、書込み系は該当tableのINSERT/UPDATE、permit取得は`capacity_slots`のSELECT/INSERT/UPDATE）。たとえばpermit取得は、tenant/Run scopeを遅延seedするため`capacity_slots`へのINSERTを伴う。operatorコマンドは、使うoperationに必要なtable権限だけを専用roleへ付与し、広域のDELETEやschema所有権を渡さない。`tests/connect.rs`が、ownerで`initialize`した後にCREATE/ALTER/所有権の無い専用LOGIN roleで`connect`でき、`schema_config`・capacity・DDLが接続前後で不変であること、各種不一致が拒否されることを実PostgreSQLで検証する。

## schemaと検索範囲

| table | 正本とindex |
|---|---|
| executions | 所有Run/operationの複合PK、固定request/Workspace入力JSONB、numeric revision、取消要求、最新観測、資源別条件/receipt JSONB、回収済み判定。未回収行の部分index |
| schema_config | 不変のversion/Capacity。通常の更新ではlockしない |
| runs | 受付入力request_spec（親期限適用前）と実効spec、Run単位のrevision・generation・owner/lease・checkpoint・終端/停止/回収/精算/配送状態・receipt。PK tenant/id、受付unique tenant/principal/request_key、親検索、session未完了sequenceのindex |
| sessions | 衝突しないtenant/session key、受付sequence、context_revision |
| attempts | 安定attempt ID、request/intent、送信世代/回数、result、external ID、usage観測、unsettled_result。Run/操作key/attempt unique、Runへの直接FK、Run未精算index。論理操作keyと有料attemptは区別する |
| budget_accounts | 親口座、上限・予約・実費の各Amount、unknown件数、exhausted、tokens/costそれぞれの警告配送済み閾値 |
| attempt_accounts | One attribution row per distinct reserved account, including the Run account, selected shared accounts, and all their ancestors. The composite primary key and foreign keys preserve the association, and the account index supports account-level lookup. |
| budget_entries (view) | Joins attribution rows with attempts to report reserved amounts, usage, and settlement state. Read current balances from `budget_accounts`. |

Unreleased attempts carry their reservation generation and fixed preparation
limit in `attempts.body_admission`. The first body release and zero-usage
settlement use the same Run and attempt locks. An expiry sweep rechecks eligible
rows under those locks before returning account reservations and slot permits.
Claim takeover and service handoff also settle unreleased attempts under the
Run lock.
| slots | 保持key/kind/tenant/Run。key unique、Run/kind検索index |
| capacity_slots | scope/ordinalごとの有限permitとholder。global・tenant・Runのkind別、queueのglobal・tenant別。空きpermitの部分index、holder検索index |
| queue_entries | 安定key、挿入順sequence、tenant、優先度、deadline。tenant/優先度/順序とdeadlineのindex |
| queue_tenants / queue_policy | tenant候補、前回tenantと優先連続数。dispatch順序だけの小さな正本 |
| late_results | attempt/旧世代/worker/digestのappend-only観測、時刻、元result |
| attempts.recovery | owner settlement（`settle_recovered`）の監査: 旧usage・価格根拠・新usage・額・時刻（JSONB、無ければNULL）。既存runtimeへは`initialize`が列だけを追加する（lockは列が無い時だけ） |
| attempts.superseded_by_outcome_retry | Separates settlement of an unknown attempt from selection of the logical result. |

単一の`records(kind,key,data)`台帳は廃止する。revision、generation、sequence、時刻、状態などをentityごとの列に分け、spec・checkpoint・message・request・result・Amountなどの構造化値にはJSONBを使う。tenant、受付key、session、親、ownerの検索列は同じ正本からのgenerated列であり、二重書込みしない。

Updates are scoped to the target Run. Dispatch and observation read the target
attempt. Reservation reads the attempts for the logical operation. Recording
results reads the target and the Run's unsettled attempts. Finalization and
listing read the Run's attempts. Budget updates read the accounts participating
in the transition. Session checks read the session and at most one earlier
unfinished Run. Cancellation propagation reads the target subtree.
`queue_len`, `slot_count`, and `recovery_candidates` explicitly query across Runs.

## lock順序

1. 受付identityだけのadvisory lock（start/admit_child）。
2. 該当session行（sessionの新規業務/確定）。子受付は親/子のsessionをID昇順で先にlockする。
3. 対象Run行を`FOR UPDATE`。取消・期限/予算終端およびフェーズ付き親の非成功終端の伝播は親から子へlockし、各親のlock取得後に子を検索する。子受付も親行をlockするので、検索中に子孫が抜け落ちない。
4. Lock the participating budget accounts with one `SELECT … FOR UPDATE` in
   ascending account ID order. New reservations expand account chains through
   immutable parent links. Settlement uses the account IDs stored on the attempts.
5. 更新対象slot/queue、容量permit。slotの直接操作はslot keyだけのadvisory lockも使う。

checkpoint/renewは口座・容量のlockを取らない。全Run共通の更新lockは存在しない。schemaのadvisory lockは`initialize`のDDL初期化時だけ使う。connectはlockしない。

Capacity allocation takes free permits in global, tenant, and Run order using
`FOR UPDATE SKIP LOCKED`. If it finds none, it waits up to the lock timeout
of five seconds for a locked free permit. If none is available after waiting,
allocation returns `Backpressure`. SQL and timeout failures follow the
classification above. Failed updates roll back partial allocations before
returning. Allocation does not wait for occupied permits or shared counters.
Initialization creates the global permits. Tenant and Run permits are created
only for the required scope. Release locks the holder's permits in scope and
ordinal order. Lease expiration alone does not release permits.

queueの期限切れentryと通常entryは`FOR UPDATE SKIP LOCKED`で選ぶ。既存契約のtenant round-robinと**tenantをまたぐ**優先連続数を厳密に保つため、通常dispatchには専用の`queue_policy`行を使う。これも`SKIP LOCKED`で取得し、他dispatcherが保持中なら待たずNoneを返す。host workerは一時的な候補なしとしてpollする。**queueの順序決定だけは短いtransactionで一つずつ行う**。Run更新・受付・予算・slot操作はこの行を取得せず、全Runのstore処理を直列化しない。entryを別transactionが保持中でも、空いている別entryを取得できる。

## transactionと保存barrier

| 境界 | 同じtransactionで確定するもの |
|---|---|
| 受付 | request同値照合、Run、session sequence、有限queueとpermit |
| 子受付 | 親claimのfence、固定入力spec同値照合、新規作成時の取消/終端/絶対期限/session/tenant/口座の検査、子Run/queue/permit、ChildRun slot、親操作のAccepted結果（child Run ID）。同じtransaction内でstartの遷移を再使用し、外部送信はしない |
| claim | owner/generation/lease、Run revision、active slotとqueue除去 |
| renew | Run行のlock下で現行owner/generation/expiryを検査し、ownerのlease_untilだけを延長。同じclaimのphase sealによる解放を確認できれば`Released`を返す。いずれもRun revisionを維持 |
| begin | 現owner/取消/期限/session、全祖先予約、attempt intent、帰属参照、kind別slot |
| mark_pending_send | 現ownerと新規業務のfence、送信世代/回数、再送保証の世代/scope/期限 |
| 結果 | 同値二重精算no-op/異値拒否、result/usage、全祖先の精算・unknown、slot解放、配送状態 |
| wait | Waitingの保存と親の実行用Run slot/permit解放。ChildRun/有料operationのslot・未精算予約は保持 |
| checkpoint | schema検査、Run revision CAS、履歴/cursor |
| finalize | 未確定操作・予算・receipt/hash/根拠/設定/検証器版、session context、completion/出力/Run終端 |
| 取消/回収 | 子孫伝播、queue除去、取消/停止/cleanupの独立状態。未精算予約は保持 |

親Policyの認可もtransaction外で行う。admit_childの新規受付と既存要求の再照会を分け、取消し・期限後の精算はowner fenceで継続する。フェーズ付きの親では開いているフェーズに限り新規受付・再照会が可能。祖先Sessionと同じSessionを子が使用する受付は拒否する。祖先のSession/親関係は不変なので参照だけを取得し、逆順の祖先Run lockは追加しない。

Database transactions close before external model or tool I/O.
`synchronous_commit=on` requires WAL flush before a successful write response.
Use the stable operation identity to look up the outcome of an ambiguous
connection or COMMIT failure. The store does not automatically replay writes.
Updates use a five-second lock timeout and a 30-second statement timeout.
Disk loss, asynchronous failover and exactly-once effects against arbitrary
external APIs remain outside the storage contract.

古いownerのrecord/observe_resultは`late_results`へ耐久保存した後OwnershipLostを返し、残高・slot・成功状態に反映しない。現ownerが照合する。終端Runも残存slot・未完了cleanup/精算から再発見する。

`observe_result`で現ownerのfenceとRun/attempt帰属を検証して保存した完全なApplied/Failedは、driverのdispatch/reconcileがlookupより先に再利用する。十分性は保存されたrequestのprice・quantityとusageから判定し、欠測を0とはしない。不正なusage観測も精算根拠にはせず保持し、後から正しいlookup結果で補える。完全な保存結果は異値observe/recordで置換できず、proven_unsent/mark_pending_sendによる再送も拒否する。現在のclaimと認可を再検証したrecordだけが全祖先を一回精算する。旧ownerのlate_resultsはこの経路に含めない。DBとControlStoreは信頼境界内であり、DB管理者の直接改ざんの検出は保証しない。

The settled result is authoritative. Settlement clears redundant usage
observations and unsettled results. Pending attempts retain partial evidence
across later unknown or accepted observations. The host controls late-result
retention. The `attempt_accounts` rows are inserted in the reservation transaction
for the effective account set and remain through send, recovery, and settlement.
Only the admission of an attempt that its worker released unsent may replace
them, when the shared account selection differs; workers need DELETE on
`attempt_accounts` for that.
Their foreign keys prevent removing referenced attempts or accounts. The Run
and parent-account foreign keys also remain in force. The API keeps the Run
account and account parents fixed. Use `account` or `lock_account_in` for
current balances.
`budget_entries` can report `settled = true` with SQL `NULL` usage for an
unconfirmed attempt settled at its reservation. For reconciliation, attribute
the original reserved tokens, cost, and quantities to each saved account as
used. The view records the absence of a provider usage receipt.

## 検証と性能計測

Memory/Pg共通51件ずつと既存Pg固有17件を維持する。追加6件は独立Run行lock、独立口座/permit lock、48 Runの共有祖先予約、16 Workerのqueue取り出し、throughput、再open後の巡回/優先順序を検証する（旧schema拒否の試験は旧形式検出を持たない方針により削除）。

計測は専用DB `127.0.0.1:55433`、PostgreSQL 18.6、24 Runのrenewを各20回、合計480更新、concurrency=1/8/24で行う。値は当該環境の参考値でありSLO判定は行わない。巨大台帳の長期運用・DB kill/disk障害・非同期failoverは未検証。permit行数は設定容量と利用scope数に比例し、空いたtenant/Run用permit行のGCは今回実装しない。

### 2026-10-25の最終結果

指定DBでMemory/Pg共通102件（51件ずつ、89.03秒）・Pg固有24件が全件成功。workspace全体は609 passed / 0 failed / 1 ignored。ignoreは並行2d側の実隔離ホストを要する1件で、Pgにはignoreなし。build/clippy/fmt/hashes/package --list --allow-dirtyも成功。hashesは87採用ファイルのheaderとbaselineを検証し、RIG_SNAPSHOT未設定のため上流原本hashの再照合は0件。packageのmetadata未記載warningは残る。

48 Runを同時に予約させ、20件成功・28件ReservationDenied、共有上限400/400を維持した。独立Run行を別transactionが保持していても別tenantのrenewが1秒以内に成功し、独立口座/占有global permitの保持中にも別tenantのbeginが1秒以内に成功した。16 Workerによる64 queue entryの取り出しは64 unique・重複0・残件0。

throughput試験だけを選択した実行（24 Run、各20 renew、各条件480件）の結果：

| concurrency | 件数 | 所要時間 ms | 更新/秒 |
|---:|---:|---:|---:|
| 1 | 480 | 3567.939 | 134.53 |
| 8 | 480 | 1025.180 | 468.21 |
| 24 | 480 | 596.839 | 804.24 |

他テストと共走する全Pg試験実行の値とは区別する。プロセス全体やDBの他負荷まで隔離したbenchmarkではなく、SLOの達成判定や本番性能の保証はしない。試験結果は上表の範囲に限定する。

## 2e：耐久ExecutionLedger

PgStoreはExecutionLedgerを実装し、`0001.sql`で`executions`を作成する。台帳はRunStore/OperationStoreと別の保存境界であり、外部取得前にintentのCOMMITを待つ。通常のSandbox受付・予約後のintent未保存は、既存operationから同じidentityで再照合する。台帳のCOMMITは業務成功や費用精算のreceiptではない。

ownerとcontext_operation、requestは不変。tenant/run_idはownerのgenerated列で検索し、全体records復元はしない。insertは同じPKの要求同値だけ冪等に返す。CASは対象行だけをFOR UPDATEし、Memoryと共通のExecutionRecord::advanceでrevision・取消・観測・資源条件/receiptを検証する。reclaimed列は同じtransactionでresourcesから算出し、pending()は未回収部分indexを使える管理検索とする。各資源の解放条件と確認はresources、証拠となる最新backend観測/費用はobservationに保存する。取消だけでは解放しない。

Ledger writes use `synchronous_commit=on`, a five-second lock timeout and a
30-second statement timeout. SQL failures and unknown COMMIT outcomes return
classified storage errors. Look up the result using the original identity.
The SQL fault-injection hook also applies to ledger inserts and CAS writes.
The ledger is an independent host contract without foreign keys to Runs or
attempts. The host binds the Run and operation and must authorize the claim
separately from ledger operations.

Memory/Pgに同一6件の契約suiteを適用する（固定入力/identity、CAS/取消/条件、資源別receipt、client再生成後の回収/冪等性、registry全喪失、dispatch再生成後の同値照合/予約精算）。Pg追加試験ではinsert/CASのSQL失敗rollbackと2client同時CASの一勝一敗を確認する。backend再識別の境界は[execution](execution.md)を参照。PgStoreを作り直してもProcessBackendのmemory registryを復元することはできない。

## 予算・受付方針

PostgreSQL stores account policy, extra quantity reservations and usage, and
delivered warnings in JSONB columns on `budget_accounts`. A new reservation
locks the Run and selected shared account chains in account ID order, then
saves the effective set in `attempt_accounts` with the intent and balances.
It checks any selection window after acquiring account and capacity locks and
commits the checked timestamp with the attempt. Release and settlement lock the stored accounts in the same order. Successful
replacement settlement can also lock the original attempt's accounts.
Run policy lives in the spec. Priority and fairness weight live in
`queue_entries.scheduling`. The scheduler uses the same `budget::queue_index`
as the memory store. Provision schema 12 in an empty namespace.

## Host-owned transaction

`lock_account_in`、`start_in`、`admit_child_in`、`create_account_in`、`create_account_with_policy_in`、`terminate_in`、
`finalize_in` は `&mut sqlx::Transaction<'_, Postgres>` に参加する公開 API。
`start_in` は RunSpec.account で既存口座を指定でき、RunSpec.parent で親子関係を
指定する。独立した後続 Run も同じ口座を共有できる。受付の同 key・同内容は
同じ Run を返し、異内容は Conflict。親の期限適用前の受付内容（request_spec）を保存・比較し、元の child spec を再実行できる。
`admit_child_in(tx, claim, operation_key, spec, now)` は通常の子受付と同じ親fence・固定入力spec照合・slot・親操作保存を一つのsavepoint内で行う。固定入力のdigestは親のChildRun操作、実効受付specは子のrequest_specへ保存する。受付identityは親Run ID・保存用操作key・元request_keyのJSON tupleで分離する。フェーズ付きの親では保存用操作keyにフェーズを含める。
通常の trait API と同じ遷移・lock・保存処理を使い、hook/callback は持たない。

host は同じ transaction で独自の SQL を実行し、最後に commit/rollback する。
各 API の成功は未 commit の staged write であり、耐久成功ではない。
API は savepoint を使い、失敗時はその呼出しの部分更新を戻す。host は一連の
処理のどれかが失敗したら外側も rollback する。外側の rollback では口座・Run・
queue/permit がすべて消え、予約や外部 I/O は開始しない。
`terminate_in` は成功以外の終端、`finalize_in` は検証済み成功の既存条件を守る。

同じ database/namespace の初期化済み store と通常の READ COMMITTED transaction
を使う。transaction 全体で既存の lock 順序を守り、SQL の待機は有限とする。
API は synchronous_commit=on、lock_timeout=5s、statement_timeout=30s を設定する。
host は commit 前にこれらを弱めず、外部 I/O 中は transaction を保持しない。

`lock_account_in(tx, tenant, id)` は同じ transaction で対象口座と全祖先を口座ID昇順に FOR UPDATE し、対象の Account（tenant・保存された明示的 policy・limit・現在残高）を返す。対象 tenant の不一致は PermissionDenied、不在は NotFound。policy や上限を既定値へ置換しない。lock は外側の commit/rollback まで保持する。

既存 Run を変更する transaction は上記の session → Run → 口座順を守る。既存 Run の finalize_in 等より先に口座を lock しない。口座を先に lock して後続 start_in を行う場合は、既存 Run の親・session を取得しない独立 Run の受付に限定する。同じ transaction 内の未 commit 新規口座・Run は使用できる。複数の独立した口座階層を逆順で追加 lock しない。

子受付の停止境界は`child_restart_across_processes`で検証する。試験adapterが通常のspawn_child/admit_child_inを呼び、子・親操作・queue/slotの未commit書込み後に外側transactionを保持して別OS processからSIGKILLする。DBの親行lock取得をrollback完了の同期証拠とし、部分的な残存がないことを検査する。commit後・応答前、子正常完了後・親join/採用/精算前でもkillし、独立process/poolで同じchild ID・保存completion・一回の親確定と親子の有料精算に収束する。sleepやtimeout延長を同期点には使わない。

## 試験DB回収のローカル検証（2026-10-27）

所有境界・起動・回収・環境別設定と正式18コマンドは[README](../../README.md#local-validation)を参照。
基準は `cb9b22c`、Rust 1.98.0、PostgreSQL 18、ローカル `/dev/shm=1 GiB`。
試験環境の runner を追加し、ライブラリの schema／pool close と再開処理は変更していない。
正式18コマンドはすべて成功し、test 2コマンドの追加反復を含む20実行が終了コード0。
runnerの最終修正後にfmtとworkspace clippyの既定・featuresを再実行し、いずれも成功した。

workspace test を既定→features→既定→featuresの順に実行した実測値：

| 終了時点 | maintenance DBのschema数 | 全client接続数（観測用接続含む） | 所有suite DB残留 | libtest成功／失敗／ignored |
|---|---:|---:|---:|---|
| 開始前 | 323 | 1 | 0 | — |
| 既定1回目 | 325 | 18 | 0 | 816 / 0 / 12 |
| features 1回目 | 324 | 9 | 0 | 881 / 0 / 13 |
| 既定2回目 | 323 | 1 | 0 | 816 / 0 / 12 |
| features 2回目 | 323 | 9 | 0 | 881 / 0 / 13 |

共有サーバーの別jobが同時に動作しており、全schema／接続数にはその変動を含む。
suite終了後の所有DBは各回0で、そのDBへの残留接続も0。開始時のschema名一覧は保持され、
全体の増減をrunnerの資源増加・削除へ帰属していない。containerは11→11、volumeは34→34で
一覧も同一。このrunnerが作成・削除したcontainer／volumeは0。
成功数はlibtest出力の集計で、子processの報告やfeature別の重複を含む。
1組1,697、2組3,394を独立した試験数・保証数としない。uniqueな試験identityの総数は未集計。
ignoredは通常suiteで実行していない隔離試験等であり、成功件数へ含めない。

別途、正常終了・通常失敗・SIGABRTを各2回実行し、各回の所有DBを回収した。
Rust panicは終了コード101を返し、当該DB残留0を確認した。
管理runnerのみSIGKILLした後は生存中の子のDBを保護し、子もSIGKILLした後の次回実行で
回収した。並行suite、同prefixでも所有記録のないDB、異なるendpointのintentは保持した。
DB作成後comment前の停止相当（完全なintent＋未comment DB）は回収し、
DB作成前の停止相当（intentのみ）も回収した。実際の電源断・Postgres自体の再起動ではない。

生ログ・probe source・snapshotはローカル `target/rt-db-validation/` に保存し、保持期限は
2026-11-03とする。確認後にこのdirectoryだけを削除する。失敗DBを証拠目的では保存しない。
SIGKILLからの回収に必要な `target/test-db-intents/` はこのログdirectoryと別であり、
回収前に削除しない。Hosted CI、実Linux／macOS隔離試験の追加実行はこの記録の対象外。

### runner 自身の回帰試験

上記は当時の手動 probe の記録であり、example 内の所有判定テストが通常の
`cargo test --workspace` で実行された証拠ではない。CI は runner の事前 build 後に
`cargo test -p runtrell-postgres --locked --example test_db_runner` を明示実行する。
対象は [runner の試験 module](../../crates/runtrell-postgres/examples/test_db_runner/tests.rs)。
他の実装の試験結果はこの表の証拠に含めない。

| 振る舞い | 実行する test 名と検査内容 |
|---|---|
| 所有印の厳密な形式 | `accepts_only_exact_ownership_marker`：完全一致・異なる形式の拒否 |
| 相対 target directory の入口 | `entrypoint_resolves_relative_target_from_crate_directory`：Cargo と同じ crate 作業ディレクトリから root 相対の target を解決。DB を使わない入口の probe |
| 親 SIGKILL、子の生存中、次回回収 | `live_child_survives_other_runner_then_sigkill_is_reclaimed`：実 runner を kill、子の生存中は別 runner が保持、子の終了後に DB と intent を回収 |
| CREATE と COMMENT の間 | `creation_gap_requires_lock_and_exact_intent`：同じ作成手順の未 comment DB を用意、作成 lock 保持中と intent 不一致では保持、lock 解放後に完全一致で回収。実際の電源断ではない |
| 通常失敗、cleanup 失敗、利用中接続 | `ordinary_failure_cleans_up_but_active_connection_reports_cleanup_failure`：子の終了コード 37 を保持して回収、専用接続が残る間は cleanup エラーと DB 保持、自分の接続を閉じた後に次回回収 |
| 異なる印、他の owner role | `foreign_marker_and_other_owner_are_preserved`：自作の専用 DB と role を用意し、回収関数と実 runner の両方で保持を検査。その fixture だけを試験終了時に削除 |

DB 試験は module 内で直列化し、子 runner では Cargo を起動しない。事前 build と
Unix／`CARGO_TARGET_DIR` の実行条件は [README](../../README.md#local-validation) を参照。
名前・comment は fixture の識別情報であり、権限や本番判定の代用ではない。
接続先・owner・advisory lock・process 生存・利用中接続・intent の照合を維持し、
強制切断・FORCE DROP・回収範囲の拡大は加えていない。

相対 `CARGO_TARGET_DIR` では Cargo が test を crate ディレクトリから起動するため、
従来の入口が build 済み runner を見失う不整合を fresh checkout で再現した。
入口で repository root 基準へ解決する修正と上記の回帰試験を追加した。

ローカル再検証（2026-10-27、基準 HEAD `4331b3a` の未 commit tree）：macOS、
Rust 1.98.0、使い捨て PostgreSQL 18.6、`CARGO_INCREMENTAL=0`、固定 Rig snapshot で
正式18コマンドと上記の明示実行がすべて終了コード0。明示実行は6 passed／0 failed／
0 ignored。fresh checkout でも文書の build 順序を通し、絶対・相対 `CARGO_TARGET_DIR`
の双方で6件成功した。未 build 時は説明付きで失敗し、別経路へ fallback しない。
入口の回帰試験は旧 script で失敗し、修正版で成功した。
終了時の suite DB・専用 role・intent 残留は0、maintenance DBの既存schema一覧は保持。
生ログは `target/rt-run-validation/`（保持期限2026-11-03）。Hosted CI と Linux での
追加試験実行は未確認であり、ローカル成功をその代わりにはしない。commit・push は未実施。

## Shared allowance ledger

`allowance_periods` stores the initial quantity and consumption for each
provider allowance, opaque scope and billing period. `allowance_receipts`
stores the amount allocated per receipt. All consumption of a period locks its
row and commits the balance and receipt together. For certified provider
settlement, the transaction locks the Run and budget accounts before debiting
the allowance, then commits the new receipt with the attempt and account
settlement. The runtime role needs SELECT and INSERT on both tables and UPDATE on `allowance_periods`.

## Execution-service dispatch

`PgStore::start_service_in` registers service work in the host's admission
transaction. Pass the authenticated request source and namespace the existing
request key by source. A worker can claim registered Runs, including automatically
registered children. Use `PgStore::start_in` for applications that drive their
own Runs through the embedded runtime.

Start `run_worker` with a bounded control pool and give its handlers a separate
bounded pool. Use the same Unix-millisecond clock as the runtime. A wake
notification prompts a scan. Periodic scans also recover work when a notification
is missed or an owner expires. Grant the dispatch role sequence usage on
`service_runs_position_seq` for updating the rotation order. A handler should
reopen the shared state, apply its
authorization policy and use `Runtime::drive_claimed` for runtime steps. Return a
`WorkerYield` only after checkpoint and workspace changes are durable and any
outstanding external effects are recoverable. Acquire a `WorkerResources` permit
for each memory-intensive stage and retain it until the stage actually ends.

## Service benchmark

On Linux, start an isolated PostgreSQL 18 server with
`shared_preload_libraries=pg_stat_statements`. Use a disposable database whose
role can install the extension. Build the release test and run it with one
available CPU (CPU 0 in this example).

```sh
cargo test --release -p runtrell-postgres --locked --test service_queue --no-run
RUNTRELL_TEST_DATABASE_URL=postgres://localhost/runtrell_bench \
  taskset -c 0 cargo test --release -p runtrell-postgres --locked --test service_queue \
  --config 'target."cfg(unix)".runner=["env"]' -- \
  --exact benchmark::postgres_service_benchmark --ignored --nocapture
```

The default workload is 64 admitted Runs, one worker, a 100 ms fake model
delay, a three-second lease, and one settled model operation per Run. Set `RUNTRELL_BENCH_RUNS` to
change the workload. The timed window includes claims, lease renewal, model
dispatch and settlement, completion, and worker handoff. The control pool has
two connections and the handler pool has eight. Report several samples.

To measure wire round trips, pass the emitted test executable to
`cargo run -p xtask --locked -- postgres-round-trips /absolute/path/to/service_queue-HASH`.
Use a disposable PostgreSQL URL with host `127.0.0.1`. This measures the
server's `ReadyForQuery` replies for worker connections between counter
snapshots. It includes driver exchanges such as prepares and checkout pings.
Use the direct benchmark for timing comparisons since the proxy adds latency.

`pg_stat_statements` measures database SQL calls. The WAL delta covers the disposable cluster, so keep other traffic off it. Final
state and checkpoint sizes report stored payloads. SQLx acquire time includes
waiting for an available connection and its checkout checks. Worker CPU time
comes from the Linux scheduler for the single current-thread Tokio runtime.
