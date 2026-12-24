# S3 読み出し経路の並列化 (Cloudflare Workers)

日付: 2026-12-22

対象: Worker が S3 互換ストレージから小説本文・挿絵・転送データを読む経路。
単一 GET の Range 分割ではなく、**複数オブジェクトの読み出しを、Cloudflare
Workers の同時接続枠とサブリクエスト予算の内側で重ねる**方式を採用した。

## Workers 側の制約

2026-12 時点の Cloudflare 公式ドキュメント:

- 同時に開ける外向き接続は 1 リクエストあたり **6**。2026-04-09 の緩和後は
  「応答ヘッダ待ち」の接続数だけがこの 6 の対象で、ヘッダ到着後の本文転送は
  枠を消費しない(<https://developers.cloudflare.com/workers/platform/limits/>,
  <https://developers.cloudflare.com/changelog/post/2026-04-09-relaxed-connection-limiting/>)。
- サブリクエストは Workers Free 50/req、Paid 10,000/req (既定、設定可)。
  本プロジェクトは Workers Paid の長い変換・転送ジョブを前提にしているが、
  S3 の1オブジェクト読み出しでサブリクエストを増やさないことが重要。
- wasm は単一スレッドなので、並列化できるのは I/O 待ち (ヘッダ待ち・本文転送)
  であり、復号・ハッシュ検証などの CPU 処理は自然に直列化される。
- Worker の fetch 応答本文は pull 駆動。ストリームを drop すると
  `FetchAbortGuard` がリクエスト自体を abort し、残りを EOF まで読まない。

## 採用した並列化: 最大4の順序付きウィンドウ

追加の接続枠・サブリクエストを増やさず、他経路 (D1 等) と 6 枠を共有するため
**ウィンドウは 4** に抑える。対象は既知の小さい S3 オブジェクトだけで、
1 オブジェクトにつき従来どおり GET 1 回。各 Future の完了順に依存せず、必ず入力順で
結果を返す。メモリは保持ウィンドウ分だけ上界を持つ。

### 1. Worker writer のまとめ読み (`worker_entry/src/content_store.rs`)

- `ContentStore::read_small_leased_many`: `content_objects` の参照が引けて
  `stored_size <= 64 KiB` かつ `size <= 64 KiB` の連続区間を、残り予算の範囲で
  `futures::stream::iter(...).buffered(4)` に載せる。各 future は S3 からの
  オープン、復号、CRC/SHA-256 検証、`collect_limited` までを完結し、結果は
  入力順に取り出す。大きい参照・既知サイズなし・D1・legacy/unmapped は
  従来の逐次分岐のまま。
- `TransferReferenceStore::read_small_leased_many`: `backend == "s3"` かつ
  `size <= 64 KiB` の転送参照も同様に、本文・SHA 検証まで 4 並列で読む。
  通常オブジェクト側へのフォールバック結果と参照ヒットの順序・停止点は不変。
- バッチ前後の reader lease 検査は従来どおり 1 回ずつ。並列 future 内では
  lease を更新しない。

### 2. Worker reader のまとめ読み (`worker_entry/src/reader_sections.rs`)

- `content_objects` ヒットの小さいセクション (stored/decoded とも ≤64 KiB):
  生 GET 本文を 4 並列で `Vec<u8>` (宣言 stored_size で有界) に読み切り、
  公開順に 1 件ずつ `verify_content_blob` → `collect_limited` で復号・検証する。
  デコーダ同時実行は 1 つに保ち、処理順・8 秒の新規オープン打ち切り・予算の
  事前停止は従来どおり。
- S3 の小さい transfer 参照 (`backend == "s3"`, `size <= 64 KiB`): 本文と
  SHA-256 検証まで 4 並列で読み、入力順に消費する。
- 大容量・D1・legacy/unmapped は従来の逐次経路。配信 reader の lease 権限は
  バッチ前後の 2 回だけ行使し、並列 future 内では D1 に書かない。

### 3. 転送 export バッチ (`src/application/transfer.rs` `export_batch`)

凍結済みバッチ計画 (`plan.segments`, 最大 100 レコード・合計約 8 MiB) を
`(file_id, chunk_index)` に展開し、`read_export_file` を `.buffered(4)` で
順序保持のまま並列取得する。ヘッダのフレーム化・`last`・本文/レコード上限・
最初のエラー順序は従来の逐次ループと同一で、`begin_export_read` /
`finish_export_read` はバッチにつき 1 回のまま。Worker の `stage_stream` が
呼ぶ `ensure_execution` は同一 owner の冪等な lease 更新なので並列安全。
この変更は shared engine にあるため Native Web の transfer にも適用される。

### 4. 挿絵 stat ウィンドウ (`src/downloader/mod.rs`)

`ILLUSTRATION_VERIFY_WINDOW` は native 8 のまま、wasm (Workers) だけ 4 に下げた。
これまでは stat 8 並列が Workers の同時ヘッダ待ち 6 を超えていた。stat は
メタデータのみで本文を保持しないため、4 並列でも十分に効く。

### 5. ブラウザ EPUB plan のまとめ読みと挿絵単一プローブ (2026-12-24)

`worker_entry/src/browser_epub_source.rs` および `worker_entry/src/epub_stream.rs` の
ブラウザ EPUB `plan` 組み立てでも同じ 4 並列ウィンドウと一括照会を使う:

- 通常ソース plan は `setting.ini` / `replace.txt` / `converter.yaml` を
  `lease.read_small_many` で一括取得し、生本文セクションも 64 話・4 MiB のウィンドウ単位で
  `read_small_many` に載せて 4 並列 S3 GET とバッチ単位の lease 検査を共有する
  （canonical キー欠落時のみ legacy ファイル名へフォールバック）。
- 挿絵入力 (`resolve_illustration_inputs`) は `transfer_object_refs` を `IN` で一括照会し、
  参照ヒット時は `presign_storage_key` の署名のみで完結させる。参照がない通常の挿絵キーは
  `S3Store::stat_with_presigned_get` により pool / legacy 配置のメタデータ確認と presigned GET
  生成を 1 回のプローブで行い（presign 前の再プローブを省略）、通常アセット (`cover` 等) は
  4 並列で `stat` + presign する。詳細は [browser-epub-api.md](browser-epub-api.md) §6 を参照。

## 採用しなかった案: 1 本の S3 GET を複数 Range GET に分割

`S3Store::stream_range` の内部を分割すると、1 論理読み出しのサブリクエスト数が
`ceil(length / chunk)` に増え、Free の 50/req やジョブ側ソフト予算 850 を
圧迫する。また Content-Range / 416 / If-Match / ETag の検証を部分ごとに
再実装する必要があり、既存の「S3 range は 1 GET」契約とテストに反する。
大きな単一オブジェクトは現行のストリームを維持し、複数オブジェクトの
まとめ読み・転送バッチ・挿絵 stat の並列化を優先した。

## 検証

- `cargo test --lib -- transfer::`: 169 passed (export_batch の順序・同時数≤4・
  先頭エラー・フレーミング・予算テストを含む)
- `cargo test --test reader_storage`: 10 passed (小オブジェクトのウィンドウの予算テスト)
- `cargo clippy --lib -- -D warnings` / Worker wasm check: 成功
- workerd `worker_entry/tests/transfer.mjs`: 全ケース成功
- workerd `worker_entry/tests/read_worker.mjs`: **44/44 checks 成功**。
  実 S3 fixture で小セクションの並列読み (overlapped 4)・順序・混在 D1/S3
  再検証・lease/gate・キャンセルを確認 (1922 S3 requests / 0 D1 writes)
- workerd `worker_entry/tests/content_storage.mjs`: 全チェック成功 (S3 本文・挿絵・移行・大量話数・EPUB・キャンセル/再開を含む)

## 今後の候補

大きい挿絵の EPUB ステージングループ (`epub_stream.rs`) や、外部 API の全話
逐次取得はまだ逐次経路が残る。ただし大きいオブジェクトを 4 本同時に本文まで
バッファするとメモリを 4 × サイズだけ抱えるため、小さく有界なオブジェクトの
ウィンドウから段階的に広げるのが安全である。
