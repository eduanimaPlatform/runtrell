# 共有予約・並列制御

Configure global, tenant, and Run limits for each operation kind through
`Capacity`. Starting work and work awaiting confirmed stop occupy slots. A
process-local semaphore can limit a worker's own work. Shared capacity is
enforced by the store across workers and processes.

Each dispatch reserves against the Run account, the shared accounts selected
by the host, and all their ancestors in one transaction. Settlement uses the
same stored set of distinct accounts. Unknown reservations remain until
reconciliation or settlement. The host supplies the reservation-denial policy
and the account's enabled axes, warnings, unknown-usage continuation, and
post-budget finalization policies. See [budget policy](budget.md).

With a reservation held, host waits share the attempt's deadline and
cancellation guard. The guard reads the current lease when a claim deadline
arrives. The store atomically admits the body or closes the unreleased attempt
at zero usage and returns its reservation and dispatch slot. Once the body is
admitted, its accounting follows the external result and recovery path.

ModelLimitsはcontext/max_output/min_max_output_tokensと価格snapshotを持つ。Shrink選択時だけ残予算へ出力capを縮め、hostのmin_output_budget_tokensと接続先が受理するmax_output指定下限の両方を守る。いずれも実生成token数の下限は保証しない。他の方針は物理上限までの要求が予約できなければ拒否する。費用は整数で計算し、自動価格取得はしない。警告到達とSystemNoteは同じtransactionで保存する。閾値を飛び越えた場合は最高値を通知し、再開・別Runで再配送しない。

queueは全体・tenant上限、待機deadline、SchedulingPolicy(priority, weight)を保存する。tenant巡回を最優先し、tenant内では高いpriorityを先にする。従来同様scheduler全体の連続優先選択を数え、weight（正の有限値）だけ連続優先した後は、最も古い低優先要求を選び飢餓を防ぐ。等priorityはFIFO。優先度をpurpose等の業務文字列から推測しない。MemoryとPostgresは同じqueue_indexを使い、巡回位置・連続選択数を保存する。期限切れはQueueTimeoutで除去、取消も除去する。slot不足でI/Oを始めず、呼出し元へ機械的Waitingを返す。lease切れだけでは外部停止と扱わず、照合確認前に再割当しない。

障害retryはpolicyで最大attempt数、backoff、累積待機時間を設定し、provider rate limitを尊重する。Runのturn/tool回数の既定上限は置かない。hostの既定deadlineも設定しない。非同期jobはPendingを返しworker占有を解く。厳密なCPU/RAM/停止保証が必要なnative toolは適合ExecutionBackendへ配置する。
Follow the [provider retry contract](providers.md#explicit-transient-http-failures)
for explicitly transient Model failures. An ambiguous result requires outcome
recovery before any replay. Recording the completed send frees concurrency
permits, while unknown usage keeps the attempt's cost reserved.

For scheduling after a lost model response, see
[unknown outcome recovery](execution-boundary.md#recovering-an-unknown-model-outcome).

## 参照adapterの配置

MemoryStoreのmutexは短いtransactionだけを保護し、モデル/toolのawait中には保持しない。独立したRunのI/O全体をglobalに直列化しない。実DB adapterではaccount祖先の安定したlock順、Run/operation CAS、共有slotのunique制約を実装し、複数processから試験する。

Check the finite queue capacity at admission. The scheduler orders work by
tenant rotation and priority. Workers claim a selected Run, and a recovery
worker can also claim a known Run directly. Acquire operation capacity with
the durable intent. Work still executing externally holds its permit through
completion or confirmed stop. A ChildRun holds its lifetime slot until it
reaches a confirmed terminal state.

Clockの時刻・deadline・timeout・lease・backoff・retry_after・retentionは同じ単位、すなわちUTC Unix millisecond（期間はmillisecond）としてhostが実装する。秒を混ぜない（詳細は[api](api.md#時刻と期間の単位)）。fake clockは0起点の仮想時刻である。leaseの延長、jobの照会、retry待機はRoot Run期限や共有予算を新しくしない。Clock::wait_untilによりI/O待機を打ち切っても、外部停止とは扱わない。2dの[ExecutionBackend](execution.md)は対応能力を照会し、非対応の厳密なCPU/RAM/停止要件を拒否する。Future timeoutは実停止のreceiptではない。

2bのファイルtoolはRun内で既定直列。descriptor.conflict_scopeはnamespace、operation.scopeは提示descriptor全体のdigestを固定し、復旧時も実装版/account/schema/認可scopeを照合する。ファイルの競合はnamespace revisionとfile revision CASで拒否する。memoryのmap lockはnamespaceの検索だけ、localのroot gateはnamespace directoryを開くまでで、実データI/O中はnamespace別lockだけを保持する。並行Run全体のglobal I/O lockは置かない。


## I/Oを待つ境界

ControlStore・WorkspaceStore・ArtifactStore・ContextStore・Tool/ModelPort等のfutureはSendを保証する。RegisteredToolの型消去後も維持する。RuntimeはArc所有のValidator/Finalizerをspawn_blockingへ出し、EvidenceStoreの同期I/OがTokio workerを占有しない。ValidationToolも同じ境界を使う。DataStoreは同期NamespaceBackendを使う参照実装として、async経路の同期CAS/readをblocking poolへ出す。native async保存adapterは保存traitを直接実装する。同期APIの直接呼出しやhost提供のPolicy・Observer・input_upper_bound等の短い同期callbackでnetwork I/Oを行う場合はhost側で境界を用意する。

`heterogeneous_runs_yield_during_async_storage_and_sync_evidence_io`はworker 1本のmulti-thread Tokioで6 Runをspawnし、同期計算Tool・非同期job・標準FileToolと、Barrierおよびtimerを実際にawaitするfake WorkspaceStoreを組み合わせる。同期validator/finalizerの遅延中もheartbeatが進むことを確認する。これはboundedな進行保証試験であり、大量・長時間の性能benchmarkではない。

子待機はRuntime::join_childまたはdriveの標準Waitingへ戻り、親の実行用Run slotを同じstore transactionで返す。Workerはそのslotでqueueの子を実行できるため、対応最小構成はRun/Model/Tool/ChildRun各1・queue1である。子の寿命slotは終端・精算・停止/cleanup確認まで保持し、親の実行slotと混同しない。親の再開は現在claimでjoin/driveする。祖先と同じSessionを子へ渡す構成は受付前にInvalidで拒否し、Session先行待ちと親joinの循環を作らない。
