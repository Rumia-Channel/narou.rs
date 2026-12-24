# Native CLI 小説データ転送の性能改善 (2026-12-22)

対象: `narou export` / `narou import` (Native CLI、YAML / SQLite ライブラリ)。
転送アーカイブ形式・CLI オプション・出力内容は変更しない。

## 調査で確認した主な原因

- `StagedArchive::read` が共有挿絵ブロブを参照数だけ再展開・再ステージしていた。
- `write_novel_files` が 1 ファイルごとに `block_on` を呼び、そのたびに Tokio ランタイムを生成していた。
- FS ストアの `stage_stream` が呼び出しのたびに `.narou-staging/` 全体を期限切れ確認のため走査し、
  取り込み終了までステージを消さないためファイル数に対して O(F²) の stat をしていた。
- 取り込み開始時に、上書き対象がない場合でもライブラリ全作品の writer guard を取得していた。
- 新規作品ごとに `all_records()` の全件線形探索で重複を確認し、サイト定義を毎回読み直していた。

## 対応

- `src/transfer/staged.rs`: ZIP の物理エントリ (`zip_index`) ごとに 1 回だけステージし、
  共有ブロブを参照する論理ファイルへ `StagedAsset` を複製して割り当てる。cleanup 登録も 1 回。
- `src/native/transfer.rs`:
  - `write_novel_files` のインストールループを 1 回の `block_on` にまとめた。
  - overwrite 予定の作品 URL に対する writer guard だけを取得するよう変更。
  - 重複確認を `Database::get_by_toc_url` (インメモリ索引) に変更。
  - サイト定義を import 開始時に 1 回だけ読み、新規作品へ渡す。
- `src/native/object_store.rs`: `stage_stream` からの自動期限切れスキャンをプロセス単位で
  60 秒に 1 回へ制限。明示的な `collect_expired_stage_files` は従来どおり即時実行する。

## 検証

- `cargo test --lib -- transfer::staged`: 共有ブロブが 1 回だけステージされ、両作品へ復元される回帰テストを含む。
- `cargo test --lib -- native::transfer native::object_store`: 84 件成功 (スロットル回帰テストを含む)。
- `cargo test --test transfer_archive_e2e`: 12 件成功 (共有挿絵 export/import を含む)。
- `cargo test --lib`: 1856 passed / 2 ignored。

## 残っている大きなコスト (今後の候補)

取り込みは 1 ファイルごとに stage → インストール時に再 stage → 証跡（proof）と gate の fsync を行う。
さらに 1 作品ごとに全ライブラリの record スナップショットを保存する。
これらをバッチ化するにはストアの複数ファイル原子的インストール API と、作品登録の
バッチ確定 (ID 予約・タグ連番・バーチャル小説の原子性を保ったまま) が必要で、今回は安全な範囲に留めた。
