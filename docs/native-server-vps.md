# Native Server / VPS 実行プロファイル設計と実装計画

日付: 2026-12-25  
対象: Native Server (Linux VPS / Rootless Podman / systemd Quadlet) 対応

> **責務の範囲 (追補)**: このリポジトリはアプリケーション、`Containerfile`、OCI
> イメージ、GHCR 配布、環境変数仕様、汎用 Quadlet サンプル、アプリケーション固有の
> 運用ドキュメントを管理します。本番の Quadlet、VPS 固有のリソース設定、本番
> ネットワーク/Volume、Cloudflare Tunnel 本番設定、OS 設定、自動更新ポリシー、
> バックアップスケジュール、監視、障害復旧、他アプリケーションとの統合構成は
> 別のインフラ管理リポジトリまたは利用環境の責務であり、このリポジトリに含めません。

## 1. 調査結果 (現行コードの基準)

- Native は既に `src/platform` の `ObjectStore` / `AssetStore` / `S3Store` / `SplitStore`、`src/native` の SQLite + FS ミラー、`src/web` の Axum Web UI / 外部 API / Read API を持つ。
- S3 実装 (`src/platform/s3_store.rs`, `s3_sigv4.rs`, `s3_request.rs`, `s3_transfer.rs`, `s3_stream.rs`) は Native と Worker で共有済み。Path-style URL、SigV4、Range GET、presigned GET/PUT(汎用 presign 基盤)、8 MiB 順次 multipart、条件付きコピー、再開可能な staging、ハッシュ/サイズ検証の土台がある。
- 既存 Native の S3 は `s3.asset-backend=s3` のとき **挿絵だけ** を S3 に置く (`src/native/s3.rs`, `NativeRemoteStore`, `SplitStore`)。本文・履歴・変換素材は SQLite (`objects` / `object_chunks` / `section_bodies` / `novel_outputs`) と FS ミラーにある。
- 既存 Worker の S3 正本レイアウトは `worker_entry/src/content_store.rs` と `worker_entry/migrations/0011_content_objects.sql` にある:
  - 本文/変換済みテキスト/キャッシュ YAML は `content_objects(object_key -> blob_key='content/<nonce>.bin')` から参照し、`encoding` (`none`/`brotli`)、`size`、`stored_size`、`crc32`、`sha256` を持つ。
  - ストリーム公開や raw/非メタデータは `transfer_object_refs(backend='s3', blob_key, sha256, size)` で参照する。
  - 挿絵は `illustrations/<base64url(sha256)>.<ext>` の content-addressed プールを transfer ref で参照する。
  - `toc.yaml` / `converter.yaml` / `.illustration_cache.yaml` / 設定等のメタデータは DB (D1) に残す。
  - `content_garbage` は未確定・置換済み S3 blob の期限付き台帳。
- Native SQLite の schema は Worker D1 の共有テーブルを多く取り込んでいるが、`content_objects` / `content_garbage` / `content_deletions` / `legacy_object_retirements` と content 用トリガーが未移植。Native は `transfer_object_refs` を `backend='d1'` 専用として扱う箇所がある。
- Browser EPUB Plan: DTO (`src/application/browser_epub.rs`) と Worker 実装 (`worker_entry/src/epub_stream.rs`, `browser_epub_source.rs`) は schema 3 / ABI 2 で完成している。調査時点の Native は `/api/read/v1/.../browser-epub/plan` と `/api/v1`・`/api/v2` が `unsupported_platform` を返していた (本書の作業で S3 バックエンド向け実装を追加済み。§2.3)。GPL ビルド (`--features lite`) は `target/epub-artifacts` を埋め込み、`/assets/epub-wasm/*` を配信可能。
- ジョブ: Native は `.narou/queue.yaml` (`PersistentQueue`) と子プロセス実行、Web 起動時 recovery (`recover_startup`, `recover_removals`) を持つ。Worker は D1 job ledger + Queues + DO rate limiter で、単一 Native Server ホストにそのまま複製する必要はない。
- 認証: Native Web UI は loopback の UI トークン、外部 bind 時の Basic 認証必須ガード、reverse proxy Host 許可リスト、CORS/API トークン、Read API、外部 API v1/v2、MCP を持つ。Cloudflare Access は前段で終端する。
- ヘルスチェック: Worker は `/health/live`, `/health/ready` を持つ。Native には `/healthz`, `/readyz`, `/version` が無い。
- コンテナ / GHCR: 現行リポジトリに Containerfile / container workflow は無い。SORAHOST 向け `sorahost/start.sh` は非推奨の別ホスト向けで、VPS 用の OCI 配布物は未整備。
- 移行: `narou db` は `verify`, `export-yaml`, `vacuum`, `repair-*` のみで D1 エクスポート取込コマンドが無い。

## 2. 実装方針

### 2.1 実行プロファイル (`server-profile`)

- Native に `server-profile` (`local` | `server`、env `NAROU_RS_PROFILE`) を追加。既定は `local` で既存挙動を完全維持。Worker はビルドターゲット自体が Cloudflare profile で既存維持。
- `server` はヘッドレス (ブラウザ自動起動なし)、SQLite 必須、S3 コンテンツ/挿絵バックエンドを既定とする。`server-bind`/`server-port` は既存設定と env (`NAROU_RS_BIND`/`NAROU_RS_PORT`) で解決。
- 外部 bind + 認証なしの公開は server profile でも拒否 (fail-closed)。Cloudflare Tunnel 前段時は `server-reverse-proxy.enable`, `server-add-accepted-hosts` を明示、Basic 認証は既定で維持。

### 2.2 Native S3 正本バックエンド

- 新設定 `s3.content-backend` (`sqlite` | `s3`, env `NAROU_RS_CONTENT_BACKEND`)。`s3` では SQLite をメタデータ/制御の正本とし、本文・履歴素材・変換素材・挿絵を S3 に置く。
- 新規書込みは Worker 互換の `content_objects` (`content/<nonce>.bin`, brotli/none) と `transfer_object_refs` (`backend='s3'`) / 挿絵プールを使う。既存 `.narou-transfer/.refs/` の Native 挿絵参照も併読する。
- 読み出しは既存 Worker S3 オブジェクトを key 変更・再アップロード・再エンコードなしで解決する: `transfer_object_refs(backend=s3)` → `content_objects` → Native remote marker → ローカル objects/FS の順。`backend=d1` / `deleted` も解釈する。
- S3 転送は既存 `S3Store` を再利用し、Native 側で timeout / 上限付きリトライ / 同時接続セマフォを設定可能にする。大容量は streaming/multipart。
- 既存オブジェクトの削除・書き換え・自動孤立清掃は行わない。新規書込みの失敗は staging/予約を記録し、置換済み blob は `content_garbage` に将来時刻で残す。明示的な GC API (`NativeStores::collect_content_garbage`) のみ回収可能 (現時点で専用 CLI は未提供)。

### 2.3 Native Browser EPUB Plan / Engine 配信

- Native adapter で Plan schema 3 / WASM ABI 2 / Engine Manifest / build_id & sha256 検証を Worker と同一契約で実装。`convert.browser-epub` OFF は `browser_epub_disabled`。S3 未設定/参照不可は構造化 fallback reason。
- 既存 Worker の plan 解決ロジック (cached converted text lane / source lane / virtual novel / 独自 EPUB 順) を Native の `NativeStores`・`NovelAccess`・`ConvertService` から解決できるようにする。
- `/api/v1/novels/{id}/browser-epub/plan`, `/api/v2/novels/{id}/browser-epub/plan`, `/api/read/v1/novels/{id}/browser-epub/plan` を認証・CORS 既存規則のまま提供。
- GPL 版 (`--features lite`) の埋め込み `target/epub-artifacts` を Native HTTP から `/assets/epub-wasm/{manifest.json,epub_wasm.js,epub_wasm_bg.wasm,LICENSE.md,SOURCE.txt}` で配信 (CORS/キャッシュヘッダは Worker と同等)。非 GPL ビルドは成果物を埋め込まず engine_unavailable / 404。
- ブラウザは presigned S3 URL から直接入力を取得し、Native Server はバイトを中継しない。Local storage は対象外 (unsupported_platform / fallback)。

### 2.4 ヘルスチェック / シャットダウン

- `GET /healthz` (liveness、DB/S3 に触れない軽量応答)、`GET /readyz` (起動完了 + DB の軽量確認のみ、S3 へ毎回アクセスしない)、`GET /version` (版・profile・ビルド情報)。無認証・no-store。
- SIGTERM / SIGINT で Axum graceful shutdown、キュー worker の停止・実行中ジョブの状態保全、pid ファイル削除。

### 2.5 SQLite 永続化とジョブ

- WAL / busy_timeout / 読み取りプール / 書込み単一接続は既存 `native/sqlite` を維持。server profile では SQLite を標準とし、`narou db verify` / `vacuum` / online backup (`narou_rs_backup`) 手順を文書化。
- Native の queue 復旧は既存 `recover_startup` / `PersistentQueue` を利用し、プロセス再起動時に running タスクを pending に戻して二重実行を防ぐ既存契約をテストで固定する。新規外部サービスは追加しない。

### 2.6 D1 → SQLite 移行

- `narou db migrate-d1 <input.sql|input.sqlite> [--dry-run] [--report <file>]` を追加。
- D1 export の SQL dump または SQLite ファイルを、一時 DB にロード/直接読取りして検証。対象ライブラリの SQLite schema へ `user_version` ベースで移行し、novel ID・タグ・凍結・app_state (設定/履歴/タグ色/お気に入り/ログイン/作者/非表示/API トークン/バーチャル小説)・objects/content_objects/transfer refs を維持。
- 既存 S3 参照 (`content_objects`, `transfer_object_refs`) はそのまま保持し、再ダウンロードしない。D1 のみに存在する worker job/queue テーブルは移行対象外として明示報告。
- dry-run で件数比較・欠損・意味の異なる設定 (Worker 専用設定など) をレポート。再実行は冪等 (ID ベース upsert、既存ターゲットを破壊しない)。失敗時は transaction ロールバック、移行前バックアップを推奨。

### 2.7 コンテナ / CI / ドキュメント

- `Containerfile` multi-stage (Rust builder → Debian stable-slim runtime)、非 root、CA 証明書、curl/wget、Web UI 資産・webnovel サイト定義・GPL 版 EPUB/WASM 成果物を同梱。`linux/amd64`, `linux/arm64`。
- 永続化 `/data`, `/config`, `/cache`, `/tmp` を定義。`NAROU_RS_PROFILE=server`, `NAROU_RS_BIND=0.0.0.0`, `NAROU_RS_PORT=8080` 等の既定。汎用 Quadlet サンプルと環境変数サンプルは `deploy/examples/quadlet/` に置き、本番固有のネットワーク・リソース上限・Volume・自動更新は含めない。
- `.github/workflows/container.yml` で fmt / clippy / Native tests / Worker 互換テスト / multi-arch build / container smoke (healthz/readyz/version) / GHCR push。PR から stable を出さない権限・タグ規則。
- 運用手順・S3 設定・移行・バックアップ・比較・Dantalian 契約・推奨リソースを docs に追加。

## 3. 互換性上の注意点

- 既存 Local (YAML / SQLite / FS / ローカル挿絵) の既定値・設定名・ファイル配置を変えない。`s3.asset-backend` の既存の意味 (挿絵のみ) は維持し、本文 S3 化は新設定で opt-in。
- 既存 Worker S3 の object key、prefix、codec (`brotli`/`none`)、`crc32`/`sha256`、`content_objects` / `transfer_object_refs` の参照関係を変更しない。
- `epub_wasm` は GPL-3.0-only。非 GPL Native に成果物を埋め込まず、コンテナの GPL/標準バリアントを明示する。
- Cloudflare Access ヘッダーを Native が無条件に信用しない。既存の Host/Origin/UI token/Bearer/API token 検証を維持し、reverse proxy 設定は明示時のみ有効。
- 資格情報・署名付き URL・Cookie・トークンをログ/レポートに出力しない。

## 4. 作業分割と検証

- `server-profile` + health/version + startup: Native 回帰テスト (local defaults, profile resolution, health endpoints, auth guard)。
- `s3-backend`: migration 18 + NativeS3ContentStore + S3 transport policy + Worker 互換 key 読取テスト + 失敗/範囲/検証テスト。
- `browser-epub`: Native plan builder + engine asset serving + 3 API 経路契約テスト + fallback テスト。
- `d1-migration`: SQL dump / SQLite 入力、dry-run、件数比較、冪等、ロールバック、report テスト。
- `container-ci`: Containerfile / .dockerignore / workflow / ローカル podman 検証。
- ドキュメント: 運用ガイド / S3 / 移行 / バックアップ / 比較 / Dantalian / リソース。

## 5. 未検証・制約 (完了時に更新)

- 実 Wasabi / 実 D1 本番データでの検証は行わない (資格情報・実データを持ち込まない)。ローカル S3 互換 fixture と合成 DB で検証する。
- 実ホスト/VPS 上での RSS 測定、特定プロバイダの環境、Cloudflare Tunnel/Access の実接続はこのリポジトリの作業範囲外。
- Dantalian は任意の外部クライアントであり、同一ホストへの同居を要件にしない。Dantalian 側のブラウザ組み込み・設定変更は別リポジトリ側の作業で、契約 (plan/engine/asset headers) は本リポジトリで固定する。
