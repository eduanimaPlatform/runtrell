# Workspace・Artifact・検証・context(data schema 4)

2aの未実装WorkspaceStore/ArtifactStoreを、actor（tenant/Run/Agent）に結び付くAccessで置き換える。RunStore/OperationStore/BudgetAuthority/Schedulerのtraitは変更しない。所有者以外は既定拒否。子Runの共有は信頼済みhostがRunRecord.parentを照合して版付きgrantを発行する。共有は読取/更新を分け、更新後の再共有を必要とする。

namespaceごとにmanifest revisionをCASし、一括write/delete/exact-replaceは全件を検査して1回commitする。ファイルrevisionはnamespace commit revisionを使いABAを防ぐ。snapshot hashはnamespace・revision・ソート済みfile manifestへ結び付く。copyの入力snapshotを固定し、回収はそのsnapshotと現行manifestの一致を条件とする。削除も明示Changeとして回収する。無関係なnamespaceは独立する。

保存受付はStagedでありread/finalize対象外。commit成功のみSaved。in-memoryはprocess内保証。local FSはrootのdirectory FDからNOFOLLOWで各componentを開き、固定名状態fileをrename/fsyncで更新する。symlink/hardlink/非regular fileを拒否。namespace単位のOS lockを持ち、複数instance/process間でもCASする。論理pathをOS pathに使わない。root設定自体もcomponentごとにNOFOLLOW。容量/保持/削除はWorkspace/中間/最終Artifact/checkpoint/logを別policyで設定する。期限到達は削除許可の条件で、自動消去完了ではない。

Artifactは保存済み不変blob・manifest・生成元を持つ。外部参照と範囲read/打切り表示でcontextへ全文を入れない。Validatorはhostが登録するRust実装で、Workspace内の実行fileを検証器としてロードしない。診断はcode/severity/artifact/file/field/span/cause/hint。検証証跡は対象hash・manifest・basis/config/validator版へ結び付けてstoreに保存する。Finalizerは現在のsnapshotと信頼済みreceipt集合を同じnamespace transactionで検査し安定completion IDを保存する。構造化判断にも同じTargetを用い、ファイルを要求しない。業務ownerへの反映とRun成功は2aの別barrier。

contextは開始revision/high-waterを固定し、構造化した目的・制約・未完了操作・Artifact/出所を保持する。圧縮は完全な成功応答のみCAS保存。途中のappendでrevisionが進めば拒否し、元履歴を保持する。要約要求はRuntime.dispatchのCompactionとして予約・記録する。promptは自社文面。tool catalogはモデルに提示したdescriptor全体のdigestを固定、現行実装と一致しなければ拒否し、現在policyも毎回照合する。toolは既定直列、競合範囲と版CASを宣言する。

## 初期backendの具体的な制約

論理pathはportable ASCII（英大小文字・数字・`._-/`）を受け付け、空component・`.`・`..`・絶対path・backslashを拒否する。manifest内のfile/親directoryについて大小文字だけ異なる別名も拒否し、`Cargo.toml`等の普通の大文字名は利用できる。同一fileへの複数exact-replaceは各digestを開始内容へ照合し、staging上で順番に置換して1commitする。

Configure a dedicated local root using its resolved path. The backend rejects
symlinks in the root path. The logical path is independent of the operating
system path. The Run JSON envelope contains each agent's namespace state,
including inline bodies and metadata for external bodies. Its physical key
is derived from the Run handle. The local root requires a valid
`.run-envelope-v1` marker. Initialization takes the `.layout-lock`; use a fresh
root when changing an incompatible layout. The Run lock permits cleanup of
abandoned `stage-*` state files without exposing unpublished state. The local
backend reads the complete metadata envelope. External body ranges are fetched
from the attached body source.

retentionは2a Clockと同じUnix millisecond（`ClassPolicy.retention`は期間で既定86_400_000 = 1日、`retention_until`・staging `expires_at`は`now + retention`のsaturating加算）。削除は`now >= retention_until`で可能になり、Final確定済みはFinal policyのretentionをさらに加えた時刻以降（既定で保存時刻から合計約2日）。fake clockの境界試験は`crates/runtrell/tests/data.rs`。class cleanupは保持中staging・保持中/確定済みblobが残ればPending。確定済みblobはFinal policyも適用した個別deleteを使う。Workspace/Checkpointの全体削除にはowner、期待revision、明示retain境界が必要。Run終端を自動削除許可にしない。context圧縮は明示`Runtime::compact_context`と通常loopの自動接続を提供する。hostがRunSpec.compactionで閾値を設定し、ModelPort.compaction_limitsでモデルを選ぶ。通常loopの原履歴・summary・採用済みモデル入力は同じRunのcheckpointに保存し、再開でも復元する。protocolのtool処理は保持し、summaryを別Runへコピーしない。

## File tool input bounds

`runtrell-files-4` の descriptor は接続された `StandardToolStore::policy()` から範囲を生成する。

| tool / field | 宣言する範囲 |
| --- | --- |
| list / limit、search / limit | 1..=max_entries |
| read、artifacts.read / length | 1..=max_read（byte） |
| search / query | 非空、最大4096 UTF-8 byte（DataStoreと共有する定数） |
| search / max_bytes | 128..=max_read（下限はDataStoreと共有する定数） |
| read、write、delete、exact_replace / path | 1..=1024 ASCII byte、各component 1..=128、正規相対path |
| write / text | Workspace class の max_bytes を maxLength へ反映 |
| exact_replace / edits | 1..=max_edits |
| exact_replace / old_text、new_text | 各 max_edit_bytes を maxLength へ反映、old_text は非空 |
| revision、offset、expected_revision | u64 の非負範囲。write の expected_revision は明示nullも許す |

JSON Schemaの `maxLength` はUnicode文字数であり、UTF-8 byte数や複数editの合計量を表現しない。
文字数上限は同じpolicy値から生成する必要条件であり、byte単位の十分条件とはしない。
queryは最大4096 UTF-8 byte、全editのold_text/new_text合計はmax_edit_bytes、
全toolのJSON直列化入力はmax_edit_bytes、Workspace全file合計はclass容量という実検査を維持する。
これらの意味をschemaのdescriptionにも提示する。空のnew_textやwrite textは有効。
cursorは保存済みpageの値を使い、offsetは現在のfile/blob長との実行時照合を行う。
ArtifactRefは保存済み参照をそのまま返す。所有権・digest・metadata・manifestの照合は実行時に行い、
不一致を引数範囲の修復へ分類しない。

モデル向けの `files.read` と `artifacts.read` は、保存層の `ByteRange` をそのままJSONへ直列化しない。
成功時は範囲のUTF-8文字列を `text`、`offset`、`total`、`truncated` として返す。
`artifacts.read` は参照・所有権・hashを保存層で検証した後、`text/*`、`application/json`、
`application/xml`、`application/*+json`、`application/*+xml` に限って文字列を返す。
PDF・画像・未知のmedia typeは `BINARY_ARTIFACT` の型付き失敗とし、本文を返さず、
`document.view` または画像入力を案内する。許可されたmedia typeでも、選択した範囲が
正しいUTF-8でなければ `NON_UTF8_TEXT`、NULなど通常の文章に不要な制御文字を含めば
`BINARY_TEXT` とし、lossy変換しない。
host向けの `WorkspaceStore` / `ArtifactStore` のraw-byte読取り契約は維持する。
`StoredOutputTool` のモデル向けpreviewもUTF-8文字列へ投影する。
tool出力上限は `descriptor.max_output_bytes` と直列化後のJSON byte数を比較してから
履歴へ追加する。モデル文脈・予算の上限は変更しない。

schema違反は通常のtool_repairでモデルへ返し、実行時のPAGE_LIMIT／RANGE_LIMIT／SEARCH_LIMIT／EDIT_LIMITも
policy値入りの固定hintで修正可能にする。容量・保存上限・INPUT_LIMIT・SEARCH_MATCH_TOO_LARGE・権限・storageは終端のまま。
非既定policyの境界試験でschema宣言とDataStoreの検査を照合し、Unicodeのbyte超過は実行時修復を試験する。
Memory/Pgの共通driver試験は空query→schema失敗結果→修正search→成功と、Unicode byte超過→実行時失敗結果→修正→成功を保証する。
PgはControlStoreであり、この試験でもfile bytesはDataStore::memoryが保持する。

`files.exact_replace` の `expected_revision` はワークスペース全体の版。
`files.list` の各 entry の版はファイル版で、`files.read` や `files.write` に使う。
`CONFLICT` では同じアクセス権で取り直したワークスペース版と、要求対象の
ファイルの digest・ファイル版を返す。複数の対象があれば digest が古い最初の
編集を優先し、残りの版と hash は `files.list` で確認できる。再試行もCASで照合する。
この版と digest は編集権限に含まれるCAS用の情報。失敗応答で他のパスやファイル一覧は公開しない。
`MULTIPLE_MATCHES` は対象の編集番号と重複を含む一致数を返し、固有になるまで
前後の文脈を広げるよう案内する。`NO_MATCH` は対象の編集番号を返し、空白・改行を
含めて現在のファイルからコピーするよう案内する。本文と指定された文字列は
失敗応答に含めない。

## Backend契約の拡張（rt-3c）

標準ツールはWorkspaceStore/ArtifactStoreと証跡用traitを要求し、具体backendを要求しない。Savedは不変blobとmanifestの照合後、Finalizedは現在版・hash・保存済み証跡を照合したcommit markerの保存後にだけ公開する。blob保存、manifest公開、証跡保存、確定marker、Run終端は順序付きの別境界とし、分散transactionを要求しない。adapterは各境界をCASし、応答喪失後は同一IDで再照会する。stagingは所有namespaceと期限を持ち、未確定データだけを所有者が期限後に回収する。確定済みデータをstaging GCの対象にしてはならない。

JSON SchemaはDraft 2020-12を共通実装で検証する。formatを検証し未知formatを拒否、参照は文書内fragmentのみ。未知keyword、別draft、外部参照、未対応vocabularyは構成エラーとする。診断のpathはinstance JSON Pointer、schema_pathはschema JSON Pointerを表す。業務基準・修正可否の具体的なcodeはhostが供給する。


Namespace data schema 4 records each staged item's owner, ID, body descriptor,
class and expiry. `staged` reopens a token and `save` retries publication under
the same ID. Explicit staging cleanup removes expired unpublished metadata.
Hosts coordinate object-store cleanup with the metadata lifecycle, including
keeping live operation receipts available across worker loss.

`NamespaceBackend` uses CAS on the opaque Run envelope. A separate body source
can hold original and generated bodies. A Run erasure publishes an empty
namespace set and durable tombstone. Later data transactions return `Closed`.
A lost acknowledgement can be reconciled by observing or retrying the
tombstone. An object put and the metadata CAS have separate commit boundaries.

外部`NamespaceBackend`は保存済みkeyを列挙できない。Run envelope形式の導入時は旧namespace形式のkeyと隔離した新規backend prefixまたは空のbackendを必須とする。旧prefixをそのまま接続すると旧本文を発見・消去できないため、運用上禁止する。payloadにはRun envelope schemaを含め、異なる形式は拒否する。

## 安定IDのraw-byte保存（rt-3f）

`ArtifactStore::stage_named`はhost指定の`ArtifactSpec`（namespace内の非空ID、media type、DataClass）と任意のraw bytesを受け、`save`でSavedを公開する。WorkspaceStoreとの組合せはStandardToolStoreで利用できる。IDはOS pathとして扱わない。同ID・同bytes・同media type・同classのstage再試行は元のstagingを返し、save再試行は元のArtifactRefを返す。bytesまたはmetadataが異なればConflict。再試行で期限・manifest・revisionは更新しない。保存済みIDへのstageも可能で、続くsaveは既存Artifactを返す。ランダムIDのstage/putはapplication/octet-stream、store_outputはapplication/jsonを使う。

安定IDはtenant/Run/Agentのnamespaceに属する。他namespaceから元namespaceのIDをstage/save/readする権限は付与しない。同じ文字列を自分のnamespaceで使うことは独立したArtifactであり、他Runの参照にはならない。stage_namedは所有者専用。既存の明示共有によるread契約は維持する。

stage応答後・save応答後のclient停止と再openでは永続状態から同じIDを再開する。外部CASの応答喪失でも同IDを再送できる。保存完了と耐久性の範囲は既存backend契約どおり。未公開stagingの期限後GC・明示削除後にはIDの記録を保持しないため、永久の重複排除ではない。Memoryの再openは共有状態の再接続でありprocess耐久ではない。Local/fake外部storeの共通suiteはclient再openを試す。追加のLocal子process試験はstage/save応答直後にデストラクタなしでprocessを終了して別processから復元する。SIGKILL・電源断の試験ではない。PostgreSQL adapterは制御台帳専用でArtifact保存を提供しない。

Schema 3 introduced explicit media types in `Staged` and `ArtifactRef`.
Schema 4 retains these fields and can persist external body metadata. The
control and checkpoint schema versions are independent.

## rt-5：コード実行への限定copy

ExecutionToolの入力`files`は正確な論理pathの集合であり、未指定fileを読取ったり実行環境へ渡したりしない。`ExecutionRequest.workspace_base`に全WorkspaceのCAS基準、`input`に選択fileのmanifest、`input_files`にそのbytesを固定する。namespace・revision・選択manifestの所属・各fileのhash/bytesを検査し、読取前後に全snapshotを照合する。全Workspaceを渡す低水準freeze_workspaceはworkspace_baseを必要とせず、input自体がCAS基準になる。旧保存形式の読替えではない。

成果物は明示`outputs`だけを受理し、backendの予期しないpathは保存しない。停止後のbounded出力は先に安定IDのIntermediate Artifactへ保存し、全WorkspaceのCASを用いてmergeする。競合・取消・権限失効では`saved=false`と`save_error`を返し、Artifactと実行台帳のcopyを保持する。`saved=true`のときだけ保存済みWorkspaceの版とfile manifestを返す。mergeの成功からoperation結果記録までのWorker停止は再実行せず、元CASでの再保存が競合すれば保存状態を保守的に未確認と報告する。保存済み内容を巻き戻さない。Artifact retentionはhostのStoragePolicyに従う。

`document.view` can open a logical Workspace file at its listed revision.
Its ordinary tool result supplies a fixed reference for authorized model input.
See [document views](document-view.md) for the input shape and media handling.


## External bodies (data schema 4)

A host can retain immutable input versions in its file service and link them
with `DataStore::link_external`. The namespace stores the opaque version ID,
byte length, SHA-256 and media type. The Run, agent, logical path and revision
remain the workspace authorization and concurrency boundary. Register the source
using `DataStore::with_body_source`. A host authenticates the original version
and checks its actor's access before linking. Model input cannot create links.

Implement `BodySource::read_range` using the trusted `Access::actor()` and
`Access::namespace()` to authorize the exact version at the file service on
each call. Handle a zero-based, end-exclusive byte interval and return exactly
that interval with a bounded response and deadline. Use `PermissionDenied` for
denial, `NotFound` for an absent version, `Conflict` for a version or integrity
mismatch, and `Storage` for transport or service failures. A source never
receives provider credentials or model-chosen URLs.

Configure the store with `DataStore::with_preparation_budget` using the same
budget as the worker. Before calling a source, the store reserves space for
the result and the source's peak working set. Override
`BodySource::read_peak_bytes` when the source uses more memory than the chunk
it returns. The estimate must cover both verified reads and cache misses for
the declared body size. The source receives a borrowed `MemoryReservation`
and can share it with work that outlives the callback.

Workspace and artifact range reads return a `ByteRange` that owns the
reservation, and full-body reads return `PreparedBytes`. Consume a borrowed
slice or transfer the entire result. `PreparedBytes::into_parts` separates
its bytes and reservation for callers that need to move both into their own
type. When a higher-level operation has already reserved its peak, use
the reserved read method to pass the same reservation. A cache can retain
bytes and their reservation as one entry. For an exclusively held reservation,
`MemoryReservation::split_off` transfers permits to the cache entry so the
remainder can return to the worker. Evict entries before waiting for capacity
they occupy. Fence old fills at ownership handoff, and keep a cache entry's
reservation alive while a reader still shares its bytes.

The source must serve the exact immutable version for every range. Runtrell
verifies the full length and SHA-256 before exposing bytes on the first read
of a version in a `DataStore`. A bounded cache shared by its clones remembers
successful verification per namespace and body identity. While an entry is
cached, Runtrell trusts the version and fetches only the requested interval,
checking the length of each chunk. Reading the entire body still fetches every
byte. Eviction requires full verification again, and concurrent first reads
may each verify the same version. Snapshots and namespace authorization do not
call the body source.

Attaching a body source sets the inline cap to the configured maximum range
length by default. Override it with `DataStore::with_inline_body_limit`. New
workspace writes above the cap need a link. Larger artifacts spill into the
same object store. Implement
`BodySource::put` as an idempotent immutable write for the version ID
Runtrell supplies. `Staged::body` may be inline or external. Small
checkpoint receipts use their separate class capacity. If a host implements
`BodySource::delete`, it should invoke it only after checking that staged
and saved metadata no longer reference the derived version. Reclaim
unreferenced puts with host-side lifecycle management, including puts whose
namespace CAS failed. Linking, unlinking and erasing run metadata do not
delete the host's original file versions.

Workspace listing includes linked versions by path and reads only metadata.
Text search considers inline and linked bodies in path and line order. The
same namespace grants apply, and the body source authorizes each external range.
Search uses the verified range reader and never writes linked content into the
workspace. It skips bodies that are not UTF-8 or that contain a NUL byte.
Exact replacement still requires an inline entry.

Each search page scans at most the configured Workspace class capacity
(16 MiB by default), including bytes read to verify an external version.
Each external range is limited by `StoragePolicy::max_read`. A page can be
empty and still have a continuation cursor when it reaches the scan budget.
A single body larger than the scan budget returns `SEARCH_SCAN_LIMIT`. Use
the cursor from the previous page with the same query and workspace revision.
The separate `max_bytes` argument limits the serialized result page.

Create a fresh namespace store for schema 4 and relink originals before
starting new Runs. Schema 3 metadata is rejected. PostgreSQL control and
queue schema 11 is initialized separately. Neither the range source nor a PostgreSQL body
table is required for hosts using inline storage only.
