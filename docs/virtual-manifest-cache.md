# バーチャル小説マニフェストキャッシュ (S3)

バーチャル小説のブラウザ EPUB plan (schema 3) は、サーバー側で本文を読まずに
TOC・セクション順・挿絵候補を組み立てる。このメタデータだけの `VirtualManifest` を
S3 に短期キャッシュし、同じ内容指紋の再リクエストで TOC・挿絵索引・
候補一覧の再構築を省略する。

## 保存先とキー

- 専用プレフィックス: `virtual-cache/`（ソースの `novels/` 等とは分離）
- キー: `virtual-cache/<virtual_id>/<fingerprint>/manifest.json`
- 値: `VirtualManifest` JSON（`schema_version`, `fingerprint`, `virtual_id`,
  `created_at_ms`, `toc`, `sections`, `members`）。本文・画像バイト列は含めない
- D1 にはキャッシュ用テーブル・行を追加しない

## 指紋（fingerprint）

`virtual_novel_type` などのバーチャル小説メタデータ、メンバー順、各メンバーの
`id` / `sitename` / `file_title` / `use_subdirectory` / `title` / `last_update`、
および `novel_access_gates.content_revision`（gate 行が無い旧データは 0）から
SHA-256 を作る。カスタム EPUB 順は対象外（従来の discovery 経路へフォールバック）。

## ロールと書き込み

- reader ロールはキャッシュを読むだけ。ヒット時は S3 GET 1 回で済む
- writer ロールは直接 S3 に PUT し、同じバーチャル小説のプレフィックス配下の保持数を整理する
- reader がミスして生成したマニフェストは、認証済みの writer 制御経路
  `POST /api/control/virtual-manifest` へ転送して writer が保存する
  （reader は共有 S3 に書き込まない）。保存失敗は読み取りを失敗させない

## GC: バーチャル小説ごとに最新 K 件

- 定数 `virtual_manifest_cache::KEEP_LATEST = 8`
- マニフェストの `created_at_ms`（writer が保存時に設定）を新しい順に並べ、
  9 件目以降だけを S3 から削除する
- GC はキャッシュ保存のたびにそのバーチャル小説のプレフィックスだけを一覧して行う。
  ソースオブジェクトや他作品には触れない
- 削除・一覧はページングし、S3 の `LastModified` に依存しないので
  時刻を返さない S3 互換ストレージでも動作する
- 同時に複数 writer が保存しても、最終的には次に保存した側の整理で K 件に収束する。
  マニフェストは再生成可能な派生データなので、競合時に古い側が消えても正しさには影響しない

## 無効化と容量

メンバー内容・メタデータ・順序が変わると指紋が変わり、新しいキーが作られる。
古い指紋は次回保存時の最新 K 件整理で削除される。K 件は各バーチャル小説について
常に残るため、S3 容量はおおよそ「バーチャル小説数 × K × マニフェストサイズ」で頭打ちになる。
