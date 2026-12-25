# Native S3 バックエンド設定

日付: 2026-12-25  
関連: [Native Server 設計](native-server-vps.md) / [サーバー運用](native-server-operations.md) / [S3 並列読み出し](s3-parallel-reads.md)

## 1. 目的と原則

Native Server では **SQLite をメタデータ/制御の正本**、**S3 互換ストレージを
本文・挿絵・変換素材などの正本** として運用できる。既存 Cloudflare Workers が
S3 に保存したオブジェクトを、キー・prefix・エンコード・圧縮形式・ID・
リビジョン・ハッシュ・DB 参照を変更せずにそのまま利用することを最優先とする。

- S3 互換 API (Wasabi / MinIO / AWS S3 / R2 等) で動作する。特定プロバイダ固有の
  コードパスやバケット・ドメインへの固定依存は持たない。署名は SigV4、URL は path-style。
- 既存オブジェクトの再アップロード、キー変更、再圧縮は行わない。
- 孤立オブジェクトの自動削除・移行前データの書き換えは行わない。
- 設定が欠けたまま S3 バックエンドを選ぶと起動/操作を失敗させる (fail-closed)。
  ローカル保存へ黙ってフォールバックしない。

## 2. 設定

`local_setting.yaml` または環境変数で指定する。秘密情報は環境変数 / 権限付き
ファイル / secret manager を推奨。

| 設定 | 環境変数 | 既定 | 説明 |
|---|---|---|---|
| `s3.content-backend` | `NAROU_RS_CONTENT_BACKEND` | local: `sqlite` / server: `s3` | 本文・変換素材等の保存先。`sqlite` / `s3`。 |
| `s3.asset-backend` | `NAROU_RS_ASSET_BACKEND` | local: `local` / server: `s3` | 挿絵 (うごイラ含む) の保存先。既存の意味は維持。 |
| `s3.endpoint` | `S3_ENDPOINT` | — | 利用する S3 互換サービスの URL (例: `https://s3.example.com`)。query/fragment 不可。 |
| `s3.region` | `S3_REGION` | — | SigV4 署名リージョン。 |
| `s3.bucket` | `S3_BUCKET` | — | バケット名。 |
| `s3.prefix` | `S3_PREFIX` | 空 | バケット内のデプロイ prefix (例: `narou/library`)。 |
| `s3.access-key-id` | `S3_ACCESS_KEY_ID` | — | アクセスキー ID。 |
| `s3.secret-access-key` | `S3_SECRET_ACCESS_KEY` | — | シークレットキー。 |
| (ファイル指定) | `S3_ACCESS_KEY_ID_FILE` | — | アクセスキー ID をファイルから読む。直接の環境変数が設定されていればそちらが優先。 |
| (ファイル指定) | `S3_SECRET_ACCESS_KEY_FILE` | — | シークレットキーをファイルから読む。直接の環境変数が設定されていればそちらが優先。 |
| `s3.timeout-seconds` | `NAROU_RS_S3_TIMEOUT_SECONDS` | 60 | 1 リクエストのタイムアウト。 |
| `s3.max-retries` | `NAROU_RS_S3_MAX_RETRIES` | 3 | 一時失敗 (転送失敗/429/5xx 等) の上限付き再試行。 |
| `s3.max-connections` | `NAROU_RS_S3_MAX_CONNECTIONS` | 4 | 同時接続上限。 |

既存の local 設定は `s3.asset-backend=local` のまま (既定) で、S3 を使わない。
既存 SORAHOST 等の「挿絵だけ S3」構成は `s3.asset-backend=s3` +
`s3.content-backend=sqlite` のまま維持できる。

S3 資格情報の解決順は「local_setting → 直接の環境変数 → `*_FILE`」です。
`*_FILE` は前後の空白・改行を除いた内容を 1 つの値として読み、最大 16 KiB です。
ファイルが読めない・空・過大な場合は起動/操作を fail-closed で失敗させ、ローカル
保存へ黙ってフォールバックしません。エラーにはファイル内容や秘密情報を含めません。
資格情報の取り扱い例は [`narou-rs.env.example`](../deploy/examples/quadlet/narou-rs.env.example)
を参照してください。

## 3. 既存 Worker とのオブジェクト互換

Worker の S3 レイアウトをそのまま読む:

- **本文・変換済みテキスト・キャッシュ YAML**:
  `content_objects(object_key, blob_key, size, stored_size, encoding, crc32,
  sha256, updated_at, content_type, verified)`。
  `blob_key` は `content/<nonce>.bin`。`encoding` は `none` または `brotli`。
  `size` はデコード後の長さ、`stored_size` は S3 上のバイト長、`crc32` は
  デコード後データの CRC-32、`sha256` はデコード後データの SHA-256。
- **ストリーム/非メタデータ素材**: `transfer_object_refs(object_key, blob_key,
  size, sha256, backend, updated_at, blob_generation)`。`backend='s3'` は
  S3 上の不変 blob を指す。`backend='d1'` はローカル SQLite の payload を指し、
  `deleted` は削除 tombstone。Native はどれも解釈する。
- **挿絵**: `illustrations/<base64url(sha256)>.<ext>` の content-addressed
  プールを `transfer_object_refs` から参照する。既存の Native 独自
  `.narou-transfer/.refs/` マーカーと、論理キー直下の従来配置も読み取り
  フォールバックとして併読する。
- **メタデータ**: `toc.yaml` / `converter.yaml` / `.illustration_cache.yaml` /
  `setting.ini` / `replace.txt` 等の制御情報は DB (Worker: D1, Native: SQLite)
  に残す。本文と挿絵だけを S3 へ置く既存構成と同じ境界を維持する。

新しい Native 書き込みも同じ `content_objects` / `transfer_object_refs` /
挿絵プール形式で保存する。読み出しは既存参照を優先し、参照が無い場合だけ
ローカル SQLite/FS の objects にフォールバックする。

## 4. 転送・整合性・復旧

- 取得は Range GET 対応のストリーミング。小さい制御オブジェクトは上限付き
  バッファ、本文・画像・EPUB 等はチャンク/ストリームで扱い、全量を一括展開
  しない。
- 大容量の書き込みは S3 の multipart upload (staging 経由) を使い、サイズと
  SHA-256 を照合してから参照を公開する。完了応答が HTTP 200 でも XML が
  `<Error>` の場合は失敗として扱う。
- 読み取りは参照の `size` / `stored_size` / `crc32` / `sha256` を可能な範囲で
  検証する。S3 側でオブジェクトが欠落・改変された場合は成功扱いにしない。
- 新規アップロードで参照公開に失敗した場合は新しい blob を孤立させたまま
  完了扱いにしない (可能な範囲で削除し、S3 側の失敗はエラーとして返す)。
  置換済み blob は `content_garbage` 台帳へ将来時刻付きで記録し、既存データを
  即時削除しない。
- タイムアウト・上限付きリトライ・同時接続数を守り、無限リトライしない。
- 失敗から復旧するときは同じ設定 (endpoint/bucket/prefix/keys) のまま再試行する。
  削除・再アップロード・キー変更は不要。

## 5. 検証

```sh
# ローカルの S3 互換 fixture を相手にした統合テスト (実資格情報不使用)
cargo test -p narou_rs --features lite --test s3_server_backend
cargo test -p narou_rs --features lite --test s3_range_transport
# 既存の挿絵 S3 経路の回帰
cargo test -p narou_rs --features lite --lib platform::s3_
```

実 Wasabi バケットへ接続する検証は、`NAROU_TEST_S3_*` をテスト用バケットで
明示した場合のみ行う (本番バケットをテストに使わない)。本番既存オブジェクトに
対しては読み取り専用の確認と、バケット側のバージョニング/バックアップを併用する。

## 6. 既知の制約

- 本番 Wasabi での実測スループット/RSS はこのリポジトリのテスト範囲外。
- 既存オブジェクトの孤立物を自動清掃しない (要件により意図的に保持)。
- S3 の強整合性/リージョン設定はプロバイダに依存する。書き込み直後の読み出し
  が不安定な互換実装では、既存の診断・検証ログを確認する。
