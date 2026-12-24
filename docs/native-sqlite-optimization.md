# Native SQLite 最適化メモ

日付: 2026-12-21

本書は、issue #74 の安定化修正の上に追加した Native 専用の SQLite 高速化経路を説明する。Worker の D1 コード、D1 マイグレーション、Worker ランタイムの挙動は変更していない。共有の `db::novel_query` セマンティクスビルダーとスキーマ契約を引き続き互換性境界とする。

## 接続設定 (`native/sqlite/config.rs`)

| 役割 | 設定 |
|---|---|
| Writer | WAL、`synchronous=NORMAL`、`busy_timeout=30s`、`journal_size_limit=64MiB`、`cache_size=-32768` (32MiB)、`temp_store=MEMORY`、`foreign_keys=ON`、ベストエフォート `mmap_size=256MiB`、準備済み文キャッシュ 128 |
| プールリーダー | `SQLITE_OPEN_READ_ONLY \| SQLITE_OPEN_NO_MUTEX`、`query_only=ON`、`busy_timeout=30s`、`cache_size=-16384` (16MiB)、`temp_store=MEMORY`、`foreign_keys=ON`、ベストエフォート `mmap_size=256MiB`、準備済み文キャッシュ 128 |
| 補助接続 | `query_only` を除いたキャッシュ・一時領域・待機ポリシー。切替時の整合調整（cutover reconciliation）とゲート権限確認で使用 |
| インメモリテスト | 準備済み文キャッシュ 128、`temp_store=MEMORY`、キャッシュ 16MiB、`foreign_keys=ON` |

`mmap_size` はベストエフォートであり、メモリマップを拒否するファイルシステムでは SQLite の既定値を維持し、接続自体は失敗させない。

## Native WAL 読み取りプール (`native/sqlite/read_pool.rs`)

`StateDb` は単一の writer 接続を保持し、最大 4 本の遅延初期化読み取り専用 WAL 接続を所有する。リーダーはプールから接続を借りて利用し、コミット済み WAL スナップショットを参照するため writer ミューテックスを待たない。プールが飽和した場合の待機は最大 2 秒とし、オープンまたはチェックアウトに失敗した場合は writer へフォールバックする構成のため、プールが読み取り経路を壊すことはない。

主な利用箇所は以下のとおりである。

- `NativeNovelRepository` の単一・複数・クエリ・検索・スキャン・件数読み取り、および `metadata_page_snapshot_sync`（高速経路は、Native SQLite の非互換モード権限が確認済みかつ保留中の転送メタデータが無い場合に限定する。互換モードと YAML モードは既存のロック付き経路を維持する）。
- `Database::refresh` による作品レコード全件再読み込み。
- `SqliteObjectStore` のメタデータ・ペイロード・一覧・アセットヘッダ／チャンク読み取り、および `NativeStore::for_narou_root` の各ストア。リースおよびすべての更新処理は、引き続き writer と既存のアクセスフェンスを経由する。

書き込みは単一 writer を維持し、`BEGIN IMMEDIATE` を使用する。プールリーダーはマイグレーションと設定完了後に開く。スキーマ遷移は既存の切替経路で扱う。ファイルシステムミラーは従来のフォールバック意味論を維持する。

## Native codec と準備済み文の再利用

- `record_map.rs` は固定された `NOVEL_SELECT_SQL` の列位置から `NovelRecord` へ直接デコードし（未使用の `author_fold` 列をスキップ）、UPSERT フィールドも事前 fold 済みのタグ値とともに参照渡しでバインドする。これにより、中間の `NovelBind` ベクタ、`BTreeMap` 列マップ、作品レコード全体のクローン、UPSERT ごとの SQL 列パースを排除した。
- 単一検索と作品レコード全件 SELECT は `LazyLock` の SQL 定数と `prepare_cached` を使用する。動的フィルタ SQL も 128 エントリの準備済み文キャッシュを共有する。オブジェクトストアのペイロード解決・一覧・チャンク・ヘッダクエリおよび `StateDb` の読み取りも同様に `prepare_cached` を使用する。
- `bulk::apply_record_diff_conn` は確認済みスナップショットから差分のある作品レコードだけを UPSERT し、消えた ID だけを削除する。タグ・凍結・一括編集において、未変更行を再バインド・再実行しない。
- `init_database()` は同一ライブラリルートに対して冪等であり、CLI エントリポイントや Web ジョブ子プロセスで従来発生していた 2 回目のデータベース全体構築を回避する。

## ローカル計測

リポジトリ内の scratch 一時ディレクトリ上で、生成した 1,000 件の作品レコード（各 5 タグ、追加 YAML フィールド 2 個）を用いて 30 回反復したデバッグビルドのマイクロベンチマーク結果を示す。

| 操作 | 1,000 件あたりの時間 |
|---|---:|
| 旧共有 codec デコードループ（SQL + 旧 codec のみ） | 145.6 ms |
| 新 `NativeNovelRepository::query_current_sync`（WAL プール + 直接デコード + SQL ソート） | 90.8 ms |
| 新 `metadata_page_snapshot_sync`（作品レコード + 件数 + ゲート） | 108.6 ms |
| 新 `Database::refresh` | 120.5 ms |

本ベンチマークはローカルのデバッグビルド比較であり、リリースビルドのスループットを主張するものではない。絶対値はハードウェアやライブラリ内容に依存する。

## 検証

- 新規テスト: Native デコーダの互換性・往復変換、借用エンコーダの列互換性（`SELECT *` 全列）、上限超過の追加フィールド拒否、範囲外 `novel_type` の互換性、WAL 読み取りプールのスナップショット／フォールバック／読み取り専用確認、writer／reader の PRAGMA 設定、writer が未コミットの `BEGIN IMMEDIATE` トランザクションを保持している間の Native 読み取り、差分永続化における追加・更新・タグ・削除のカスケード。
- 本ブランチで `cargo test --lib`（1,838 passed / 2 ignored）、`cargo test --bin narou_rs`（144 passed）、`sqlite_record_consistency`（16 passed / 1 ignored）、および破損 SQLite 時の Web サーバー回帰テストが通過した。
- `cargo check` および `cargo clippy --workspace --all-targets --all-features -- -D warnings` が通過した。
