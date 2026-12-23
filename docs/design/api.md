# Runtrell API (control schema 1, data schema 4)

依存は host → `runtrell` → `runtrell-protocol`。fake host → `runtrell-testkit` → `runtrell`。新規コードはApache-2.0。crate名は実行機構、判断protocol、試験接続の責務を示す作業名で、registry名の取得を意味しない。protocolの型はruntime APIで再exportしない。

公開Rust型・traitの正本は `crates/runtrell/src/api.rs`。RunSpecはtenant、principal、重複request key、入力/目的、共有account、親、任意sessionと期待context版、根拠版、設定版、任意deadlineを固定する。RunHandleはtenant付きID。ToolContextは信頼済みdriverがclaimと固定descriptorから作る。model/toolが操作IDや権限を選び直さない。

`ControlStore` combines Run, operation, budget, and scheduling contracts.
`OperationStore::begin` checks the owner, cancellation, deadline, and account
policies, then commits the [budget reservation](budget.md) and intent atomically.
The driver uses `begin_with` to supply a nonblocking runtime clock, an optional
selection window, and model quote inputs for Shrink. A host selection is returned
as `SharedBudgetSelection` and applies to a new attempt. The store samples the
clock with admission locks held and saves the timestamp with the attempt.
`record` commits the operation result and any settlement against the saved
accounts atomically. Store adapters must preserve these transaction boundaries.

`RunStore::admit_child(claim, operation_key, spec, now)` は親のowner/generation/leaseをfenceし、固定spec照合、子Runとqueue、ChildRun slot、親操作への子Run IDの保存を一つの原子操作で確定する。Memoryは一つのlock、PostgreSQLは一つのtransactionを使う。同じ親・操作key・tenantと固定specは同じ子を返し、口座・configを含む入力specの相違はConflict。再呼出しも現在の親claimを必要とする。新規作成は非終端・未取消し・絶対期限・tenant・口座・sessionを追加検査する。フェーズ付きの親では操作keyを現在のフェーズのみに解決し、精算済みの子も開いているフェーズ内でだけ再取得する。フェーズなしの親では既存の同一要求を取消し・期限後も返す。異内容はConflictとする。

`spawn_child` は現在のpolicyを検査してadmit_childを呼ぶ。受付時に親の口座と短い方の期限を継承し、親と操作keyで子の受付identityを分離する。呼出し時のspecのdigestを親操作に固定保存するため、継承で同じ実効値になる変更もConflictとなる。ChildRunは外部Provider操作ではなく、dispatch/mark_pending_send/lookupによる送信・Unknown・再送を使わない。OperationStore::beginはChildRunをInvalidで拒否し、汎用dispatchへ渡しても外部adapter/lookupを呼ばない。確定した子Run IDを使って待機し、子の終端・停止/cleanup確認・費用精算がそろってから、受付操作のゼロ費用精算でChildRun slotを一回解放する。子の有料attemptは通常どおり予約・精算する。外部ProviderのUnknown契約は変わらない。

`Runtime::join_child(claim, operation_key)` は子の保存済みRunRecord（終端理由・出力・receipt・completionを含む）を返す。受付のAcceptedや親側のAppliedは子の成功を意味しない。Failed/Cancelled/DeadlineReached/OutcomeUnknownを成功へ変換せず、hostが返された状態と出力を採用する。子が非終端、未精算、停止/cleanup未確認ならPendingとし、親を標準Waitingへ保存する。waitは親の実行用Run slotだけを同じtransactionで解放し、ChildRunと有料operationの寿命slotは保持する。driveも未精算ChildRunがある間はモデルを呼ばず同じ待機へ戻る。Workerはqueueから子をclaim/driveし、終端後に親のjoin/driveを再開する。Run/Model/Tool/ChildRun各1・queue1・逐次Workerで進行できる。Waitingをpollするhostは現在claimをrenewするか、失効後に再claimする。

親子関係と共有口座はSession順序と独立である。子はSessionを継承せず、明示する場合も祖先Runと同じSessionはInvalidとして受付前に拒否する。子の成功が親の会話Sessionのcontext_revisionを進めることはない。

認可位置：Agent/hostの標準起動口はRuntime::spawn_childであり、親の現在claimを読んだ後、Policy::authorize(parent, "child", "child")を**transaction開始前**に実行する。既存要求の再利用にもこの認可を省略しない。フェーズ付きの親では `spawn_child` と `join_child` に同じ論理keyを渡す。低水準の `operation` は保存用keyで検索する。join/reconcileは親のPolicyによる"reconcile"、取消しは"cancel"を再検査する。store transactionはowner/generation/lease・保存済み親/spec/tenant/口座・状態/絶対期限・Sessionの整合性を検査し、Policy/RPC/LLM/toolを呼ばない。Policyは短い同期callbackであり、外部認可が必要なhostはDB lockを取る前に接続・認可を済ませる。フェーズ付きの親への子受付は直接の `start` で行えない。RunStore/admit_child_inは信頼済みhostの低水準保存契約であってAgentの認可APIではなく、直接公開してRuntimeの認可を迂回させてはならない。host-owned transactionで利用する場合も、親に対する現在の認可を外側transactionより前に行う。認可後のowner交代・取消し・期限はstore内fenceで拒否し、認可callback中にDB lockは保持しない。

PostgreSQL の外部 transaction 参加 API は `PgStore::{start_in, admit_child_in, create_account_in, create_account_with_policy_in, terminate_in, finalize_in}`。host の SQL と同じ `sqlx::Transaction` に書き込み、commit は host が行う。親子関係と共有口座は RunSpec で指定する。保存・失敗時の契約は [PostgreSQL](postgres.md#host-owned-transaction) を参照。

async traitはRustライブラリの静的dispatch契約。安定dynamic ABIではない。ModelPort/Toolはinvokeとlookupを分離、lookupはFound/Pending/Unknown/NotFound（同scope・保存期限内で未実行を保証する証拠）を返す。timeoutやstream断はUnknown。provider内部retryを禁止し、課金retryは新attemptとして共通dispatchへ戻す。元request・予約を再使用するNotFound回復は同attemptの再送であり、新しい予算を作らない。

Policyは毎回現在の認可を検査する。SecretProviderは限定context・対象・期限でsecret利用closureを起動し、生secretをmodelや保存レコードへ返さない。Observerは機密payloadを含めない有限eventの受信口。Clockは単調な試験時刻（永続adapterでは共有epoch時刻）をUnix millisecondで与える。

## 使用量が精算できない操作（operator action）

完全な結果を保存済みだが usage を精算できない操作は、予約と unknown を保持する。再照会しても同じ保存結果が返るため、lookup 窓（`recovery_until`、Unix ms）が尽きた操作（窓が無い操作は即時）が1つでもあり、直前の lookup で同じ証拠を確認できたとき、Run は `Waiting(OPERATOR_ACTION_WAIT)` に入り、以後 driver は lookup・provider 呼出し・書込みをせず待つ。

For a missing or incomplete model result, see [unknown outcome recovery](execution-boundary.md#recovering-an-unknown-model-outcome).

owner は `OperationStore::settle_recovered` で元の操作を一度だけ冪等に精算する（旧値・価格根拠・新値を `Operation.recovery` に保存、再送0）。精算できない証拠は operator 対応のまま残る。精算（`settle_recovered`）は実行を再開しない: Run は operator hold（`Waiting(OPERATOR_ACTION_WAIT)`、owner 解除）に留まり、旧 claim の worker は次の fence で `OwnershipLost`、`claim` 自体は成功し得る（保守用。hold の状態は変えない）が、新規業務の検査（`check(.., true)`・`begin`・`mark_pending_send`・`checkpoint`）は `Closed` で拒否され、`drive` は lookup も送信もしない。再開は別の owner 操作 `OperationStore::resume_held` だけ。詳細は [budget](budget.md#price-lines-and-owner-settlement-recovery)、OpenAI Images の usage は [providers](providers.md#openai-images-usage-and-reservation)。

## 時刻と期間の単位

制御APIが`u64`で受け渡す時刻と期間は、すべて**ミリ秒**である。絶対時刻はhost `Clock`が報告するepochのUnix millisecond、期間はそのmillisecondに加える長さ。秒と混在させない。Clockは永続adapterでは全workerが共有するepochを返し、fake clockは0起点でよい。`ExecutionLimits`の`*_ms`も同じ単位。

| 項目 | 種別 | 意味 |
|---|---|---|
| `Clock::now` / `wait_until(deadline)` | 絶対 | 現在時刻 / `now() >= deadline`で完了。過去の期限は即完了 |
| `RunSpec.deadline` | 絶対 | Run期限。`now >= deadline`で新規業務を拒否（`Error::Deadline`）。`None`は無期限 |
| `claim(.., now, lease)` / `renew` | 時刻 + 期間 | `lease_until = now + lease`（checked、overflowは`Conflict`）。`lease`は非0。`now < lease_until`の間だけ所有。renewは`max(旧, now + lease)`で後退しない |
| `Claim.lease_until` | 絶対 | 上記の保存値 |
| `ModelLimits.timeout` / `ToolDescriptor.timeout` / `DispatchRequest.timeout` | 期間 | operation期限 = `min(Run期限, now + timeout)`をToolContext.deadlineへ渡す（saturating） |
| `RetryPolicy.backoff` / `max_elapsed`、`ExternalResult::Failed.retry_after` | 期間 | 次attemptは`finished_at + max(retry_after, backoff)`以降。初回からの経過が`max_elapsed`以上なら打切り |
| `RepairPolicy.max_elapsed` | 期間 | 初回の検証修復からの経過 |
| `DispatchRequest.recovery_until`、`RecoveryProof.expires_at` | 絶対 | 復旧照会の期限。`ModelPort::recovery()`の2つ目は期間で、`now + retention`（checked）をpinする |
| `Operation.created_at` / `finished_at` | 絶対 | 記録時刻 |
| `QueueEntry.deadline` | 絶対 | `now >= deadline`で`QueueTimeout`。deadlineの無いRunは`now + CAPACITY_WAIT_MS`（60_000）で待つ |
| `ReservationPolicy::Wait.until` | 絶対 | 予算待ちの期限 |
| `ClassPolicy.retention` | 期間 | 既定`86_400_000`（1日）。`ArtifactRef.retention_until` / `Staged.expires_at` = `now + retention`（saturating） |
| `ArtifactStore::delete_artifact(.., now)`、`cleanup_class` | 時刻 | `now >= retention_until`で削除可。Final確定済みはFinal policyのretentionをさらに加えた時刻以降（既定で合計約2日） |
| HTTP `Retry-After` | 変換 | adapterが秒/HTTP dateをミリ秒の`retry_after`へ変換（秒×1000はchecked） |

host設定が秒（HTTP timeout、`*_SECONDS`等）の場合は、runtime境界で1回だけcheckedに変換する。実時間のsleepは`Duration::from_millis`。heartbeat間隔のような`Duration`は単位が型で明確なので対象外。時刻は`Clock`以外から取らない（adapterが比較に使うSystemTimeはUnix millisecondへ変換する）。

`renew`は継続中のclaimに`RenewOutcome::Renewed(Claim)`を返す。同じclaimによる中間phaseのsealが先に確定し、renewの時刻が解放時のlease内で後続claimも未発行なら`RenewOutcome::Released`を返す。hostはそのheartbeatを終了して進行中の処理結果を待てる。新規処理・書込みは引き続き現在のownerのfenceに従う。

Validatorは候補hash、根拠revision、設定/検証器版に結び付くValidationReceiptを返す。Finalizerは信頼済み業務拡張であり、外部反映済みreceiptを確認した安定completion IDを返す。RunStoreは現行revisionとreceiptをCAS照合する。別ownerへの業務書込みはoperationとしてdispatchし、その結果をFinalizerが確認する。Finalizer内で未記録の有料I/Oや副作用を実行してはならない。

WorkspaceStore / ArtifactStoreは2bでAccessを受け取る契約へ改訂し、[data.rs](../../crates/runtrell/src/data.rs)を型・traitの正本とする。本実装と制約は[workspace](workspace.md)参照。Workspaceはtenant/Run/Agent、版付き共有、digest/revision/manifest、CAS一括編集・exact-replace・copy回収を扱う。ArtifactはStaged / Saved / Finalizedを分け、範囲取得・外部出力・retention・削除確認を扱う。RunStore/OperationStore/BudgetAuthority/Schedulerの予算・受付方針は[budget](budget.md)を参照。ExecutionBackend・ExecutionLedgerの正本は[execution/mod.rs](../../crates/runtrell/src/execution/mod.rs)、能力とOS別制約は[execution](execution.md)。実行backendは能力/強制上限、acquire、start、lookup、cancel、stop、destroyを分け、ledger.pendingから回収を再照合する。必要制限非対応はUnsupported、host実行へfallbackしない。

RunSpec.budgetとscheduling、AccountPolicyはhostが供給する型付き・保存済みsnapshot。BudgetAuthority.create_account_with_policyで口座方針を固定する。create_accountは明示された既定方針の便宜API。finalization_allowedは無料確定だけの受付判定であり、RunStore.finalizeはowner・版・未精算操作を再検査する。使用量・価格の内数と画像交差、固定費操作、既知ゼロ/未計測の区別は[budget](budget.md)参照。recordはUsageUnknownを返す場合でも、不完全な結果と使用量の観測を保存して予約を保持する。Invalidは不正内数、Storageは保存失敗を表す。

wireはRust traitと別。schema=1、IDは文字列、金額は整数micro-USD、時刻は共有epoch tick、optional usageはnull（0と区別）。store checkpoint内のprotocol JSONは内部形式でhostの業務APIではない。未知schemaは拒否し、旧Runはdrainまたは理由付き終了。公開SDKのModelRequestは独自のMessage/ModelReplyのみを用い、protocolのserde表現をwire契約にしない。streamの部分deltaを直接実行せず、完全なreplyだけをdriverへ渡す。画像は既存Workspace/Artifact参照とhashを保存し、ImageModelで認可・解決してから見積るPreparedModelRequestを通常driverから送る。画像tool・復旧・上限は[images](images.md)を参照。

エラーはConflict（digest/版/CAS不一致）、OwnershipLost、Closed、Deadline、BudgetAtLimit、ReservationDenied、UsageUnknown、PermissionDenied、Unsupported、Backpressure、QueueTimeout、NotFound、Invalid、Storage。Storageは成功応答を返さず、I/O前失敗は外部呼出し0、I/O後失敗は元operation照合で回復する。

任意の汎用添付は `ModelRequest.attachments` に固定対象を保存する。外部参照は ID・版・ページ範囲・MIME・bytes・SHA-256、保存済み参照は既存の `ImageReference` の Workspace／Artifact 契約を使う。`ImageModel` は保存済み対象を見積り前に認可・取得し、同じ `PreparedModelRequest` の bytes を送る。外部対象は `attachments::AttachmentResolver` が送信直前に URL／bytes を解決し、版・範囲・metadata の不一致を拒否する。bytes のサイズ・hash は実測、URL の内容保証は resolver の固定版契約であり Runtrell の独立検証ではない。lookup は別の `authorize` だけを呼び、原本取得・URL 発行・推論再送をしない。解決 RPC と Provider 推論 HTTP は別で、送信前の解決失敗は `ATTACHMENT_NOT_SENT`（推論 usage 0）、送信後の応答喪失は Unknown・予約保持。`document_view::DocumentView` は PDF ページ数取得・範囲選択と PNG/JPEG/WebP の既存画像入力を提供し、`ToolSet::document_view` で選択する。詳細は [attachments](attachments.md) と [providers](providers.md#contract) を参照。

費用計算の公開APIは既存のUsage・Price・ModelLimitsへ統合する。Usage.total()は費用観測と独立した総量、Price.cost()は交差を含む区分別の実料金、Price.estimate(input_upper_bound, output_allowance)は最悪単価の予約上界を返す。ModelLimits.estimate()は接続先のcontext/出力指定範囲とmodel/価格一致も検査する。ModelLimits.min_max_output_tokensは技術的な指定下限、ReservationPolicy::Shrink.min_output_budget_tokensはhostの品質上の予約枠下限であり、実生成量の下限ではない。公式adapterでは同梱カタログの価格snapshotを用いる。品質と業務予算はhostが指定する。独自ModelPort・Toolの価格はhostの契約に従う。provider形式変換は任意の公開[provider adapter](providers.md)が提供する。詳細は[budget](budget.md)。

## 任意の標準構成（rt-3c）

`assembly::RegisteredTool`は異なるTool実装を同じVecへ登録する。`ValidationChain`はSchemaと版付きValidatorを合成し、各receiptのhash/根拠版/構成版/検証器版を照合する。`CheckedFinalizer`は確定器が返すIDの存在と候補/receiptの完全一致を検査する。`AssemblyConfig::diagnostics`は名前衝突、必須validator不足、能力不足、範囲外設定、Schema構成不正を全件返す。具体的な接続先・業務presetはhostが供給する。`configuration_digest`は入れ子のobject keyをソートし、配列順を保持する。集合の配列化はhostが先に正規化する。自分自身のdigestフィールドは入力へ含めない。

`FileTool<S>`/`StoredOutputTool<T,S>`は`StandardToolStore`（WorkspaceStore + ArtifactStore）を、`DataValidator<V,S>`/`DataFinalizer<S>`は`EvidenceStore`を要求する。context圧縮は`ContextStore`を受け取る。既定型はDataStoreであり、外部adapterはtraitを直接実装するか、`NamespaceBackend`のopaque state読取/CASへ接続して共通アルゴリズムを再利用する。同期EvidenceStore/Validator/FinalizerはRuntimeとValidationToolが明示的にspawn_blockingへ配置する。Runtimeのvalidator/finalizerとValidationToolのadapterはArcで所有する。DataStore.validateもArc所有のTargetValidatorを受け取り、認可・対象照合・validator実行・証跡CASまでblocking poolで処理する。DataStoreのasync保存経路も同期namespace I/Oをblocking poolへ出す。native async adapterはWorkspaceStore等へ直接実装できる。同期APIの直接呼出しは呼出し元がblocking境界を担当する。

`ValidationTool.timeout` はhostがミリ秒で明示する正の期限で、Runtrellの固定既定値はない。tool descriptorの操作期限とretryの最大経過時間に同値を使う。hostは検証器が待つ下位RPC上限より余裕を持たせ、Run全体のdeadlineとも整合させる。期限超過はUnknownとして保存し、検証の成功と推定しない。現在のEvidenceStoreが保存するreceiptは対象・検証器には結び付くが、元のtool operation IDには結び付かない。同じ対象の証跡が期限超過した呼出しより前に存在し得るため、ValidationTool.lookupは証跡から元operationの成功を推定せずUnknownを返す。安全な自動照合には元operation IDを耐久保存したreceiptが別途必要である。検証が副作用なしでも、元のoperationをlookupで無条件に再実行せず、hostの明示した新しい試行だけを通常の受付・期限・権限検査に通す。既存Unknownは操作台帳上未解決のまま保持する。

`schema::compile_schema`/`schema_diagnostics`/`validate_schema`は同一評価器。SchemaValidatorはTargetValidatorとして保存証跡へ接続でき、ValidationChainは構造化出力に使える。未知keywordを検査する前処理は対応範囲の拒否専用で、インスタンスの検証はjsonschemaへ委譲する。Schema構成エラーとインスタンス不合格は区別し、診断はinstance pointer（path）・schema pointer（schema_path）・原因を保持する。

## Recovery preparation and evidence

A model or external job adapter opts in through `requires_recovery_preparation`.
`PreparationContext` carries the principal, claim, stable key, attempt and
target. A proof contains opaque bytes (1 to 65,536), a generation identifier
(1 to 256 bytes) and an absolute expiry on the runtime clock.

Model preparation receives the final input. The saved input, invocation and
recovery lookup use the same request bytes. For fixed quotes, the driver obtains
the proof before reserving. For a model quote computed under `Shrink`, the
store first reserves the final quote
and saves the intent atomically. The driver then prepares the proof outside the
reservation locks and persists it through `OperationStore::save_model_recovery_proof`
before recording dispatch or invoking the adapter. A successor can retry
interrupted preparation using the same saved input and accounts.

Invoke, lookup and cancel can access the saved proof through `ToolContext`.
Recovery uses the stored proof and generation. A retry's proof cannot extend
the previous recovery deadline. The proof generation used to evaluate
`NotFound` is separate from a tool descriptor's scope. Registered and
stored-output tools forward the preparation hooks and prepare before admission.

Toolの `authorize_input(run, input)` は、schema合格後に新規実行と保存済み結果の再提示の両方で呼ぶ。
新規呼出しの入力をモデルが修正できる場合は `Error::InvalidToolInput { path, hint }` を返せる。
`path` は JSON Pointer、`hint` はモデルに公開できる修正案とする。Runtime は `TOOL_INPUT_INVALID`
を元の tool-call ID に回答してカーソルを保存し、quote・予約・dispatch を行わない。
Run・主体・フェーズ自体の拒否には `PermissionDenied` を使う。保存済み操作の入力認可で
`InvalidToolInput` が返った場合も `PermissionDenied` として扱う。
許可済み参照や委譲grantが失効した場合、Failedの修復hintもモデルへ再提示しない。
hookは参照本文を取得せず、liveな認可・対象照合だけを行う。RegisteredTool、ConfiguredTool、
StoredOutputToolはこのhookを内側のToolへ転送する。既定実装は追加の認可条件を持たないTool向けである。

`ExternalResult::{Applied,Failed}.physical_evidence`は接続先が報告した物理送信の観測列。各観測は順序番号と不透明bytes、列全体はComplete/Truncatedを持ち、最大256観測・合計65536 bytes、順序番号は狭義増加とする。切詰めはadapterが宣言し、Runtrellは黙って切り捨てず上限違反を拒否する。これは`Operation.usage_observations`（Runtrellの未精算論理結果の使用量履歴）とは別物。結果と一緒にMemory/Pgへ保存し、再照合・同値結果の重複精算防止に使う。証拠bytesをRuntrellが料金へ解釈することはなく、Usageの測定・完全性検査も引き続き必要となる。

Provider adapterの失敗診断は公開`ProviderDiagnostic`を`ExternalResult::Failed.provider_diagnostic`または`ExternalResult::Ambiguous` の根拠に持たせ、Operationの既存result／unsettled_resultと共に保存する。`Operation::provider_diagnostic()`は未精算結果の証拠を優先する。phase、送信確実性、実HTTP statusと制限されたprovider識別子だけを公開し、message、header、URL、bodyは含めない。分類・再試行に使う既存`Failure.status`は本文中の数値codeを反映し得るため、実HTTP statusとは別に扱う。詳細は[providers](providers.md#contract)。

- 結果不明は `ExternalResult::ambiguous(evidence, reason)` で構築する。`ambiguity()` から `AmbiguousOutcome::evidence()` と `reason()` を読む。
- `ExternalResult::usage_outcome()` は実測、非課金、報告待ち、解決不能を返す。`Operation::usage_outcome()` は永続台帳での精算も考慮する。`dispatch` は精算保留でも既知の結果を返す。Run が確定出力を消費する前に精算を確認する。明示された再試行では既存の予算方針で新しい予約を審査する。
- `Lookup::Unavailable` と `Operation::lookup_failure` は照会時の障害を保持する。照会側の拒否や受信異常から元の結果を作らない。
- 標準ツールは確実な未送信の一時障害を `ExternalResult::retryable_not_sent()` で返せる。Run はその試行をゼロ精算し、モデルに再試行可能な回答を返す。

公開async traitはSend futureを返す静的dispatch契約。RegisteredToolのerased futureもSendであり、所有したRuntime/claimをmulti-thread Tokioのtokio::spawnへ渡せる。ホストはsupervisor・blocking taskの完了までTokio runtimeを維持する。blocking taskのFuture取消は物理I/Oの取消・保存失敗を意味しない。

最終候補のJSON構文エラーは`JSON_SYNTAX` diagnosticとして既存の自律修正経路へ返す。`schema::parse_json`は原因・hint、1起算の行/byte列、0起算のbyte offset、半開区間spanを返す（EOFのspanは末尾の空区間）。不正JSONには信頼できるinstance treeがないためpathはroot pointerとし、近傍の項目を推測しない。元の候補はJSON文字列Valueとしてreceiptのhashへ結び付け、protocol・候補・診断・修正回数・開始時刻をcheckpointへ保存する。構文エラーのときはSchema/business validatorとfinalizerを実行しない。正常なJSON文字列は通常のValueとして検証する。

JSON値の`digest`はobjectのキーを再帰的に整列して計算し、Postgres JSONB再読取りのキー順変更でもreceiptを同じ候補へ照合する。array順と値の違いは保持する。Artifactのraw bytes hashは従来どおりbytesそのものに結び付ける。

最終出力の修正可否は、hostのValidationReceipt.repairableと全blocking診断の明示分類を両方満たす場合にだけ許可する。Diagnostic.repairはDiagnosticRepair::{Agent,Host,Operator,Unknown}の単一判定であり、修復担当を表す。agent_can_write()とrepairable()はAgentの場合だけtrueとなる。hostがagentCanWrite等へ投影するときもこのメソッドを使い、code・パスや別の既定値から再判定しない。DataStoreのTargetValidatorは業務codeにも同じ分類を宣言できる。ValidationChain.repairable_codesは削除し、schema合格後の子validatorのreceiptと診断を保守的に統合する。driverの直接Validator経路でもHost/Operator/Unknownをreceipt flagだけで昇格させない。info/warning以外の未知severityは修復不能とする。candidateのJSON_SYNTAX／schema診断はAgentと明示する。json_artifact_diagnosticsはbytes/hashを照合して観測を設定するが、保存先の書込み権限は判断せずUnknownを返す。hostが実際の権限・修復方法を確認して分類する。host retry／operator actionの実行はhostの責務であり、RuntrellはAgentへ誤配送しない。

最終出力と完了ツールの検証修復は、RepairPolicyの任意の回数・時間上限を共有する。無進展は独立した停止条件とし、RepairPolicy.max_no_progress: Option<NonZeroU64>の既定Some(3)で、同じ失敗fingerprintが3回出現すると `Terminal::Stalled(ProgressStop::Validation { .. })` で終了する。A→B→A→B→AでもAの3回目で停止する。用途ごとにNoneを指定すると回数判定を無効化でき、Some(N)で別上限を設定できる。Noneでも通常の口座予約・精算、Run期限、取消、認可、所有権の検査は常時適用される。無制限呼出しを許可する設定ではない。修正済みの異なる候補・成果物は別fingerprintとなるが、過去の失敗へ戻ると保存済みの出現数を引き継ぐ。tool入力（非objectを含む）と明示分類されたtool実行失敗には、検証修復と独立した訂正上限を適用する。追加モデル呼出しは別operationとして通常の予約・精算を行い、元操作の結果・精算は再利用する。修正不能/上限到達ではlast_validation（toolはlast_tool_validation）へ候補と診断を保持して理由付き終了、待機中の期限/予算到達でもrepair checkpointを保持する。ストレージ障害・認可拒否・検証証跡不一致のErrorは修正診断へ変換しない。tool実行失敗のallowlist・OutcomeUnknown・照合／冪等性契約は維持する。

進展の観測はDiagnostic.observation: Option<ArtifactObservation>でhostが渡す。artifactは安定した対象識別子、versionはArtifactVersion::ContentDigest（検査したbytesのdigest）またはRevision（内容を表すhost管理の版）とする。内容が同じ書込みでも増える保存世代・Runのcheckpoint revisionを内容版として使わず、その場合はcontent digestを使う。Runtrellはパスを推測せず、ファイルを独自に読み直さず、品質改善を推定しない。観測がある診断は対象・内容・規則・担当の変化を進展として扱い、completion envelopeや文面だけの変化は進展としない。観測のない診断はcandidateを含めて照合するため、混合receiptのcandidate側の修正も検出できる。対象の内容が変われば最終envelopeが同じでも別fingerprintとなる。hostは診断と同じ検査時点の正しい観測を渡し、stale digest等はConflictとして扱う。

RepairPolicy全体をcheckpointへ固定し、再開時に現行のhost policyが保存値と異なれば外部呼出し前に拒否する。旧checkpointの読替えは追加しない。fingerprintはRun、validator名・版、構成版、basisへ束縛する。最終提出と設定済み検証toolは同じ型付き診断の集合を照合する。一般toolの入力・実行エラーはtool名でも区別する。code・file・path・schema_path・artifact・field・repair・observationと必要な候補を診断ごとにcanonical化し、集合を整列・重複除去する。info/warning、cause/hint、position/spanは進展判定から除外する。正常JSONはキー順・表記空白を無視し、array順と文字列値は保持する。不正JSONのraw文字列は連続空白を1空白へ正規化する。toolはtool名と入力をcandidateへ含める。checkpointの `repair_progress` へfingerprint・occurrences・visits（fingerprint別出現数）を保存し、runtime・claim再作成、process再起動、context compactionで失わない。visitsは異なる失敗の数に比例して増えるため、通常のhost予算・期限・任意修正上限とcheckpoint保存制約を維持する。旧consecutive形式の読替えは追加しない。

`ProgressStop::Validation` は最大4個の64文字以内の大文字ASCII codeを持ち、本文・パス・hintを流出させない。直近の完全な診断はlast_validation／last_tool_validationに残す。無進展停止は費用・停滞を抑える制御であり、診断欠落やowner不備そのものの修正完了を意味しない。反復時はモデル能力よりhost/tool/schema/validatorと検証対象の配線を優先調査し、原因修正後に同じ最小再現で成功を確認する。

通常driverはmetadata.stop_reason=max_tokensを継続可能な応答として扱う。usageを先に精算し、応答のtool callは採用しない。RunSpec.continuationの文面（汎用の短文を既定）を履歴へ追加して別operationを作り、出力枠を再見積りする。回数の固定上限はなく、任意max_continuations・予算・deadlineで停止する。

RunSpec.compactionは入力見積りと通常出力上限を除いたcontext余裕の閾値を設定する。ModelPort.compaction_limitsでhostが圧縮モデル・価格・上限を選び、portはrequest.modelでprepare/invoke/lookupを配送する（既定は通常モデル）。送信時の独立した入力上限も `ModelPort.compaction_input_limit` が返す場合は残余の計算に含める。通常loopは新しいmodel要求の前に閾値に応じてcompact_contextを自動実行し、summaryと有効なモデル入力を同じcheckpoint CASで保存する。checkpoint内のContextStoreは元の履歴を保持し、context_ownerでRunへ束縛する。別Runへコピーされたsummaryは再開前に拒否する。圧縮はtool処理が完了したモデル境界で行い、直近のtool交換・Provider継続状態・固定RunSpecと口座は要約に委ねず保持する。保存済み圧縮結果の復旧では再予約・再送せず元operationを照合する。

checkpoint の context は元メッセージを `facts` へ位置順に一度だけ追記する。保存した `checkpoint.payload.context_protocol_len` 以降だけを次の stage で取り込み、文字列の一致では発言を統合しない。有効な `history` は checkpoint.messages から復元し、context 内へ同じ配列を保存しない（context.history は明示的に append した追加 evidence のみ）。圧縮は summary・有効 messages・取込み位置 を同じ CAS で更新し、保持した tail や生成した summary を新しい元発言として再追記しない。元履歴は ContextStore::context の facts で読める。これは現行保存形式であり旧形式の読替えは行わない。

最終提出・検証済み ACK、読み書き進捗の型、確定時の会話消去の設定と保存境界は
[Completion and transcript retention](completion.md) を参照。

成果物bytesはhostが保存adapterで取得し、TargetValidator等から`schema::json_artifact_diagnostics`を利用する。同じ構文診断にArtifact IDを付け、参照のhash/bytesと不一致ならConflictで拒否する。対象選択・保存先・検証基準はhostの責任、構文判定と修正機構は共通基盤。試験の成果物保存はMemory DataStoreで、Postgresは制御checkpoint/操作台帳を担う。

## 選択可能な標準ツール（rt-5）

正本は[standard_tools.rs](../../crates/runtrell/src/standard_tools.rs)と[execution/tool.rs](../../crates/runtrell/src/execution/tool.rs)。`ToolSet<S>`は空から開始し、`files(store, access)`・`validation(tool)`・`execution(tool)`・`image(tool)`で資源を接続する。接続だけでは有効化しない。`select(StandardTool)`で選び、`disable`で除外する。`ToolPreset(BTreeMap<StandardTool, ToolSettings>)`は集合と設定の既定値。後続の`settings`はそのツールの設定を置換する。timeout・出力上限・予約額・StoredOutputのinline上限を個別に指定できる。Presetと設定型はserde対応で、configuration_digestへ渡す構成本文に含められる。拡張は別途`RegisteredTool::new(custom_tool)`で追加する。通常の標準機能利用に独自Toolの実装は不要。

`StandardTool::requirements`が接続・資源を宣言する。`build`は選択済みツールについてのみ不足を検査し、`ConfigDiagnostic {code, location, message, fix}`を全件返す。実行backend未接続は`EXECUTION_BACKEND_MISSING`、他の必須資源不足は`TOOL_RESOURCE_MISSING`、必要制限非対応は`EXECUTION_CAPABILITY_MISSING`。未選択の能力を補完・起動しない。storeは`StandardToolStore`の共通接続型を使うため、読取りだけの場合も同型のArtifact契約を実装するが、未選択のArtifact操作は提示しない。

三つのゲートを分ける。(1) Cargo featureはコンパイルする能力。現行の標準Rust adapterは常に利用可能で、Python builder/script variantだけ`python`で追加する。(2) ToolSetの選択結果と`pin_catalog(run, policy, tools)`がAgentへ提示する定義。(3) 現在の`Policy::authorize`が個々のdispatch・開始・再開・保存を認可する。featureや選択は認可の代わりにならない。

`Tool::operation_kind`は通常Tool、ExecutionToolはSandbox。RegisteredTool・設定adapter・StoredOutputToolはこれを保持する。driverはSandbox toolでも同じcatalog digest・account・version・operation kindを照合して取消・復旧へ配送する。低水準`execute_backend`は引き続きhostが明示的に実行する共通契約であり、モデル向けtoolの互換wrapperではない。hostはExecutionToolとRuntimeへ同じControlStore・Policy・Clockを接続する。

## Correctable tool execution failures

`ExternalResult::Failed.repair_hint` explicitly opts a terminal operation failure
into model repair. `None` retains the existing fatal behavior; `Some` contains
only a safe, actionable hint, and `code` must be safe for model consumption.
Adapters must not classify storage, authorization, uncertain side effects, or
Run/resource stop conditions as correctable. `retry_after` is for automatic
retry of the same operation and takes precedence over model repair.

The driver returns classified failures as failed tool messages. Schema and
preflight errors, explicitly correctable execution failures and retryable
pre-send failures delivered to the model share a budget of eight responses per
phase (per Run without phases). The ninth rejection ends the phase's Run with
`TOOL_INPUT_CORRECTION_LIMIT`. Successful intervening calls do not reset the
counter. `RepairPolicy.max_repairs` and `max_elapsed` govern validation of final
submissions and completion-tool results. The repeated-failure guard still
applies to both loops. The driver saves the protocol answer, messages and
counter in one checkpoint. The failed
operation remains settled in the ledger; recovery reuses its saved result.
Successful completion permits a classified failed Tool operation only after its
ID is acknowledged in `tool_repair.operations` in the same checkpoint as the
protocol answer. A hint alone never bypasses the completion guard.
Only a new model call may attempt a corrected action. Budgets, deadlines,
authorization and unknown-outcome reconciliation remain mandatory.

A host can dispatch a tool independently of the model loop and receive the
same ledger receipt. When a settled failure blocks completion or phase sealing,
the runtime reports its saved failure code. A proven pre-send failure settles
at zero and a failure after send keeps its measured usage. An unresolved outcome
requires recorded ambiguity evidence.

File tools opt in only known input/match errors and workspace CAS/path lookup
failures. Storage capacity, output exhaustion, storage, permission, artifact-integrity and unknown
errors remain fatal. Feedback excludes file bodies, raw decoder errors and
secrets. Acceptance covers deterministic Memory and PostgreSQL driver repair,
shared limits and recovery without re-executing a saved operation.

| File error | Classification and correction |
| --- | --- |
| `NO_MATCH`, `MULTIPLE_MATCHES`, `EMPTY_MATCH` | Repair: read exact current text and provide a nonempty unique match |
| `PATH_NOT_CANONICAL`, `PATH_ALIAS`, `FILE_PARENT`, `DUPLICATE_PATH` | Repair: list files and correct the path or edit set |
| `CURSOR`, `RANGE` | Repair: restart pagination or correct the byte offset |
| `BINARY`, `NON_UTF8` | Repair: choose a UTF-8 text file/text edits |
| `BINARY_ARTIFACT` | Repair: use `document.view` or an image input for a saved binary artifact; no binary bytes are returned |
| `NON_UTF8_TEXT` | Repair: request an aligned UTF-8 text range or choose a text source |
| `BINARY_TEXT` | Repair: choose a plain text source without binary control characters |
| Invalid `expected_revision` shape | Schema repair before invocation; adapter diagnostic also allows correcting revision |
| Workspace `Conflict`, `NotFound` | Repair: refresh list/read revision/digest/cursor or select/create the correct path |
| Artifact `Conflict`, `NotFound` | Fatal: do not reinterpret missing/inconsistent owned references as workspace CAS |
| `EDIT_LIMIT`, `PAGE_LIMIT`, `RANGE_LIMIT`, `SEARCH_LIMIT` | Repair: correct argument count/byte range using a safe hint generated from the store policy; limits are unchanged |
| `INPUT_LIMIT`, `SEARCH_MATCH_TOO_LARGE`, `SEARCH_SCAN_LIMIT` | Fatal serialized-input/output resource stop; limits are unchanged |
| `CAPACITY`, other capacity/identity/metadata errors, decoder errors, unknown invalid codes | Fatal; no guessed classification |
| `Storage`, `PermissionDenied`, other errors | Fatal; never ask the model to repair host authority or storage |

Custom `StandardToolStore` adapters must reserve workspace `Conflict` for
known atomic CAS/input conflicts and `NotFound` for requested paths; report
backend/transaction uncertainty as `Storage` or the appropriate non-input error.

File descriptor version `runtrell-files-4` declares the active store's page,
read/search and edit-count bounds in its input schema. The canonical path and
search-query constants are shared with `DataStore`. Schema rejection uses the
existing `TOOL_INPUT_INVALID` feedback and checkpointed `tool_repair` path before
dispatch; execution rejects byte/count violations with safe fixed prose plus
public policy values, never copied input or storage diagnostics. A corrected
call is a new operation. Capacity, authority, integrity and storage errors do
not become repairable merely because another argument error is repairable.
See [workspace.md](workspace.md#file-tool-input-bounds) for byte semantics.

## Owner command receipts

`resume_held(run, expected_revision, command, now)` and
`settle_recovered(run, operation, recovery, command, now)` return `OwnerReceipt`.
The generic public types are defined in [owner.rs](../../crates/runtrell/src/owner.rs).
`OwnerCommand { key, request_digest }` is supplied by the authorized host: both
strings must contain 1–256 ASCII graphic bytes. Keys are unique across one store
(one Postgres schema); a host must namespace them across tenants and persist its
canonical request/digest before making the call. The runtime records the typed
request too and refuses retargeting a key even if its digest is reused.

On first success, the state/accounting change and receipt commit together. The
receipt binds command, Run, typed request (including operation/recovery or expected
revision), result (`Resumed { revision }` or `Settled(SettlementRecord)`), and the
first successful caller's Unix-millisecond time. A retry with the same key, digest
and typed request returns that exact historical receipt before checking current
Run state; changing only `now` does not create a new effect. A changed digest,
Run or request returns `Conflict`. A fresh settlement key for an already recovered
operation also returns `Conflict`, rather than attributing the old effect to a
different command. Refusals create no receipt.

For a fresh resume the store checks, under the same transaction/Run lock: cancel or
terminal (`Closed`), expected revision (`Conflict`), hold (`NotHeld`), live claim
(`OwnershipLost`), deadline at or before `now` (`Deadline`), any operation still
awaiting the operator (`Conflict`), and all ancestor budget accounts (unknown policy,
exhaustion, used plus reserved token/cost/quantity capacity). Refusals preserve the
hold and all other state. Success clears the expired owner and queues the Run at
the next revision; a worker must acquire a new claim. Business authorization,
configuration identity and other host policy checks remain the host's responsibility.

`owner_receipt(key)` is a read-only lookup independent of current Run state. Hosts
can reconcile their own audit after a crash, including after progress, cancellation
or another hold, without inferring causality from the current revision. The API
does not grant authorization based on possession of a command key.

Postgres additionally exposes `resume_held_in(&mut tx, ...)` and
`settle_recovered_in(&mut tx, ...)` with the same remaining arguments and code path.
The caller owns COMMIT; an error rolls the call back to its savepoint. Host audit
and runtime receipt/effect can share that transaction. See [Postgres](postgres.md)
for migration, locking and privileges, and [budget](budget.md#price-lines-and-owner-settlement-recovery)
for accounting checks.

<!-- generated-contracts -->
## Rust契約定義

`cargo run -p xtask -- api-doc`で公開ソースから生成。型の全保存フィールド、Result/Errorとenumは[api.rs](../../crates/runtrell/src/api.rs)を参照する。以下は同じ正本の抜粋であり独立した仕様ではない。

```rust
pub struct RunSpec {
    pub tenant: String,
    pub principal: String,
    pub request_key: String,
    pub account: String,
    pub parent: Option<RunHandle>,
    pub session: Option<String>,
    pub context_revision: u64,
    pub basis_revision: u64,
    pub config_version: String,
    pub input: String,
    pub images: Vec<crate::images::ImageReference>,
    pub purpose: String,
    /// Absolute Run deadline in Unix milliseconds (Clock epoch); `None` is unbounded.
    pub deadline: Option<u64>,
    pub trigger: Trigger,
    pub validator: String,
    pub validator_version: String,
    pub budget: ReservationPolicy,
    pub scheduling: SchedulingPolicy,
    pub continuation: ContinuationPolicy,
    pub compaction: Option<CompactionPolicy>,
    #[serde(default)]
    pub completion: CompletionPolicy,
    #[serde(default)]
    pub transcript: TranscriptPolicy,
    /// Ordered phase configuration. An empty list uses a single conversation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<PhaseConfig>,
    /// Maximum consecutive reads of already covered ranges, excluding recovery reads.
    #[serde(default)]
    pub max_repeated_reads: Option<std::num::NonZeroU64>,
}

pub struct ContinuationPolicy {
    pub instruction: String,
    pub max_continuations: Option<u64>,
}

pub struct CompactionPolicy {
    pub min_remaining_tokens: u64,
    /// Preserve typed observations and unresolved diagnostics in the next request.
    #[serde(default)]
    pub preserve_progress: bool,
    /// Maximum completed compactions without new typed progress.
    #[serde(default)]
    pub max_without_progress: Option<std::num::NonZeroU64>,
}

pub struct RunHandle {
    pub tenant: String,
    pub id: String,
}

pub struct ToolContext {
    pub managed_send: Option<ManagedSend>,
    pub recovery_proof: Option<RecoveryProof>,
    pub claim: Claim,
    pub principal: String,
    pub operation: String,
    pub attempt: u32,
    /// Absolute operation/Run deadline in Unix milliseconds (Clock epoch).
    pub deadline: Option<u64>,
    /// Primary permission required by the caller.
    pub permission: String,
    /// Other grants required by the same call, including across recovery lookups.
    pub additional_permissions: Vec<String>,
    pub account_binding: String,
}

pub struct RecoveryProof {
    pub bytes: Vec<u8>,
    pub generation: String,
    /// Absolute Clock timestamp in Unix milliseconds. A later preparation must never extend an old reservation.
    pub expires_at: u64,
}

pub struct PreparationContext {
    pub claim: Claim,
    pub principal: String,
    pub key: String,
    pub attempt: u32,
    pub target: String,
}

pub struct PhysicalSendObservation {
    pub sequence: u32,
    pub bytes: Vec<u8>,
}

pub struct PhysicalSendEvidence {
    pub observations: Vec<PhysicalSendObservation>,
    pub completeness: EvidenceCompleteness,
}

pub struct ToolDescriptor {
    pub name: String,
    pub version: String,
    pub account: String,
    pub permission: String,
    pub capability: String,
    pub input_schema: Value,
    pub output_schema: Value,
    pub side_effect: bool,
    /// Operation timeout in milliseconds.
    pub timeout: u64,
    pub max_output_bytes: usize,
    pub reserve: Amount,
    pub quantities: BTreeMap<String, u64>,
    pub conflict_scope: Option<String>,
    pub retry: RetryPolicy,
}

pub struct ModelRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDescriptor>,
    pub max_output: u64,
    pub metadata: Value,
    pub images: Vec<crate::images::ImageReference>,
    pub attachments: Vec<crate::attachments::Attachment>,
}

pub struct ModelReply {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub complete: bool,
    pub metadata: Value,
}

pub struct Usage {
    /// Total input tokens, including cached and image input.
    pub input: Option<u64>,
    /// Total output tokens, including reasoning and image output.
    pub output: Option<u64>,
    /// All cached input tokens, image tokens included. `None` is unknown, never 0.
    pub cached: Option<u64>,
    pub reasoning: Option<u64>,
    /// All image input tokens, cached ones included.
    pub image_input: Option<u64>,
    pub image_output: Option<u64>,
    /// Input tokens that are both cached and image tokens (the intersection).
    pub cached_image_input: Option<u64>,
    pub quantities: BTreeMap<String, u64>,
    pub micro_usd: Option<u64>,
    pub model: String,
    /// Separate SVG author bill. Image counters and `micro_usd` above exclude it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub svg_usage: Option<Box<SvgUsage>>,
    /// Informational primary model price components; never used by `amount` or settlement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_evidence: Option<Box<PriceEvidence>>,
    /// Safe, fixed reason code (uppercase ASCII, no payload text) saying why a counter
    /// or the cost is unknown for a response that otherwise arrived. Adapters set it
    /// only when they deliberately keep a value unknown; it never turns unknown into 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown_reason: Option<UnknownReason>,
    /// Proof that this attempt incurred no provider or tool charge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_billable: Option<NonBillableReason>,
    /// A typed explanation when reported counters cannot be settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<UsageIssue>,
    /// Billing evidence supplied by a trusted verifier for this provider receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_allowance: Option<Box<crate::models::ProviderAllowanceEvidence>>,
    /// Confirmed provider expiry of the resource named by the Applied external ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_expires_at_ms: Option<u64>,
}

pub struct PriceEvidence {
    pub price: Price,
    pub input_micro_usd: Option<u64>,
    pub output_micro_usd: Option<u64>,
}

pub struct SvgUsage {
    pub model: Option<String>,
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub reasoning: Option<u64>,
    pub total: Option<u64>,
    pub reported: Value,
    pub micro_usd: Option<u64>,
    pub price: Option<SvgAuthorPrice>,
    pub unknown_reason: Option<UnknownReason>,
}

pub struct SvgAuthorPrice {
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub reasoning_in_output: bool,
}

pub struct ValidationReceipt {
    pub hash: String,
    pub basis_revision: u64,
    pub config_version: String,
    pub validator: String,
    pub validator_version: String,
    pub passed: bool,
    /// Trusted validator classification, bound to the same candidate and version.
    pub repairable: bool,
    pub diagnostics: Vec<Diagnostic>,
}

pub struct Diagnostic {
    /// Trusted host classification; never inferred from a code or path.
    pub repair: DiagnosticRepair,
    /// Content observed by the validator, not a global workspace generation.
    pub observation: Option<ArtifactObservation>,
    pub code: String,
    pub severity: String,
    /// Instance JSON Pointer (or business diagnostic location).
    pub path: String,
    /// Schema JSON Pointer for schema diagnostics.
    pub schema_path: Option<String>,
    pub artifact: Option<String>,
    pub file: Option<String>,
    pub field: Option<String>,
    /// Half-open byte span in the diagnostic target.
    pub span: Option<(u64, u64)>,
    pub position: Option<JsonPosition>,
    pub cause: String,
    pub hint: String,
}

pub struct JsonPosition {
    pub line: usize,
    pub column: usize,
    pub byte_offset: usize,
}

pub trait Clock: Send + Sync {
    /// Current time in Unix milliseconds. This must be nonblocking and must
    /// not call the store because admission can sample it under store locks.
    fn now(&self) -> u64;
    /// Completes once `now() >= deadline`; `deadline` is absolute Unix milliseconds.
    /// A deadline already in the past completes immediately.
    fn wait_until(&self, deadline: u64) -> impl std::future::Future<Output = ()> + Send;
}
pub trait Policy: Send + Sync {
    fn authorize(&self, run: &RunRecord, target: &str, permission: &str) -> Result<()>;
    /// The worker's shutdown signal. Return a clone of the same signal for
    /// each dispatch. On stop the runtime releases no further body and closes
    /// each unsent attempt; the next dispatch admits it again.
    fn dispatch_stop(&self) -> Option<DispatchStop> {
        None
    }
    /// Selects the quota group for an authorized new operation, including an
    /// image tool or model compaction. Hosts must route the actual provider
    /// call within that group. Recovery and retries keep the stored group.
    fn provider_quota_group(
        &self,
        _run: &RunRecord,
        _request: &DispatchRequest,
    ) -> Result<Option<String>> {
        Ok(None)
    }
    /// Selects shared budget accounts just before a new dispatch reservation.
    /// The timestamp is the host Clock's Unix milliseconds. The store checks
    /// any returned window against the recorded reservation time. The driver
    /// retries selection if that time falls outside the window. Replays use the
    /// saved reservation. By default, this returns the accounts on the request
    /// with no time restriction. For a dynamically quoted model request under
    /// Shrink, the reserve and output limit are provisional. The store computes
    /// both from the locked balances of the selected and Run account chains.
    fn shared_budget_accounts(
        &self,
        _run: &RunRecord,
        request: &DispatchRequest,
        _now: u64,
    ) -> impl std::future::Future<Output = Result<SharedBudgetSelection>> + Send {
        async {
            Ok(SharedBudgetSelection {
                accounts: request.shared_budget_accounts.clone(),
                window: None,
            })
        }
    }
    /// Allows one separately charged replacement of an unqueryable model call.
    /// Opt in only for model requests without provider-side business effects.
    fn allow_model_outcome_retry(&self, _run: &RunRecord, _request: &DispatchRequest) -> bool {
        false
    }
    fn observations(&self) -> Option<&crate::ObservationStream> {
        None
    }
    /// An optional local development debugger, scoped to its own launch.
    fn debugger(&self) -> Option<&crate::dap::Control> {
        None
    }
    /// An empty chain leaves the ordinary authorization decision in force.
    fn approval_routes(
        &self,
        _run: &RunRecord,
        _op: &Operation,
        _permission: &str,
    ) -> Vec<crate::ApprovalRoute> {
        Vec::new()
    }
    /// Returning None signals a reviewer disconnect. Dropping the future closes
    /// the request at the host. Its response must belong to this request ID.
    fn review(
        &self,
        _request: crate::ApprovalRequest,
    ) -> impl std::future::Future<Output = Option<crate::ApprovalDecision>> + Send {
        async { None }
    }
}
pub trait ModelPort: Send + Sync {
    /// Byte weight needed to resolve and encode an external attachment at send.
    /// Wrappers that route or delegate preparation should forward this estimate
    /// to the adapter selected for the request.
    fn external_attachment_weight(
        &self,
        input: &crate::attachments::ExternalAttachment,
    ) -> Result<usize> {
        input.inline_preparation_weight()
    }

    fn supports_output_schema(&self) -> bool {
        false
    }
    /// Pure admission check for retained model inputs, without resolving payloads
    /// or sending inference. Return MODEL_ATTACHMENT_LIMIT for size/count
    /// failures so the driver can demote replayed media or return repairable tool feedback.
    fn check_input_attachments(
        &self,
        _attachments: &[crate::attachments::Attachment],
        _images: &[crate::images::ImageReference],
    ) -> Result<()> {
        Ok(())
    }
    /// A host port may route summary requests to a different configured model.
    /// prepare/invoke/lookup must route by the request's model, including recovery.
    fn compaction_limits(&self) -> ModelLimits {
        self.limits()
    }
    /// Fix attachment identity and prepare authorized local bytes before sizing
    /// and reservation. External transport resolution may wait until invoke.
    fn prepare_request(
        &self,
        _run: &RunRecord,
        request: ModelRequest,
    ) -> impl std::future::Future<Output = Result<PreparedModelRequest>> + Send {
        async move { PreparedModelRequest::text(request) }
    }
    /// Only declared adapters are prepared; ordinary local tools need no proof.
    fn requires_recovery_preparation(&self) -> bool {
        false
    }
    /// Receives the final model input. Invocation and lookup use the same input.
    /// The driver saves the proof before sending, including when Shrink
    /// finalizes the input at reservation time.
    fn prepare_recovery(
        &self,
        _context: &PreparationContext,
        _input: &Value,
    ) -> impl std::future::Future<Output = Result<Option<RecoveryProof>>> + Send {
        async move { Ok(None) }
    }

    fn cancel(
        &self,
        _context: &ToolContext,
    ) -> impl std::future::Future<Output = Result<Progress>> + Send {
        async move { Ok(Progress::Unknown) }
    }
    fn retry_policy(&self) -> RetryPolicy {
        RetryPolicy::default()
    }
    fn limits(&self) -> ModelLimits;
    fn pricing_snapshot(&self, _model: &str) -> Option<crate::models::PricingSnapshot> {
        None
    }
    fn input_upper_bound(&self, request: &PreparedModelRequest) -> Result<u64>;
    /// An independent input ceiling to consider when deciding whether to compact.
    /// Return None when only the combined context bound applies.
    fn compaction_input_limit(&self, _request: &PreparedModelRequest) -> Option<u64> {
        None
    }
    /// Recovery scope and retention in milliseconds; the driver pins
    /// `recovery_until = Clock::now() + retention` (checked).
    fn recovery(&self) -> Option<(String, u64)> {
        None
    }
    fn invoke(
        &self,
        context: &ToolContext,
        request: PreparedModelRequest,
    ) -> impl std::future::Future<Output = Result<ExternalResult>> + Send;
    fn lookup(
        &self,
        context: &ToolContext,
        request: PreparedModelRequest,
    ) -> impl std::future::Future<Output = Result<Lookup>> + Send;
}
pub trait Tool: Send + Sync {
    /// Derive observations from the pinned input and settled output. Pure and
    /// deterministic, so replay after a crash yields the same checkpoint.
    fn progress(&self, _input: &Value, _output: &Value) -> Result<Vec<ToolProgress>> {
        Ok(vec![])
    }
    fn pricing_snapshot(&self) -> Option<crate::models::PricingSnapshot> {
        None
    }
    /// Recheck live authorization for this exact model input before either a new
    /// invocation or replaying a settled result into model history. This hook
    /// must not acquire or expose the referenced content.
    ///
    /// Return `Error::InvalidToolInput` with a JSON Pointer and a model-safe
    /// hint for a correctable input to a new call. Runtime answers that call
    /// with `TOOL_INPUT_INVALID` before quoting or starting an attempt. On a
    /// saved attempt the same error denies replay. Use `PermissionDenied` for
    /// Run, principal, phase or grant failures that the model cannot correct.
    fn authorize_input(
        &self,
        _run: &RunRecord,
        _input: &Value,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        async move { Ok(()) }
    }
    fn authorize_result(
        &self,
        _run: &RunRecord,
        _output: &Value,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        async move { Ok(()) }
    }
    /// Preflight the complete request and quote any floor above the descriptor's
    /// configured reserve. Runtime reserves the maximum of both. Return
    /// `InvalidToolInput` only for caller input that the Agent can correct;
    /// host configuration, permission, storage and other failures remain ordinary errors.
    fn quote(
        &self,
        _run: &RunRecord,
        _input: &Value,
    ) -> impl std::future::Future<Output = Result<Amount>> + Send {
        async move { Ok(Amount::default()) }
    }
    /// Resource admission class; execution tools reserve Sandbox slots.
    fn operation_kind(&self) -> OperationKind {
        OperationKind::Tool
    }
    /// Require a host approval chain before any new physical send.
    fn requires_approval(&self) -> bool {
        false
    }

    /// Only declared adapters are prepared; ordinary local tools need no proof.
    fn requires_recovery_preparation(&self) -> bool {
        false
    }
    fn prepare_recovery(
        &self,
        _context: &PreparationContext,
        _input: &Value,
    ) -> impl std::future::Future<Output = Result<Option<RecoveryProof>>> + Send {
        async move { Ok(None) }
    }

    fn requires_dispatch_preparation(&self) -> bool {
        false
    }

    /// Prepare a local result after approval and before marking the attempt
    /// sent. Implementations must be safe to retry under the same operation
    /// identity and persist any metadata needed for lookup before returning.
    fn prepare_dispatch(
        &self,
        _context: &ToolContext,
        _input: &Value,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    /// Request a stop for a previously sent operation after its execution grant is revoked.
    fn stop_revoked(
        &self,
        _context: &ToolContext,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    fn cancel(
        &self,
        _context: &ToolContext,
        _input: Value,
    ) -> impl std::future::Future<Output = Result<Progress>> + Send {
        async move { Ok(Progress::Unknown) }
    }
    fn descriptor(&self) -> ToolDescriptor;
    /// Return a receipt for a known effect or rejection. The runtime classifies
    /// `InvalidToolInput`, `PermissionDenied`, `NotFound`, `RequestByteLimit` and
    /// `Unsupported` as pre-effect errors. Use those variants only when the
    /// request has been rejected before execution.
    ///
    /// A transient pre-send fault can return `ExternalResult::retryable_not_sent`.
    /// An effect that may have happened requires `ExternalResult::ambiguous`.
    fn invoke(
        &self,
        context: &ToolContext,
        input: Value,
    ) -> impl std::future::Future<Output = Result<ExternalResult>> + Send;
    fn lookup(
        &self,
        context: &ToolContext,
        input: Value,
    ) -> impl std::future::Future<Output = Result<Lookup>> + Send;
}
/// Host supplies limits and business-specific diagnostic classification.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RepairPolicy {
    /// Maximum repairs of rejected final submissions and completion-tool validation.
    pub max_repairs: Option<u64>,
    /// Maximum validation repair time in milliseconds from the first validation repair.
    pub max_elapsed: Option<u64>,
    /// Stop on this many occurrences of the same observed failure, including cycles.
    /// `None` disables this stop; budget, deadline and cancellation remain active.
    #[serde(deserialize_with = "deserialize_no_progress_limit")]
    pub max_no_progress: Option<std::num::NonZeroU64>,
}
fn deserialize_no_progress_limit<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<std::num::NonZeroU64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<std::num::NonZeroU64>::deserialize(deserializer)
}
impl Default for RepairPolicy {
    fn default() -> Self {
        Self {
            max_repairs: None,
            max_elapsed: None,
            max_no_progress: std::num::NonZeroU64::new(3),
        }
    }
}
pub trait Validator: Send + Sync {
    /// Return the current identity of all mutable state checked by an
    /// acknowledgement tool. Opt in explicitly when using ValidatedAck.
    fn completion_basis(&self, _run: &RunRecord) -> Result<String> {
        Err(Error::Unsupported("validated acknowledgement basis".into()))
    }
    /// Choose the model repair surface for a final candidate rejected by this validator.
    fn repair_target(&self, _receipt: &ValidationReceipt) -> RepairTarget {
        RepairTarget::Workspace
    }
    fn repair_policy(&self) -> RepairPolicy {
        RepairPolicy::default()
    }
    fn validate(&self, run: &RunRecord, candidate: &Value) -> Result<ValidationReceipt>;
}
pub trait Finalizer: Send + Sync {
    fn finalize(
        &self,
        run: &RunRecord,
        candidate: Value,
        receipt: ValidationReceipt,
    ) -> Result<Completion>;

    /// Confirm the host's intermediate-phase operation under the current claim,
    /// after final validation and before the control store seals the phase.
    ///
    /// Use the operation ID to deduplicate retries across lease takeovers and
    /// require a confirmed receipt before returning success. A returned error
    /// leaves the phase open for retry. Hosts that perform no operation can use
    /// the default implementation. Use the claim to fence host-side writes.
    fn complete_phase(
        &self,
        _claim: &Claim,
        _operation_id: &str,
        _run: &RunRecord,
        _candidate: &Value,
        _receipt: &ValidationReceipt,
    ) -> Result<()> {
        Ok(())
    }

    /// Erase phase-owned payloads outside the control store, close old grants,
    /// and return the authorized projection for the next conversation.
    /// Called after sealing. Retry by Run and phase identity until all backends
    /// acknowledge deletion. The operation must be idempotent.
    fn prepare_next_phase(&self, _run: &RunRecord, _seal: &PhaseSeal) -> Result<PhaseInput> {
        Err(Error::Unsupported("phase payload handoff".into()))
    }
}
pub trait SecretProvider: Send + Sync {
    fn with_secret<R: Send>(
        &self,
        context: &ToolContext,
        target: &str,
        use_secret: impl FnOnce(&[u8]) -> Result<R> + Send,
    ) -> impl std::future::Future<Output = Result<R>> + Send;
}
pub trait RunStore: Send + Sync {
    /// Support for the atomic seal/scrub and fenced phase handoff.
    fn supports_phases(&self) -> bool {
        false
    }
    fn seal_phase(
        &self,
        _claim: &Claim,
        _expected_revision: u64,
        _output: Value,
        _receipt: ValidationReceipt,
        _now: u64,
    ) -> impl std::future::Future<Output = Result<RunRecord>> + Send {
        async { Err(Error::Unsupported("intermediate finalization".into())) }
    }
    fn open_phase(
        &self,
        _claim: &Claim,
        _expected_revision: u64,
        _input: PhaseInput,
        _now: u64,
    ) -> impl std::future::Future<Output = Result<RunRecord>> + Send {
        async { Err(Error::Unsupported("intermediate finalization".into())) }
    }
    /// True when successful finalization atomically clears the run's transcript
    /// and preserves account, attempt and completion metadata.
    fn supports_transcript_purge(&self) -> bool {
        false
    }
    /// Extend the current owner's lease without changing RunRecord::revision.
    /// `Renewed` returns the persisted Claim. Checkpoint CAS remains valid
    /// across same-generation heartbeats.
    /// `Released` confirms this claim sealed an intermediate phase while
    /// its lease was valid at `now` and no new claim has been issued.
    /// Neither result grants access beyond the current owner fence.
    /// Expired leases and mismatched worker/generation return OwnershipLost.
    /// `now` is Unix milliseconds and `lease` is a nonzero duration in
    /// milliseconds; the expiry only moves forward (`max(old, now + lease)`).
    fn renew(
        &self,
        claim: &Claim,
        now: u64,
        lease: u64,
    ) -> impl std::future::Future<Output = Result<RenewOutcome>> + Send;
    /// Strongly consistent lookup of the original request: an equal spec finds
    /// its run, a conflicting spec returns Conflict, and None proves absence.
    fn find_request(
        &self,
        spec: &RunSpec,
    ) -> impl std::future::Future<Output = Result<Option<RunHandle>>> + Send;
    /// Atomically admit a request or return the run for the same original spec;
    /// concurrent equal requests must never create more than one run. Children
    /// of phased Runs must be started with `admit_child`.
    fn start(&self, spec: RunSpec) -> impl std::future::Future<Output = Result<RunHandle>> + Send;
    /// Fence the parent and atomically persist a child, queue entry, lifetime slot,
    /// and its handle in the parent operation. Equal input is idempotent; any
    /// changed spec (including account/config) conflicts. For a phased parent the
    /// logical key and receipt are scoped to the current open phase. For an
    /// unphased parent existing receipts remain readable after cancellation or
    /// deadline. Ancestor Session reuse is rejected. No external send occurs.
    /// Trusted persistence boundary: callers must authorize through Runtime or
    /// host policy before entering the transaction; the store invokes no policy.
    fn admit_child(
        &self,
        claim: &Claim,
        operation_key: &str,
        spec: RunSpec,
        now: u64,
    ) -> impl std::future::Future<Output = Result<RunHandle>> + Send;
    fn get(&self, run: &RunHandle) -> impl std::future::Future<Output = Result<RunRecord>> + Send;
    /// Look up a Run for an embedded protocol adapter. Stores that also admit
    /// execution-service roots must return NotFound for those roots.
    fn get_embedded(
        &self,
        handle: &RunHandle,
    ) -> impl std::future::Future<Output = Result<RunRecord>> + Send {
        self.get(handle)
    }
    /// `now` is Unix milliseconds and `lease` is a nonzero duration in
    /// milliseconds; the owner is valid while `now < lease_until`.
    /// Returns `Pending("terminal settlement")` during a terminal settlement
    /// backoff. The current retry time is available in the Run record.
    fn claim(
        &self,
        run: &RunHandle,
        worker: &str,
        now: u64,
        lease: u64,
    ) -> impl std::future::Future<Output = Result<Claim>> + Send;
    fn check(
        &self,
        claim: &Claim,
        now: u64,
        new_work: bool,
    ) -> impl std::future::Future<Output = Result<RunRecord>> + Send;
    fn checkpoint(
        &self,
        claim: &Claim,
        expected: u64,
        checkpoint: Checkpoint,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn cancel(
        &self,
        run: &RunHandle,
        reason: &str,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    /// The runtime's cancellation entry point. Check the owner and accept
    /// cancellation atomically. Hosts with separate authority can use cancel.
    fn cancel_claim(
        &self,
        claim: &Claim,
        reason: &str,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn terminate(
        &self,
        claim: &Claim,
        terminal: Terminal,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn finalize(
        &self,
        claim: &Claim,
        completion: Completion,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn wait(
        &self,
        claim: &Claim,
        reason: &str,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn cleanup(
        &self,
        claim: &Claim,
        stop: Progress,
        cleanup: Progress,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
}
pub trait BudgetAuthority: Send + Sync {
    fn create_account_with_policy(
        &self,
        tenant: &str,
        limit: Amount,
        parent: Option<String>,
        policy: AccountPolicy,
    ) -> impl std::future::Future<Output = Result<String>> + Send;
    /// Fenced, zero-charge finalization admission; does not authorize new I/O.
    fn finalization_allowed(
        &self,
        claim: &Claim,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn exhaust(
        &self,
        claim: &Claim,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn create_account(
        &self,
        tenant: &str,
        limit: Amount,
        parent: Option<String>,
    ) -> impl std::future::Future<Output = Result<String>> + Send;
    fn account(&self, id: &str) -> impl std::future::Future<Output = Result<Account>> + Send;
    fn remaining(
        &self,
        claim: &Claim,
        now: u64,
    ) -> impl std::future::Future<Output = Result<Amount>> + Send;
    fn warnings(
        &self,
        claim: &Claim,
        now: u64,
    ) -> impl std::future::Future<Output = Result<Vec<Warning>>> + Send;
}
pub trait OperationStore: Send + Sync {
    /// Atomic append or resolution under the operation and owner fence.
    fn approval(
        &self,
        _claim: &Claim,
        _operation: &str,
        _update: crate::ApprovalUpdate,
        _now: u64,
    ) -> impl std::future::Future<Output = Result<crate::ApprovalEntry>> + Send {
        async { Err(Error::Unsupported("operation approval ledger".into())) }
    }
    /// Persist a final adapter result under the current claim without settling.
    /// A complete saved result is immutable and can be recovered by a successor.
    /// The result releases the send slot for models, compaction, tools, and retries.
    /// Incomplete evidence retains reservations; stale observations never authorize
    /// settlement. After settlement, result is canonical and temporary copies clear.
    fn observe_result(
        &self,
        claim: &Claim,
        id: &str,
        result: ExternalResult,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    /// Record a failed lookup under the active claim, without changing the receipt.
    fn record_lookup_failure(
        &self,
        claim: &Claim,
        id: &str,
        failure: LookupFailure,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn proven_unsent(
        &self,
        claim: &Claim,
        id: &str,
        scope: &str,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    /// Close a never-sent external attempt with zero usage. Atomically release
    /// its reservation and dispatch slot, and keep a failed audit record.
    /// Requires the current claim. A body-released attempt needs external
    /// settlement evidence, even if it has no receipt yet.
    fn abort_unsent(
        &self,
        claim: &Claim,
        id: &str,
        now: u64,
    ) -> impl std::future::Future<Output = Result<ExternalResult>> + Send;
    /// Close an unsent attempt at its admission limit. The same owner
    /// generation may release its reservation even at lease expiry.
    fn abort_unsent_at_limit(
        &self,
        claim: &Claim,
        id: &str,
        now: u64,
        _code: &str,
    ) -> impl std::future::Future<Output = Result<ExternalResult>> + Send {
        self.abort_unsent(claim, id, now)
    }
    /// Atomically reserve the Run and selected shared account chains, pin the
    /// distinct accounts, and save the external intent before sending.
    /// ChildRun is rejected: internal children must use admit_child.
    /// A resource extension requires the matching settled lease and a single
    /// successor per source operation, checked in the admission transaction.
    fn begin(
        &self,
        claim: &Claim,
        request: DispatchRequest,
        now: u64,
    ) -> impl std::future::Future<Output = Result<Operation>> + Send {
        async move {
            self.begin_with(claim, request, ReservationOptions::new(&|| now, None))
                .await
        }
    }
    /// Samples the reservation timestamp with the admission locks held.
    /// A window mismatch returns SelectBudgetAgain and rolls back admission.
    /// An existing attempt uses its stored account set, timestamp and quote.
    fn begin_with(
        &self,
        claim: &Claim,
        request: DispatchRequest,
        options: ReservationOptions<'_>,
    ) -> impl std::future::Future<Output = Result<Operation>> + Send;
    /// Saves a proof on an unsent model or compaction intent under the current
    /// admission fence. Leave the reserved input and accounts unchanged. If a
    /// proof was already saved, return that proof and its deadline unchanged.
    fn save_model_recovery_proof(
        &self,
        claim: &Claim,
        operation: &str,
        proof: RecoveryProof,
        now: u64,
    ) -> impl std::future::Future<Output = Result<Operation>> + Send;
    fn list_operations(
        &self,
        run: &RunHandle,
    ) -> impl std::future::Future<Output = Result<Vec<Operation>>> + Send;
    fn operation(
        &self,
        run: &RunHandle,
        key: &str,
    ) -> impl std::future::Future<Output = Result<Option<Operation>>> + Send;
    /// Record dispatch while leaving body release to `begin_body`.
    /// Every send, including a proven-not-sent replay, requires a fresh fence.
    /// A replay acquires a send slot again if result recording released it.
    /// A resource extension may only be sent before the previous lease expires.
    /// An `approval` consumes that specific permit with the send fence and
    /// budget check.
    fn mark_pending_send(
        &self,
        claim: &Claim,
        id: &str,
        approval: Option<&str>,
        now: u64,
        limit: Option<(u64, String)>,
    ) -> impl std::future::Future<Output = Result<()>> + Send;

    /// Commit body release under the same locks used to settle an expired attempt.
    /// This is the only way to release a body. `now` is read inside that
    /// transaction; that one instant decides.
    fn begin_body(
        &self,
        claim: &Claim,
        id: &str,
        now: &(dyn Fn() -> Result<u64> + Sync),
    ) -> impl std::future::Future<Output = Result<()>> + Send;

    /// Settle expired unreleased attempts for a Run.
    fn settle_expired(
        &self,
        run: &RunHandle,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;

    /// Owner recovery for an operation whose saved Applied/Failed result is complete but
    /// whose usage never settled. Idempotent for the same command key, digest and
    /// typed request; returns its immutable receipt. A new key cannot claim an
    /// already recovered effect. Makes no provider
    /// call and takes no Run claim. Releases the reservation and unknown mark only by
    /// settling the corrected amount, and keeps the old usage, price basis and new usage
    /// in `Operation.recovery`. Stored evidence that still cannot be settled returns
    /// `UsageUnknown` and changes nothing. Callers authorize the operator before calling.
    fn settle_recovered(
        &self,
        run: &RunHandle,
        id: &str,
        recovery: SettlementRecovery,
        command: OwnerCommand,
        now: u64,
    ) -> impl std::future::Future<Output = Result<OwnerReceipt>> + Send;
    /// Explicit owner action that lifts the operator hold set by `settle_recovered` (or by the
    /// operator-action wait). Settling never resumes a Run; only this does. Refused with
    /// `Conflict` for a stale revision or an operation still awaiting the operator,
    /// `Closed` for cancellation/terminal state, `NotHeld` without a hold,
    /// `OwnershipLost` for a live claim, `Deadline` at/after the deadline, or the
    /// account admission error. All checks and the immutable receipt are atomic.
    /// The Run becomes `Queued`, its expired owner is cleared, and a worker must claim it.
    /// A repeated command returns its original receipt before checking current state.
    fn resume_held(
        &self,
        run: &RunHandle,
        expected_revision: u64,
        command: OwnerCommand,
        now: u64,
    ) -> impl std::future::Future<Output = Result<OwnerReceipt>> + Send;
    /// Read-only historical lookup, independent of the Run's current state.
    /// Keys are scoped to the store (Postgres schema); hosts authorize access.
    fn owner_receipt(
        &self,
        key: &str,
    ) -> impl std::future::Future<Output = Result<Option<OwnerReceipt>>> + Send;
    /// Atomic result and settlement. Existing operations remain writable after cancellation.
    /// A certified allowance debit commits with a new settlement. A resource
    /// extension settles against its pinned resource and expiry.
    fn record(
        &self,
        claim: &Claim,
        id: &str,
        result: ExternalResult,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotRequest {
    /// Quota group shared across operation kinds, tenants and Runs.
    pub provider_quota_group: Option<String>,
    pub key: String,
    pub tenant: String,
    pub run: String,
    pub kind: OperationKind,
}
#[derive(Clone, Debug)]
pub struct QueueEntry {
    pub key: String,
    pub tenant: String,
    pub scheduling: SchedulingPolicy,
    /// Absolute Unix milliseconds; at or after this time `dequeue` expires the
    /// entry with `QueueTimeout`. A Run without a deadline waits `CAPACITY_WAIT_MS`.
    pub deadline: u64,
}
/// Store-wide admission and operation concurrency configuration.
///
/// The default limit in each operation map is Run 16, Model 8, Tool 8,
/// Sandbox 2, ChildRun 4, Retry 8, and Compaction 2. Raising concurrency
/// requires headroom in every applicable scope. An absent operation kind or
/// a zero limit in any applicable scope disables admission into that scope.
#[derive(Clone, Debug)]
pub struct Capacity {
    /// Concurrency for host-assigned provider quota groups (empty by default).
    /// An unconfigured group has zero capacity.
    pub provider_quota: BTreeMap<String, usize>,
    /// Store-wide concurrency by operation kind.
    pub global: BTreeMap<OperationKind, usize>,
    /// Concurrency per tenant by operation kind.
    pub tenant: BTreeMap<OperationKind, usize>,
    /// Concurrency per Run by operation kind.
    pub run: BTreeMap<OperationKind, usize>,
    /// Store-wide queue capacity (default 64). Execution-service admission
    /// counts all unfinished service Runs against this bound.
    pub queue: usize,
    /// Per-tenant queue capacity (default 16). Execution-service admission
    /// counts all unfinished service Runs for the tenant against this bound.
    pub tenant_queue: usize,
    /// Unfinished service Runs per tenant and authenticated principal (default 8).
    pub service_principal_queue: usize,
    /// Concurrent execution-service Runs per tenant and authenticated source (default 8).
    pub service_source_runs: usize,
    /// Concurrent execution-service Runs per tenant and authenticated principal (default 8).
    pub service_principal_runs: usize,
}
impl Default for Capacity {
    fn default() -> Self {
        let limits = BTreeMap::from([
            (OperationKind::Run, 16),
            (OperationKind::Model, 8),
            (OperationKind::Tool, 8),
            (OperationKind::Sandbox, 2),
            (OperationKind::ChildRun, 4),
            (OperationKind::Retry, 8),
            (OperationKind::Compaction, 2),
        ]);
        Self {
            provider_quota: BTreeMap::new(),
            global: limits.clone(),
            tenant: limits.clone(),
            run: limits,
            queue: 64,
            tenant_queue: 16,
            service_principal_queue: 8,
            service_source_runs: 8,
            service_principal_runs: 8,
        }
    }
}
pub trait Scheduler: Send + Sync {
    fn acquire(&self, request: SlotRequest)
    -> impl std::future::Future<Output = Result<()>> + Send;
    fn release_slot(&self, key: &str) -> impl std::future::Future<Output = Result<()>> + Send;
    fn enqueue(&self, entry: QueueEntry) -> impl std::future::Future<Output = Result<()>> + Send;
    fn dequeue(
        &self,
        now: u64,
    ) -> impl std::future::Future<Output = Result<Option<QueueEntry>>> + Send;
}
pub trait ControlStore: RunStore + BudgetAuthority + OperationStore + Scheduler {}
impl<T: RunStore + BudgetAuthority + OperationStore + Scheduler> ControlStore for T {}

```
