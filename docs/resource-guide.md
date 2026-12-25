# 推奨リソース設定 (Dantalian 同居 VPS)

日付: 2026-12-25  
対象: KAGOYA CLOUD VPS / Debian Stable / Rootless Podman + systemd Quadlet  
関連: [サーバー運用](native-server-operations.md) / [S3 設定](native-s3-backend.md)

> これは設計目標と初期値の推奨であり、実 VPS での RSS/CPU 実測値ではない。
> 負荷試験の結果で必ず調整し、未測定値を達成済みと表現しない。

## 1. 目標

| 構成 | narou.rs の目安 | 同居サービス |
|---|---|---|
| 2 vCPU / 2 GB RAM | RSS 通常 300 MiB 以下を設計目標。Podman の MemoryHigh/MemoryMax で上限を設ける | Dantalian / Audio Processor / cloudflared と共有 |
| 4 vCPU / 4 GB RAM | 取得・変換をやや並列化し、RSS 上限 500〜700 MiB 程度を目安に調整 | 同居サービスに余裕を残す |

narou.rs 単体で VPS の CPU/RAM を使い切らない。Dantalian 側の必要量を先に確保し、
その残りを narou.rs の上限とする。

## 2. 推奨初期設定 (2 vCPU / 2 GB)

```ini
# narou-rs.container の [Container] に追記する例
MemoryHigh=350M
MemoryMax=450M
CPUQuota=150%
PidsLimit=256
```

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
# 描画/変換負荷が高い場合は既存の容量節約設定も検討:
# NAROU_RS_SECTION_CACHE=0
# NAROU_RS_MIRROR_FILES=0
# NAROU_RS_KEEP_TXT=0
# convert.section-cache=false, sqlite.mirror-files=false, convert.keep-txt=false
```

- 4 vCPU / 4 GB では `NAROU_RS_DOWNLOAD_PARALLEL=3〜4` 程度から試す。ただし
  同一サイト系列は既存方針で直列化され、サイトへの配慮 (rate limit) は変えない。
- 変換はメモリ消費が大きいため既定 1 並列。CPU/メモリに余裕がある場合だけ
  増やす。
- キャッシュ上限を超えた話別キャッシュは古いファイルから削除される。上限は
  `NAROU_RS_CACHE_MAX_BYTES` または `cache.max-bytes` で調整する。
- 一時ファイルは `/tmp` (tmpfs にする場合はサイズ上限を付ける)。大容量 EPUB の
  生成で溢れないよう、tmpfs サイズと `/cache` のディスク容量を確保する。
- SQLite は WAL + busy_timeout + 読み取りプールを持つ。DB と WAL は `/data`
  (永続ディスク) に置き、`/tmp` には置かない。

## 3. メモリ最適化の仕組み

- S3 転送はストリーム/チャンク処理で、本文全体を一括でメモリへ展開しない。
- EPUB / ZIP 生成は入力・出力を順次処理し、画像は 1 枚ずつ扱う。
- キャッシュは容量上限と古い順の削除で無制限増加を防ぐ。
- 同時実行数 (取得・変換・S3 接続) を設定で制限する。
- ログレベルを `info` 以上に保ち、過度な `debug`/`trace` 出力を常用しない。
- 既存の `economy` 設定 (`nosave_diff`, `nosave_raw` 等) や
  `sqlite.mirror-files=false` でディスク/メモリを節約できる。

## 4. 負荷試験

合成データ/ローカル S3 fixture を使い、本番の資格情報・実データを使わない。

```sh
# 一括更新・大規模ライブラリ・巨大 EPUB・大量挿絵の回帰 (既存テスト群)
cargo test --workspace --all-targets --no-fail-fast
cargo test -p narou_rs --features lite --test s3_server_backend
cargo test -p narou_rs --features lite --test transfer_archive_e2e
cargo test -p narou_rs --features lite --test native_browser_epub_plan
```

実バイナリで RSS を測る場合は `/proc/<pid>/status` の `VmRSS` または
`podman stats --no-stream` を、起動直後・一括更新中・画像主体 EPUB 変換中・
バックグラウンドジョブ実行中にサンプリングする。結果は平均だけでなくピークを
記録し、同居する Dantalian の RSS と合わせて VPS 全体で余裕があるか確認する。

## 5. 異常時の調整

| 症状 | 確認・調整 |
|---|---|
| OOM / コンテナ kill | `podman inspect` の OOMKilled、`journalctl`、`MemoryMax`、変換並列/画像サイズ、キャッシュ上限を確認。 |
| CPU 飽和で Dantalian が遅い | `CPUQuota`、`NAROU_RS_DOWNLOAD_PARALLEL`、`NAROU_RS_CONVERT_PARALLEL` を下げる。 |
| ディスク不足 | `/cache` 上限、`/tmp` 残骸、出力 EPUB 保管、`/data/backups` を確認。 |
| S3 タイムアウト多発 | ネットワーク/プロバイダ状態、`S3_TIMEOUT_SECONDS`、`S3_MAX_RETRIES`、`S3_MAX_CONNECTIONS` を調整。 |
| SQLite busy | `db.sqlite` がローカル永続ディスクか、変換/更新の同時数を上げ過ぎていないか確認。 |
