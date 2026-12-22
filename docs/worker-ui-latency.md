# Worker UI レイテンシ改善: 第1フェーズ対応

## 1. 対象範囲

本改修は EPUB や画像生成ではなく、以下の一般的なインタラクティブ API リクエストのレイテンシ改善を対象としています。
- `/api/list`
- `/api/global_setting`
- `/api/tag_list`
- `/api/queue/status`
- `/api/get_queue_size`
- `/api/get_pending_tasks`

基準リビジョンは develop ブランチのコミット `af60d395da1dd66705abce31b11e711dce326d7e` です。なお、本変更自体には本番環境でのレイテンシ・メモリ・CPU 測定値は含まれていません。

## 2. 主な変更点

- **D1 専用構成への切り替え**: 上記のエンドポイントでは `WorkerRuntime::build_ui` の代わりに D1 専用の軽量構成を使用します。これにより、S3 設定、ログイン資格情報、HTTP/リレー設定、ダウンローダー、レートリミッター、キューサービスの初期化を行いません（初回の認証チェックは従来通り最優先で実行されます）。インフラ全体の接続性検証は readiness チェックおよびそれらの依存関係を実際に利用するルートでのみ行われます。
- **グローバル設定の読み書き**: 既存の検証やキャッシュ無効化を含め、読み取り・書き込みともに引き続き `SettingsService` および `D1SettingsStore` を使用します。
- **更新前読み取りの最適化**: 書き込み（mutation）前の読み取りには primary 専用サービスを使用し、アイソレート設定や凍結・タグ色キャッシュをバイパスします。一方、読み取り専用の GET リクエストではレプリカセッションとキャッシュを保持します。これにより、古いレプリカやキャッシュのスナップショットが書き戻されるのを防止します。メモ帳（Notepad）の保存には条件付き primary UPSERT を導入し、同一 `object_id` に対する競合保存が発生した場合は 1 件が成功し、もう 1 件は conflict となります。全般設定は複数リクエストにまたがるアトミックトランザクションではなく、スコープ単位の read-modify-write を維持します。
- **小説リストの取得**: 検索、ソート、ページネーション、凍結/新着マーカー、JSON ペイロード形式を維持したまま、引き続き `LibraryService::list` を使用します。従来の `all=true` の挙動は本パフォーマンス修正では意図的に変更していません。
- **タグ集計の効率化**: 全小説データをデシリアライズする代わりに、SQL 内で `novel_tags` から集計します。出現頻度順は保持され、同順位の場合は従来の HashMap の走査順依存から決定論的なバイナリ順に変更されました。孤立したタグ（orphan tags）は `novels` との JOIN により除外されます。既存の HTML エスケープ、カラー割り当て、空リスト時のフォールバック動作はそのまま維持されます。
- **キュー状態取得の軽量化**: キュー状態（Queue status）は、グループ化された集計カウントと最大 1 件の実行中ジョブ（単一ジョブラベルにのみ必要）を含む 1 つの D1 バッチで取得します。待機キューのサイズに関わらず、結果は最大 14 行の集計行 + 1 件のジョブに制限されます。これは Worker に返されるデータ量の上限であり、SQLite がスキャンする行数の上限ではありません。
- **キューサイズ取得**: キューサイズは最大 2 レーンのカウントのみを返します。詳細な保留タスク一覧（pending-task）は API 仕様通り実際の行を返しますが、不要なランタイム初期化は行いません。
- **Server-Timing ヘッダーの追加**: リスト、タグ、キュー状態、キューサイズ、グローバル設定の GET 応答が成功した際、`Server-Timing` メトリックを追加します。これは I/O を含む認証後のハンドラー実経過時間（wall time）を計測するものであり、CPU 時間や D1 の SQL 実行時間そのものではありません。また、このヘッダーに SQL、タイトル、Cookie、トークンなどのリクエストデータが含まれることはありません。

※ 新たなレスポンスキャッシュ、スキーママイグレーション、外部依存、secret、ストレージバックエンドの切り替え、デプロイ設定は導入していません。S3 や Queue の設定不備があっても D1 専用のメタデータには影響しないよう、依存関係の分離を意図的に行っています。

## 3. 回帰テスト

```sh
python -m unittest discover -s worker_entry/tests -p 'test_ui_*.py' -v
node --test worker_entry/tests/ui_latency.test.mjs
cargo check --locked -p narou_worker --target wasm32-unknown-unknown
cd worker_entry && node tests/run.mjs --release
```

- Python テストは、本番の Rust ソースから抽出した SQL をインメモリ SQLite スキーマに対して実行し、参照列を検証します。すべてのステータス/レーンの組み合わせ、空データ、タグの並び順・大文字小文字・Unicode、孤立タグ、1件/複数件の実行中ジョブ、10,000 件の保留キューをテストします（Rust のコンパイルや D1 のエミュレーションは行いません）。
- Node テストは計測クライアントの検証であり、Worker 自体の挙動テストではありません。
- 専用の PR ワークフローでは、wasm ターゲットの型チェックと、デプロイ資格情報不要のローカル workerd 契約テストスイートも実行されます。

## 4. 改善前後の計測方法

両方のリビジョンで、同一のクライアント環境・データセット・Cloudflare 設定・負荷状況で計測してください。本番の資格情報はコマンドライン引数やコミット対象ファイルではなく、環境変数等の適切な方法で取得してください。

```sh
# NAROU_ADMIN_TOKEN は環境変数から読み込まれます。
# Access を利用している場合は CF_ACCESS_CLIENT_ID と CF_ACCESS_CLIENT_SECRET も設定してください。
node worker_entry/tests/ui_latency.mjs --base https://YOUR-WORKER \
  --samples 10 --output before.json

# 改善候補版を明示的に指定したテスト環境へデプロイした後に再計測します。
node worker_entry/tests/ui_latency.mjs --base https://YOUR-TEST-WORKER \
  --samples 10 --output after.json
```

- 直列の GET リクエストのみを送信します（ジョブの追加、設定の POST、並行負荷テストなどは含みません）。これらは遅延初期化されるタグカラー処理などを含む通常のエンドポイントアクセスです。
- 出力結果にはレスポンス本文や認証情報は含めず、所要時間とレスポンスサイズのみを記録します。既存の出力ファイルは上書きされません。
- リダイレクトや予期しない JSON 形式はエラーとして扱われます（Access やログインの HTML ページを誤って高速な API 成功と誤認することを防止します）。
- `headers_ms` はクライアントがヘッダーを受信するまでの時間を計測し、`total_ms` はレスポンス本文の読み込み完了までを含みます。初回リクエストは反復リクエストと分けて報告されますが、いずれもコールドアイソレートまたはウォームアイソレートの利用を保証するものではありません。わずか 10 サンプルの P95 はノイズが大きくなりやすいため注意してください。
- `--pause-ms 31000` を指定すると、既存の 30 秒キャッシュ TTL を超えるリクエストを比較するのに役立ちますが、アイソレートの破棄を強制するものではありません。同一の比較の中でアイドル時とジョブ実行中のトラフィックを混在させないでください。
- 測定結果は Workers の CPU 時間・実経過時間・エラーログと突き合わせて分析してください。D1 の `meta.duration` / `meta.timings.sql_duration_ms` はネットワーク時間を含みません。レイテンシが高い場合は、認証・設定の待機時間、D1 クエリ時間、読み取り行数、リトライ回数、提供リージョン、primary/replica の状態を調査してください。Workers のクロックは I/O 境界でのみ進むため、同期的な Wasm コードのベンチマークに `Date.now()` 単体を使用しないでください。

### 参考リンク
- [Cloudflare D1: Client API](https://developers.cloudflare.com/d1/worker-api/d1-database/)
- [Cloudflare D1: Return Object](https://developers.cloudflare.com/d1/worker-api/return-object/)
- [Cloudflare Workers: Performance API](https://developers.cloudflare.com/workers/runtime-apis/performance/)

## 5. 本改修の対象外（今後の課題）

本文や EPUB のストリーミング、アニメーション処理のメモリ消費、D1 オブジェクトストアの keyset ページネーション、全レコード投影の削減、重複する非フィルタ件数カウント、フロントエンドのリクエスト合流（coalescing）、リクエスト間のしおり保持、重いジョブの分離などは本改修には含まれません。実測による検証が行われるまで、本番環境でのミリ秒単位の短縮やメモリ削減を保証するものではありません。


## 6. 第2フェーズ: D1 書き込み経路・転送エンジンの最適化 (2026-12-22)

### D1 オブジェクト書き込み・一覧クエリ

- `D1ObjectStore::writer_for_key` は、全 `novel_access_gates` と `novel_gate_bindings` を
  UNION + `substr` で走査していた。キーの祖先 prefix を `json_each` の IN 照会へ変え、
  各 prefix 索引を SEARCH する (最長一致の `ORDER BY length(prefix) DESC LIMIT 1` は維持)。
  オブジェクトの書き込み・削除のたびに発生していた全 gate/binding の読み取りを除去。
- migration `0026_novel_sort_indexes_and_total_count.sql`:
  `novels(length,id)` / `novels(general_all_no,id)` / `novels(novel_type,id)` を追加。
  `novel_total_count` 単一行カウンタを `novels` の INSERT/DELETE トリガで維持し、
  `NovelFilter::is_unrestricted()` の total カウントだけをこの 1 行から返す。
  検索・属性・非表示などの制限付きカウントは従来どおり実 `COUNT(*)` を実行する。
- `worker_entry/tests/test_sql_access_paths.py` に EXPLAIN/SEARCH・最長一致・
  トリガ/バックフィルの回帰テストを追加 (全 SQL Python テスト 94 件成功)。

### 転送リクエストの固定費と D1 往復

- `build_transfer_service` は `transfer_library_id` の INSERT OR IGNORE と SELECT を
  1 回の D1 batch にまとめた。サイト定義は read API と同じ 30 秒 isolate キャッシュ
  (`load_site_settings`) を使う (同一 isolate のサイト更新は `sites.rs` が即時無効化する。
  他 isolate の更新は TTL 内に追従する)。
- `D1TransferJournal::release_request_leases` は、そのリクエストで execution lease を
  取得していない場合 (`claimed` が空) は DELETE を発行しない。
- Worker / Native Web のアップロードは、1 HTTP リクエストに含まれる全フレームを
  1 回の `put_records` / `put_manifest` にまとめて渡す。途中レコードの失敗時は
  従来どおり手前までの receipt と失敗内容を返し、以降のレコードは処理しない。
  Worker の upload は末尾の追加 session 再読込も廃止した。
- `TransferService::receive_claimed_records` はレコードごとの `load_session` をやめ、
  journal が確定した差分 (confirmed_bytes / revision / manifest_confirmed / finalizing) を
  メモリ上の session 行へ反映する。失敗時のみ最終状態を 1 回再読込する。
- D1 journal の `commit_chunk` は、直前の重複確認と重複する chunk の事前 SELECT を削除し、
  CAS INSERT の失敗時だけ再読込して同一 chunk の冪等再送を判定する。

### ブラウザ側のループ

- `transfer-worker.js` の `advanceUntil` / `driveImport` / `runExport` は、POST/PUT 応答が
  返す最新の SessionStatus をそのまま次の状態として使う。ハッピーパスで advance / select /
  seal / ready / publish / upload の後に毎回 GET session をしていた重複を除去し、
  412/428 の reconcile や paused/cancelled のポーリングは従来どおり GET を使う。
- `node tests/transfer_streaming.test.mjs`: 44 件成功 (リクエスト列・reconcile 回帰を含む)。

### advance の作業単位

- エクスポート snapshot は 1 回の advance で最大 16 ファイルまで (かつ 100 record /
  8 MiB 予算内) 処理する。ファイルごとの durable work key は `snapshot_file:<id>` とし、
  途中の部分チャンクは従来どおり次の advance で同じファイルから再開する。
  1 回あたりの上限は Worker のサブリクエスト上限を守るため 16 ファイルに抑える。
- 最終化 (`finalizing` ファイル) も 1 回の advance で最大 16 ファイル処理する。
- preparing phase 0 の `mark_catalog_selected` はページ内の選択/非選択キーをまとめて
  最大 2 回の journal 呼び出しにした。
- workerd の実契約テスト `worker_entry/tests/transfer.mjs` で転送フロー全体
  (33 作品の gate 保持、途中再開、状態不変条件) を再確認する。
