# Cloudflare Worker (D1 + S3) から Native Server (SQLite + S3) への移行

日付: 2026-12-25  
対象: 既存 D1 エクスポート + 既存 S3 オブジェクトを持つ Worker 環境  
関連: [Native Server 設計](native-server-vps.md) / [S3 設定](native-s3-backend.md) / [バックアップ](backup-restore.md)

> 本番の D1 / S3 に対する削除・上書き・再アップロードは行わない。本手順は
> エクスポートのコピーを使い、既存 S3 オブジェクトを参照したまま SQLite へ
> 取り込む。実行前に必ず dry-run とバックアップを行う。

## 1. 前提

- Cloudflare Worker と既存 S3 (Wasabi 等) のキー・prefix を控える。
- 移行先は Native Server プロファイル (`NAROU_RS_PROFILE=server`)、同じ
  `S3_ENDPOINT` / `S3_REGION` / `S3_BUCKET` / `S3_PREFIX` / credentials を使う。
- 新しいライブラリを空で用意する。既存 Local ライブラリへ上書きするのではなく、
  空の `/data/library` へ移行し、検証後に切り替える。
- D1 のエクスポートは `wrangler d1 export <DB> --remote --output d1-export.sql`
  または同等の SQLite ダンプ / SQLite ファイル。入力は変更しない。

## 2. エクスポート取得

```sh
# 例: Worker の D1 を SQL ダンプとして取得 (コピーを安全な場所へ保管)
wrangler d1 export <D1_DATABASE_NAME> --remote --output /tmp/narou-d1-export.sql
# SQLite 形式で扱いたい場合は専用の一時環境で .dump を SQLite にロードした
# ファイルを用意してもよい (本番 D1 を直接変更しない)
```

## 3. 移行コマンド

`narou_rs db migrate-d1 <input> [--dry-run] [--report <file>]` を追加した。

- `<input>`: SQLite データベースファイルまたは SQL テキストダンプ
  (`wrangler d1 export` 形式)。先頭の SQLite ヘッダで自動判別する。
- 対象: 現在のライブラリ (`NAROU_RS_LIBRARY` 等で指定) の
  `.narou/db.sqlite`。空の server ライブラリで実行する。
- 先に `--dry-run` で件数比較・欠損・未対応テーブルを確認する。dry-run は
  対象 DB を変更しない。
- `--report <file>` に JSON/テキストのレポートを保存できる (秘密情報は出さない)。

```sh
# 1. サーバーを停止した状態で、空のライブラリを作っておく (初回起動でも可)
NAROU_RS_PROFILE=server NAROU_RS_LIBRARY=/data/library ...
# 2. dry-run
narou_rs db migrate-d1 /tmp/narou-d1-export.sql --dry-run --report /tmp/d1-plan.txt
# 3. 実行 (対象 SQLite を変更)
narou_rs db migrate-d1 /tmp/narou-d1-export.sql --report /tmp/d1-report.txt
# 4. 検証
narou_rs db verify
```

## 4. 移行されるデータ

- `novels` (ID・タイトル・作者・URL・タグ・属性タグ・利用者ログイン情報・
  extra fields 等): ID を保持して upsert。
- `novel_tags`, `frozen_novels`, `app_state` (設定・非表示・お気に入りタグ・
  タグ色・並び順・作者・仮想小説、履歴・ログイン Cookie・API トークン等):
  既存キーを保持してコピー。
- 履歴系: `novel_outputs`, `novel_sections`, `section_bodies`,
  `novel_versions`, `novel_version_sections`, `novel_version_diffs` (入力に
  存在する場合)。
- オブジェクト参照: `objects` / `object_chunks` (D1 に残る旧本文等)、
  `transfer_object_refs`, `content_objects`, `content_garbage`,
  `content_deletions`, `legacy_object_retirements`。**S3 の blob key・prefix・
  エンコード・ハッシュ・参照関係は変更しない。**
- ID 予約・アクセスゲート・リビジョン等の整合性用テーブル (対象 schema と
  安全にコピーできるもの)。
- S3 のオブジェクトは **ダウンロード・再アップロードしない**。

## 5. 移行されない / 明示報告されるもの

- Worker 専用の Queue / Durable Objects / Cron / 取得レーンの状態テーブル
  (`worker_jobs` 等) は Native の永続キュー・スケジューラへ自動変換しない。
  レポートに件数と「未移行 (Worker 専用)」を明示する。実行中の取得・変換は
  旧 Worker 停止前に完了させるか、新環境で再投入する。
- Cloudflare 固有の設定 (Access / Service Token / relay 設定など) は
  Cloudflare 側の責務として扱い、Native の環境変数・設定へ自動変換しない。
  意味が異なる設定は黙って破棄せずレポートへ出す。
- S3 上の孤立オブジェクトは削除しない。

## 6. 再実行・失敗時

- 同一入力を再実行しても ID ベースで冪等 (既存ターゲットを破壊しない)。
  競合・スキップ・更新件数はレポートに出る。
- 取り込みはトランザクションで行い、入力破損・スキーマ不一致・制約違反時は
  ロールバックして部分適用を残さない。エラー時は原因を修正し、必要なら
  [バックアップ](backup-restore.md) から空ライブラリへ戻して再実行する。
- 移行前に `.narou/db.sqlite` のバックアップを取得する。

## 7. 移行後の確認

1. `narou_rs db verify` が整合性・payload CRC とも ok。
2. Web UI / `/api/v1/novels` で作品数・ID が元と一致。
3. 代表作品の本文・目次・挿絵が既存 S3 オブジェクトから読める。
4. Virtual Novel / タグ / お気に入り / 作者 / 履歴が表示できる。
5. Browser EPUB plan / Dantalian 連携が新環境で動作する。
6. 問題があれば旧 Worker / 旧環境は変更していないため、設定を戻すだけで
   切り戻せる。本番 Cloudflare リソースや既存 S3 の削除は行わない。
