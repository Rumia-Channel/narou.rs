# 推奨リソースと任意のチューニング

日付: 2026-12-25
対象: セルフホストの Linux サーバー / Rootless Podman + systemd Quadlet で narou.rs Native Server を運用する場合
関連: [Native Server 運用ガイド](native-server-operations.md) / [S3 バックエンド設定](native-s3-backend.md) / [Quadlet サンプル](../deploy/examples/quadlet/README.md)

> この文書の数値は構成例・設計目標・初期値の目安です。特定のハードウェアや
> プロバイダを動作要件にせず、実測していない性能や RSS を保証しません。
> 実際の負荷試験と監視で調整してください。

## 1. リソース要件の考え方

narou.rs に一律の最小 CPU / メモリ / ディスク要件はありません。必要な量は
ライブラリ件数、本文・挿絵の量、変換・EPUB/ZIP の同時実行数、S3 の遅延、
同一ホストで動かす他のサービスの有無で変わります。

- **構成例 (小規模な自己ホスト)**: 2 vCPU / 2 GB RAM 程度のホストでも、
  取得・変換並列を抑えれば動作可能なことを目標にしています。これは要件や
  実測保証ではなく、あくまで一例です。
- **構成例 (余裕を持たせる場合)**: 4 vCPU / 4 GB RAM 程度あれば取得・変換の
  並列化や一時的なメモリ増加に余裕を持たせやすくなります。これも要件ではありません。
- RSS 通常時 300 MiB 以下は設計上の目安であり、実測値ではありません。変換中、
  大量挿絵の EPUB 生成中、バックアップ中は一時的に増加し得ます。必ずピークを
  測定してください。
- 同一ホスト上の他サービス (リバースプロキシ、監視、他アプリケーションなど) と
  共有する場合は、narou.rs の上限だけでなくホスト全体の余力を残します。

## 2. 任意のリソース上限 (設定する場合のみ)

**サンプルの `narou-rs.container` にはリソース上限を入れていません。**
CPU / メモリ / プロセス数の上限はホストごとに異なるため、必要な場合だけ
チューニングとして追加してください。

systemd のリソース制御は `[Service]`、Podman のプロセス数上限は
`[Container]` に置きます。混同しないでください。

```ini
[Container]
# Podman の [Container] セクションの項目 (任意)。
# 過度に小さいと PID 枯渇で起動・処理に失敗することがあります。
# PidsLimit=256

[Service]
# systemd の [Service] セクションの項目 (任意のチューニング例)。
# 下記は 1 つの例であり、推奨必須値ではありません。
# MemoryHigh=350M
# MemoryMax=450M
# CPUQuota=150%
```

- `MemoryHigh` / `MemoryMax` / `CPUQuota` は **systemd の `[Service]`** の設定です。
  Quadlet の `[Container]` に書いても systemd のリソース上限としては効きません。
- `PidsLimit` は **Podman の `[Container]`** の設定です。`[Service]` の項目では
  ありません。
- これらは **事前予約ではなく上限** です。`MemoryMax` を低く設定してもメモリが
  確保されるわけではなく、超過すると OOM killer によるコンテナ kill・再起動が
  起こり得ます。`MemoryHigh` は回収・スロットリングを促しますが、負荷によっては
  性能低下や OOM につながります。`CPUQuota=150%` は 1.5 CPU 相当の上限であり、
  CPU を予約するものではありません。過度な制限は変換失敗・再起動ループ・
  DB 書き込み遅延の原因になります。
- 上限を設ける場合は、まず計測し、ピークに余裕を足した値から試してください。
  問題があれば緩めるか削除します。他サービスとの同居可否や配分は
  ホスト全体の設計で判断してください (このリポジトリでは決めません)。

## 3. 環境変数によるチューニング例

```dotenv
NAROU_RS_PROFILE=server
NAROU_RS_DOWNLOAD_PARALLEL=2
NAROU_RS_CONVERT_PARALLEL=1
NAROU_RS_CACHE_DIR=/cache
NAROU_RS_CACHE_MAX_BYTES=512MiB
NAROU_RS_TMP_DIR=/tmp
NAROU_RS_LOG_LEVEL=info
NAROU_RS_S3_MAX_CONNECTIONS=4
NAROU_RS_S3_TIMEOUT_SECONDS=60
NAROU_RS_S3_MAX_RETRIES=3
# 変換負荷や容量を抑えたい場合の既存設定例:
# NAROU_RS_SECTION_CACHE=0
# NAROU_RS_MIRROR_FILES=0
# NAROU_RS_KEEP_TXT=0
```

- 取得・更新の並列数: `NAROU_RS_DOWNLOAD_PARALLEL`。同一サイト系列は既存方針で
  直列化され、サイトへの配慮 (rate limit) は変えません。CPU に余裕がある場合だけ
  増やし、過度な並列化でサイト側の制限やメモリ増を招かないようにします。
- 変換・EPUB 生成の並列数: `NAROU_RS_CONVERT_PARALLEL` (既定 1)。変換はメモリを
  消費するため、CPU とメモリに余裕がある場合だけ増やします。
- キャッシュ上限: `NAROU_RS_CACHE_MAX_BYTES` または `cache.max-bytes`。上限を
  超えた話別変換キャッシュは古いファイルから削除されます。`/cache` は
  再生成可能な領域で、`/data` の SQLite / ライブラリとは分離します。
- 一時ファイル: `/tmp` は **ディスクベースの Volume** を推奨します。256MiB 等の
  tmpfs は EPUB/ZIP 生成、D1 移行、ライブラリの一時展開、バックアップで
  溢れることがあります。tmpfs を使う場合はサイズとホストメモリを十分に確保し、
  溢れた場合の失敗を理解した上で自己責任で選んでください。
- Podman の `ReadOnly=true` は既定の `ReadOnlyTmpfs=true` により `/tmp` 等へ
  自動で tmpfs を作ります。ディスク Volume を `/tmp` に使うには Quadlet で
  `ReadOnlyTmpfs=false`、`podman run` で `--read-only-tmpfs=false` を明示します。
- SQLite は WAL + busy_timeout + 読み取りプールを持ちます。DB と WAL は `/data`
  (永続ディスク) に置き、`/tmp` や tmpfs には置きません。

## 4. メモリ・ディスク最適化の仕組み

- S3 転送はストリーム/チャンク処理で、本文全体を一括でメモリへ展開しません。
- EPUB / ZIP 生成は入力・出力を順次処理し、画像は 1 枚ずつ扱います。
- キャッシュは容量上限と古い順の削除で無制限増加を防ぎます。
- 同時実行数 (取得・変換・S3 接続) を環境変数で制限できます。
- ログレベルを `info` 以上に保ち、過度な `debug`/`trace` 出力を常用しません。
- 既存の容量節約設定 (`NAROU_RS_SECTION_CACHE=0`, `NAROU_RS_MIRROR_FILES=0`,
  `NAROU_RS_KEEP_TXT=0` 等) を必要に応じて検討します。

## 5. 負荷試験と計測

合成データやローカル S3 fixture を使い、本物の資格情報・実データを使わないで
ください。

```sh
# 一括更新・大規模ライブラリ・巨大 EPUB・大量挿絵の回帰 (既存テスト群)
cargo test --workspace --all-targets --no-fail-fast
cargo test -p narou_rs --features lite --test s3_server_backend
cargo test -p narou_rs --features lite --test transfer_archive_e2e
cargo test -p narou_rs --features lite --test native_browser_epub_plan
```

実バイナリ/コンテナで RSS を測る場合は `/proc/<pid>/status` の `VmRSS` や
`podman stats --no-stream` を、起動直後・一括更新中・画像主体 EPUB 変換中・
バックグラウンドジョブ実行中にサンプリングします。平均だけでなくピークと
ホスト全体の空きメモリ・CPU・ディスク I/O を記録し、同一ホストの他サービスと
合わせて余裕があるか確認してください。未測定の値を「達成済み」と報告しないで
ください。

## 6. 異常時の調整

| 症状 | 確認・調整 |
|---|---|
| OOM / コンテナ kill | `podman inspect` の OOMKilled、`journalctl --user -u narou-rs`、`MemoryMax` などの上限、変換並列/画像サイズ、キャッシュ上限を確認。上限が厳しすぎる場合は緩めるか削除する。 |
| CPU 飽和で他サービスが遅い | `podman stats`、`CPUQuota`、`NAROU_RS_DOWNLOAD_PARALLEL`、`NAROU_RS_CONVERT_PARALLEL` を調整。 |
| ディスク不足 | `/cache` 上限、`/tmp` の残骸、出力 EPUB 保管、`/data/backups`、`podman system df` を確認。 |
| S3 タイムアウト多発 | ネットワーク/プロバイダ状態、`NAROU_RS_S3_TIMEOUT_SECONDS`、`NAROU_RS_S3_MAX_RETRIES`、`NAROU_RS_S3_MAX_CONNECTIONS` を調整。 |
| SQLite busy | `db.sqlite` がローカル永続ディスクにあるか、変換/更新の同時数を上げ過ぎていないか確認。 |
| /tmp 不足・変換失敗 | `Tmpfs=` を使っていないか確認し、ディスクベースの `/tmp` Volume と空き容量を確保する。 |
