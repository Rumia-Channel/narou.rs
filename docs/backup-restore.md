# バックアップとリストア

日付: 2026-12-25  
対象: Native Server (SQLite + S3) / 従来 Local  
関連: [サーバー運用](native-server-operations.md) / [S3 設定](native-s3-backend.md)

## 1. バックアップ対象

| データ | 場所 | 備考 |
|---|---|---|
| 小説メタデータ・タグ・設定・履歴・ジョブ台帳・オブジェクト参照 | `<library>/.narou/db.sqlite` | WAL モード。稼働中は `VACUUM INTO` で一貫したオンラインコピーを取る。`-wal`/`-shm` を単純コピーしない。 |
| グローバル設定 | `$NAROU_RS_CONFIG_DIR/global_setting.yaml` または `~/.narousetting/global_setting.yaml` | パスワード等の秘密は含めない運用が望ましい。権限を絞る。 |
| ローカル挿絵 (local 保存時) | ライブラリ内 / `小説データ/` | S3 挿絵時は S3 側が正本。 |
| S3 オブジェクト (server) | バケット + prefix | Wasabi のバージョニング/ライフサイクル/プロバイダのバックアップを利用。キーを変更しない。 |
| ログイン Cookie 等の暗号化データ | `.narou/db.sqlite` (または旧 YAML) + `login.key` / `NAROU_RS_LOGIN_KEY` | 鍵も失うと復号できない。鍵はバックアップと分離して保管。 |

## 2. Library 全体バックアップ (オンライン)

既存の `narou_rs_backup` はライブラリ全体を ZIP 化する。SQLite は
`VACUUM INTO` で稼働中でも一貫したイメージを作成する。`login.key` や
UI トークン等の秘密ファイルは除外される。

```sh
# 手元 / コンテナ内のどちらでも。root は .narou を持つライブラリの親
narou_rs_backup --root /data/library --output /data/backups
# 例: /data/backups/narou-backup-YYYYMMDD-HHMMSS.zip
```

Web UI のライブラリバックアップ (`POST /api/library_backup`) も同じ補助
実行ファイルを使う。コンテナでは `/data/backups` を永続ボリュームに置くか、
出力をホストへコピーする。

## 3. SQLite のみのオンラインコピー

SQLite の一貫したコピーは `VACUUM INTO` を使う。稼働中の DB ファイルを
`cp` するだけでは WAL の内容が欠けることがある。

```sh
# sqlite3 CLI がある場合 (コンテナには含めないので別ツール/バックアップ用コンテナで実行)
sqlite3 /data/library/.narou/db.sqlite "VACUUM INTO '/data/backups/db-$(date +%Y%m%d-%H%M%S).sqlite';"
```

`narou_rs_backup` の ZIP 内 `.narou/db.sqlite` も同じく `VACUUM INTO` 由来で
一貫している。バックアップ後は `narou_rs db verify` で整合性と payload CRC を
確認できる。

## 4. S3 側の保護

- 利用している S3 互換プロバイダ (Wasabi / MinIO / AWS S3 / R2 など) の
  バージョニング/オブジェクトロック/別リージョン複製等を有効化し、バケット単位の
  保全を取る。narou.rs は既存オブジェクトを自動削除しないが、誤操作やプロバイダ
  障害に備える。
- オブジェクトキーは `content/<nonce>.bin`、挿絵プール
  `illustrations/<hash>.<ext>` など不変。復元してもパスを変えない。
- 資格情報 (`S3_ACCESS_KEY_ID` / `S3_SECRET_ACCESS_KEY`) はバックアップ
  ZIP/リポジトリに含めず、secret manager で別管理する。

## 5. リストア

### 5.1 ライブラリ ZIP から

1. サービスを停止する (`systemctl --user stop narou-rs`)。
2. 現在の `/data/library` を別名へ退避する (削除しない)。
3. ZIP を空のライブラリ先へ展開する。`.narou/`、`小説データ/`、`webnovel/` の
   配置を保つ。
4. `NAROU_RS_LIBRARY` を展開先に設定する。SQLite マーカー
   (`.narou/storage-backend`) が `sqlite` であることを確認する。
5. 同じ S3 endpoint/region/bucket/prefix/credentials を設定する。既存 S3
   オブジェクトは移動・再アップロードしない。
6. 起動し、`/readyz`、`narou_rs db verify`、作品一覧・本文・挿絵・EPUB 取得を
   確認する。足りない場合はログへ原因 (S3 認証/prefix 不一致/欠落) を出す。

```sh
unzip narou-backup-YYYYMMDD-HHMMSS.zip -d /data/library-restore
NAROU_RS_LIBRARY=/data/library-restore NAROU_RS_PROFILE=server ... narou_rs web --no-browser
```

### 5.2 SQLite ファイルのみから

1. サービス停止後、`.narou/db.sqlite` を退避してから、`VACUUM INTO` で取得した
   `db-*.sqlite` を `.narou/db.sqlite` に置く (WAL/SHM は新しい DB に合わないため
   削除または退避)。
2. 起動後に `narou_rs db verify` を実行する。

### 5.3 S3 側の復元

S3 は同じバケット/prefix のまま復元する。参照は `content_objects` /
`transfer_object_refs` の `blob_key` を変更しない。バケットを別名にする場合は
narou.rs の S3 設定ではなく、プロバイダ側の別名/マウント機能ではなく
endpoint/bucket/prefix を新構成へ合わせ、DB 参照を書き換えないよう注意する
(通常はバケット名を維持するのが安全)。

## 6. 障害時の注意

- 新しい S3 アップロードが参照公開前に失敗した場合、その新規 blob は孤立し
  得る。既存 blob の自動削除や全孤立物の一括清掃は行わない。
- S3 接続情報を誤ったまま起動しない (fail-closed)。prefix を変えると既存参照が
  見えなくなるため、移行時は必ず同じ prefix を指定する。
- `NAROU_RS_LOGIN_KEY` / `.narou/login.key` を失うとログイン Cookie は復号
  できない。再取得/再インポートが必要。
- バックアップから戻した後も、S3 の既存オブジェクトは削除・再アップロード
  しない。
