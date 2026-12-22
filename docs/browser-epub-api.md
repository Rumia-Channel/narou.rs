# ブラウザ EPUB 変換 API / WASM ABI (実装済み)

日付: 2026-12-22
状態: **narou.rs 側実装済み** (Worker の plan API + GPL epub_wasm 成果物)。
Dantalian 側の組み込み手順は [dantalian-worker-handoff.md](dantalian-worker-handoff.md) を参照。

## 1. 概要

Worker が変換計画 (plan) と短命の presigned S3 GET URL を返し、利用者の
ブラウザが AozoraEpub3_Lite (wasm) で EPUB を生成する。Worker は出力 EPUB
の生成も入力バイトの中継も行わない。Native サーバーは Phase 1 では
unsupported_platform を返す (既存の Worker EPUB へフォールバック)。

実装の範囲は既存の Worker EPUB GET の **cached converted-text lane** と同じ。

- 作品がバーチャル小説でない
- EPUB order のサイドカーが無い (order.is_none())
- convert.keep-txt が有効 (NAROU_RS_KEEP_TXT か local 設定。既定 off)
- S3 content_objects に converted_text (novel.txt) が存在する
  (転送参照の backend=s3 でも可。D1/legacy は対象外)
- 参照/保存済みの挿絵が S3 (dedup プールまたは旧挿絵配置) に解決できる
- Worker のビルドにブラウザエンジン成果物が含まれている

条件を外れた場合は supported:false と fallback_reason を返す。呼び出し側は
従来の /api/read/v1/novels/{id}/epub (または /api/narou/novels/{id}/epub →
302) にフォールバックする。

## 2. エンドポイント (v1 / v2 / read v1)

### 2.0 ON/OFF 設定 (Web UI Global タブ)

- グローバル設定 `convert.browser-epub` (Boolean、既定 true) を Web UI の
  「設定 → Global」タブ (GET/POST `/api/global_setting`) から変更できる。
- false にすると Worker の plan API は supported:false、fallback_reason
  `browser_epub_disabled` を返し、入力の presign も engine 参照も行わない。
  各クライアントは従来の Worker EPUB 取得へフォールバックする。
- plan は設定を毎回 fresh に読む (30秒キャッシュ越しに読まない) ため、保存直後
  から挙動が切り替わる。Native の plan API は元々 unsupported_platform。
- Dantalian 側の `narou.browser_epub` はクライアント側のオプトイン設定で、
  narou.rs の convert.browser-epub とは独立。両方有効なときだけ使う。
- グローバル設定のデフォルト表示のため、`default_global_setting_value` で
  convert.browser-epub の既定値 true を Web UI に返す。

すべて GET / HEAD のみ。カスタムリクエストヘッダー不要。

| パス | 認証 | CORS | 備考 |
|---|---|---|---|
| GET/HEAD /api/v1/novels/{id}/browser-epub/plan | Bearer トークン (または CF Access Service Token、既存 authorize) | なし (API クライアント用) | 外部 API v1 |
| GET/HEAD /api/v2/novels/{id}/browser-epub/plan | 同上 | なし | 外部 API v2 |
| GET/HEAD /api/read/v1/novels/{id}/browser-epub/plan | 既存 UI セッション/Access 認証 | 既存の external-api.allowed-origins による credentialed CORS (GET/HEAD、Range のみ preflight 許可) | Dantalian 等ブラウザ連携用 |

Native でも同じ 3 ルートを認証込みで登録するが、200 で
{"schema_version":1,"supported":false,"fallback_reason":"unsupported_platform"}
を返す。認証失敗は既存どおり 401/403。不正な ID は 400。存在しない作品は
Worker では 404。応答はすべて Cache-Control: no-store。許可 Origin の
preflight は既存の read API と同じ。

Dantalian ブラウザは既存の connection.api_base (= {narou.url}/api/read/v1) を
使い、credentials: "include", cache: "no-store", referrerPolicy: "no-referrer"
で plan を取得する。外部ツール/API クライアントは /api/v1 か /api/v2 に
Bearer トークンでアクセスできる (v1/v2 は従来どおり CORS を提供しないので、
ブラウザからの直接クロスオリジンアクセスには /api/read/v1 を使う)。

## 3. Plan レスポンス

形 (例。engine URL/hash と inputs は実際の値):

    {
      "schema_version": 1,
      "supported": true,
      "plan": {
        "schema_version": 1,
        "engine": {
          "build_id": "7bc5ed28...64hex",
          "abi_version": 1,
          "schema_version": 1,
          "manifest_url": "https://narou.example/assets/epub-wasm/manifest.json?v=...",
          "loader_url": "https://narou.example/assets/epub-wasm/epub_wasm.js?v=...",
          "loader_sha256": "...",
          "wasm_url": "https://narou.example/assets/epub-wasm/epub_wasm_bg.wasm?v=...",
          "wasm_sha256": "..."
        },
        "novel": {
          "id": 4, "revision": "2026-10-15T00:00:00Z",
          "title": "...", "author": "...", "filename": "....epub"
        },
        "options": {
          "title": "...", "author": "...", "vertical": true,
          "cover_from_first_image": false, "font_always": false,
          "line_height": 1.8, "rotate_image": null,
          "image_compress": null
        },
        "illustration_index": null,
        "stored_illustrations": ["挿絵/<sha256>.png"],
        "cover_image": null,
        "object_prefix": "novels/<site>/<file_title>",
        "inputs": [
          {
            "key": "novels/<site>/<file_title>/novel.txt",
            "role": "text",
            "url": "https://s3.../bucket/prefix/content/<nonce>.bin?X-Amz-...",
            "size": 123, "stored_size": 80,
            "encoding": "brotli", "crc32": 123456,
            "sha256": "<decoded sha256 hex>",
            "expires_at": "2026-...Z"
          },
          {
            "key": "novels/<site>/<file_title>/挿絵/<sha256>.png",
            "role": "illustration",
            "url": "https://s3.../...",
            "size": 100, "stored_size": 100,
            "encoding": "none", "crc32": 0,
            "sha256": null,
            "expires_at": "..."
          }
        ],
        "max_images": 512,
        "url_ttl_seconds": 300
      }
    }

### フィールド

- schema_version: DTO スキーマ番号 (現在 1)。一致しなければフォールバック。
- supported / fallback_reason: false の理由。既知の理由:
  browser_epub_disabled, virtual_not_supported, custom_order, keep_txt_off,
  engine_unavailable, s3_unavailable, text_not_s3, illustrations_not_s3,
  not_cached, illustration_limit。未知の理由もフォールバックとして扱う。
- engine: ビルド済み wasm-bindgen artifact。loader_url/wasm_url は ?v=build_id
  付きで Worker の静的アセットから配信される。loader_sha256 / wasm_sha256 は
  取得後のハッシュ検証に使う。build_id は artifact のビルド入力と worker
  ビルドで一致し、manifest.json と codec_info() で相互確認できる。
- novel.revision: サーバーが読んだ NovelRecord.last_update (RFC3339)。
  Dantalian の既存 last_update キャッシュ判定に使う。
- options: サーバーが解決した変換オプション。assets_dir や生設定 YAML は
  含まない。rotate_image は null | "off" | "cw90" | "ccw90"。
  image_compress は null または {compress?:bool,jpeg_quality?:u32,
  max_width?:u32,max_height?:u32}。
- illustration_index: IllustrationIndex の JSON (旧透過 YAML スキーマ)。
  null は索引なし。index の rewrite もサーバーと同じ内容。
- stored_illustrations: set_image_names に渡す名前 (cover ファイル名や
  挿絵/<filename>)。S3 dedup プールにだけ実体がある挿絵も、サーバーが
  converted_text を scan して参照を probe して含める。
- cover_image: 明示的 cover.jpg/cover.png/cover.jpeg のファイル名。
- object_prefix: NovelObjectKeys.prefix。wasm は画像入力キーを
  <prefix>/挿絵/<sanitized> または <prefix>/<root file> として扱う。
- inputs: すべての取得対象。role は "text" (必ず1件) と "illustration"。
  key は論理 ObjectKey。url はストレージの実体を指す presigned GET。
  size は論理/デコード後サイズ、stored_size はオブジェクトの生バイト長。
  encoding は "none" | "brotli" | "deflate" (content_objects の stored
  encoding)。crc32 はデコード後 CRC32 (encoding=none で未検証なら 0)。
  sha256 は分かる場合のデコード後小文字 hex (text は必須、画像は通常 null)。
  expires_at は URL の失効時刻 (UTC RFC3339)。URL の生バイト長は最大512枚の
  挿絵+text で上限あり、TTL は現在 300 秒。

### エラー / フォールバック

- plan は認証・CORS・ID 検証のエラー以外は 200 JSON で supported:false を返す。
- 401/403: 既存のログイン導線へ。フォールバックで隠さない。
- 404 (作品なし) / 5xx / 非 JSON / CORS 失敗 / supported:false / engine
  build_id・schema 不一致 / artifact 取得失敗 / URL 403 (TTL 切れ) / 変換・
  EPUB 検証失敗: 既存 Worker EPUB 取得へフォールバックする。
- TTL 切れや変換中の更新検出時は plan を再取得してよい。再取得 plan が同じ
  novel.revision と入力なら再試行、変わっていれば新しい plan で最初から。

## 4. WASM artifact とビルド

- crate: epub_wasm/ (package narou_epub_wasm, license GPL-3.0-only)。
  narou_rs を worker-runtime feature でリンクし、AozoraEpub3_Lite を含む。
  非GPLの transfer_wasm には混ぜない。
- ビルド: node scripts/build-epub-wasm.mjs [--install-bindgen] [--verify]
  [--out dir]。成果物は target/epub-artifacts/:
  manifest.json, epub_wasm.js, epub_wasm_bg.wasm。
- worker_entry/build_assets.mjs が上記を実行/検証し、
  worker_entry/public/assets/epub-wasm/ へコピーする。manifest.json は
  build.rs が OUT_DIR/epub_engine.json に写し、epub_engine::engine_for_origin
  が origin 付きの URL を plan に埋める。成果物が無いビルドでは
  engine_for_origin=None となり plan は engine_unavailable を返す。
- 配信: Worker 静的アセット /assets/epub-wasm/*。public/_headers で
  Access-Control-Allow-Origin: * (公開 GPL artifact、credentials 不要) と
  immutable キャッシュを付け、manifest.json は no-cache。loader/wasm は
  クエリ ?v=build_id でキャッシュを更新する。LICENSE.md と SOURCE.txt
  (ライセンス/ソース/ビルドID) も同じディレクトリに同梱。
- Native GPL 版 (--features lite): build.rs が target/epub-artifacts を検証し、
  epub_wasm.js / epub_wasm_bg.wasm / manifest.json / LICENSE.md / SOURCE.txt を
  バイナリへ埋め込む。Native の /assets/epub-wasm/* が同じ内容を
  Access-Control-Allow-Origin: * で配信する (manifest/license/source は
  no-store、?v=build_id 付き loader/wasm は immutable)。標準の非GPL Native
  ビルドはこの artifact を一切埋め込まず、/assets/epub-wasm/* は 404。
  Native の plan API は引き続き unsupported_platform (presigned S3 を発行しない)
  だが、GPL 版の成果物同梱は local-build --gpl / GPL release zip / GPL Linux
  workflow で NAROU_RS_REQUIRE_EPUB_ARTIFACTS=1 により fail-closed 検証される。
  package-release.ps1 は -Variant GPL のとき -EpubArtifactsManifest を必須にする。
- ブラウザ実装は loader JS を (1) 同一 origin にホスト/ベンダーするか、
  (2) worker の CSP で narou.rs origin を許可して import する。wasm は
  engine.wasm_url から fetch し sha256 を engine.wasm_sha256 と照合して
  wasm-bindgen init({module_or_path: wasmBytes}) に渡す。

## 5. コールバック ABI (BROWSER_EPUB_ABI_VERSION = 1)

epub_wasm.js のエクスポート:

- codec_info() -> JSON 文字列 {build_id, abi_version, schema_version}
- convert_epub(plan_json, read_input, staged_read, staged_write,
  staged_delete, write_output, progress) -> Promise<JSON 文字列>
  返却 JSON: {bytes_written, images}

コールバック (wasm から呼ばれ、Promise は await される):

- read_input(key: string, offset: number, length: number) -> Promise<Uint8Array>
  plan.inputs の該当 key の **生(stored)バイト**の offset から length を返す。
  length は 65536 以下、範囲は 0..stored_size。JS は key ごとに input.url を
  一度 fetch して Blob/ArrayBuffer を保持し、slice を返すだけでよい。
  encoding のデコード・CRC/SHA 検証は wasm 側で行う。credentials は omit。
- staged_read(key, offset, length) -> Promise<Uint8Array>
  JS 側 staged slot から offset..offset+length (<=64KiB) を返す。
- staged_write(key, chunk: Uint8Array) -> Promise<void>
  staged slot に chunk (<=64KiB) を追記する。offset は不要。
- staged_delete(key) -> Promise<void>
  staged slot を削除する。無ければ no-op。cleanup 成功のため reject しない。
- write_output(chunk: Uint8Array) -> Promise<void>
  EPUB の出力チャンク (<=64KiB)。背圧のため await される。Blob 部品や
  File System Access の書き込み等へ渡す。
- progress(phase: string, done: number, total: number) -> void (sync)
  phase は "scan" | "stage" | "writing" | "done"。total=0 は不明。

JS 側 staged slot はメモリ上の key -> バイト列/Blob 部品でよい (変換終了時に
wasm が全 staged key を staged_delete する)。入力 key は staged にせず、
read_input で処理する。convert_epub は plan.schema_version を照合する。

## 6. 実装・検証

- Worker plan builder: worker_entry/src/epub_stream.rs
  (browser_epub_plan_response, resolve_text_input,
  resolve_illustration_input, probe, options)。fresh settings read で
  convert.keep-txt の変更をキャッシュ越しに読まない。
- S3 署名: S3Store::presign_storage_key は content/transfer 行の bucket
  相対 blob キーに deployment prefix を前置して署名する。挿絵は
  presign_get_url_prefer_existing を使う。
- 検証: cargo test --lib (Native ルート/DTO/署名・probe 純関数)、
  cargo clippy -p narou_epub_wasm --target wasm32-unknown-unknown -- -D warnings、
  node scripts/build-epub-wasm.mjs --verify、node epub_wasm/tests/smoke.mjs、
  Native frontend tests (standard: 欠落/404、--features lite +
  NAROU_RS_REQUIRE_EPUB_ARTIFACTS=1: manifest/build_id/全 artifact/MIME/CORS 一致)、
  scripts/package-release.ps1 の GPL manifest 必須/Temp zip 検査、
  workerd read_worker.mjs: 45/45 checks。read_worker では
  /api/v1・/api/v2・/api/read/v1 の plan、オリジン拒否、CORS、brotli
  converted_text と pool-only 挿絵の presigned 取得、実 wasm 変換、
  Worker 生成 EPUB との全 entry 比較 (OPF の dcterms:modified のみ正規化)、
  keep-txt off フォールバックを確認。
