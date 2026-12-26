# 既存環境との機能比較 (Local / Native Server / Cloudflare Workers)

日付: 2026-12-25  
関連: [Native Server 設計](native-server-vps.md) / [プラットフォーム抽象化](platform-abstraction.md) / [外部 API](external-api.md)

| 機能 | Local (Native) | Native Server (Self-hosted/Container) | Cloudflare Workers |
|---|---|---|---|
| 実行プロファイル | `local` (既定) | `server` (`NAROU_RS_PROFILE=server`) | Worker ビルド自体 |
| HTTP サーバー | Axum (既定 loopback) | Axum、ヘッドレス、コンテナ/Quadlet 向け | workerd Fetch ハンドラ |
| 管理 DB | YAML または SQLite | SQLite (WAL)。server は SQLite 標準 | D1 |
| 本文・変換素材 | ローカル FS / SQLite objects | S3 (server 既定) / SQLite も選択可 | S3 (移行後) + D1 メタデータ |
| 挿絵 | ローカル (既定) / S3 (`s3.asset-backend=s3`) | S3 (server 既定) またはローカル | S3 content-addressed プール |
| オブジェクトキー互換 | 従来ローカル配置 | Worker S3 キー・prefix・codec をそのまま読む | 現行レイアウト |
| ブラウザ EPUB Plan | `unsupported_platform` (ローカルは従来 EPUB) | S3 構成で schema 3 plan を提供 (cached/source/virtual) | 既存 schema 3 plan |
| WASM / Engine 配信 | GPL 版は `/assets/epub-wasm/*` 同梱 | 同左。GPL イメージ/バイナリで配信 | 静的アセット配信 |
| EPUB 生成 | サーバー側 (Lite / 外部 AozoraEpub3) | サーバー側 + ブラウザ側 (S3 直接取得) | ブラウザ側 + サーバー側フォールバック |
| ジョブ | `.narou/queue.yaml` + 子プロセス。手動再開 | 同左。server は起動時に未完了 running を同じ job ID で再キュー | D1 ledger + Queues + ロック/レート制御 |
| 定期更新 | ローカルプロセスのスケジューラ | 同左 (SQLite / 設定ファイル) | Cron Triggers + D1 planner |
| 取得 Transport | curl→reqwest→wget 直接 + 任意リレー | 同じ。Native 直接アクセスが基本、リレーは opt-in | fetch → socket → relay |
| Cookie / ログイン | Inventory / SQLite 暗号化保存 | 同左 | D1 暗号化保存 |
| 認証 | loopback UI token / Basic / Bearer / CORS | 同左 + 外部 bind の fail-closed、Cloudflare Access 前段 | Cloudflare Access + Bearer / Service Token |
| D1 → SQLite 移行 | — | `narou_rs db migrate-d1` で移行可能 | — |
| 自己更新 | あり (コンテナでは無効) | コンテナはイメージ更新 | Worker デプロイ |
| 監視 | 従来どおり | `/healthz` `/readyz` `/version` + イメージ/コンテナの HEALTHCHECK | `/health/live` `/health/ready` |
| リレー | 任意 | 任意 (Native Server 自身が直取得、リレー不要) | 必要に応じ外部リレー |
| ライセンス境界 | 標準 (非 GPL) / `lite` (GPL) | 同左。イメージも GPL/標準を区別 | epub_wasm は GPL 成果物 |

## 互換性上の注意

- Local の既定値・ファイル配置・CLI は変更しない。新設定は opt-in。
- Server でも `/api/read/v1`・`/api/v1`・`/api/v2`・MCP と、任意の外部クライアント
  向けの既存契約を維持する。Cloudflare 固有ヘッダを無条件に信用しない。
- Worker から Server へ移す場合、D1 のデータを D1 export 経由で SQLite へ取り込み、
  S3 の既存オブジェクトはそのまま参照する。再ダウンロード・再アップロード・
  キー変更は不要。手順は [D1 → SQLite 移行](d1-to-sqlite-migration.md)。
- Worker 専用の Queue / Durable Objects / Cron Trigger の台帳はそのままでは
  移行されない (移行レポートで明示)。Server では Native の永続キューと
  スケジューラへ切り替える。
