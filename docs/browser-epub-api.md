# ブラウザ EPUB 変換 API / WASM ABI (実装済み)

日付: 2026-12-23
状態: **narou.rs 側実装済み (全ソースレーン対応・schema 3)** (Worker の plan API + Native Server の S3 コンテンツバックエンド plan API + GPL epub_wasm 成果物)。
Dantalian 側の組み込み手順は [dantalian-worker-handoff.md](dantalian-worker-handoff.md) を参照。

## 1. 概要

Worker が変換計画 (plan) と短命の presigned S3 GET URL を返し、利用者の
ブラウザが AozoraEpub3_Lite + narou.rs 本文コンバーター (wasm) で EPUB を生成する。
Worker は出力 EPUB の生成も入力バイトの中継も行わない。Native サーバーも
S3 コンテンツバックエンド構成では同じ schema 3 plan を返し、ブラウザが
presigned S3 GET から直接入力を取得する (サーバーはバイトを中継しない)。
ローカル (非 S3) 保存の Native は従来どおり `unsupported_platform` を返す。

**cached converted_text (`novel.txt`) は任意の高速経路であり、前提ではない。**
Worker の EPUB 生成と同じ全ソースレーンを plan/wasm が扱う:

- 通常作品の cached converted_text レーン: 非バーチャル、EPUB order sidecar なし、
  `convert.keep-txt` 有効、かつ converted_text が S3 から presign 可能なときだけ。
  入力は role `text` + `illustration`。
- 通常作品の source レーン: 未変換/`convert.keep-txt=false`/`novel.txt` 欠落/
  D1 の converted_text、EPUB order sidecar あり (独自順)、など。生の TOC・本文
  セクション・設定を入力に、wasm が本文をレンダリングする。
- 独自 EPUB 順: `epub-order.json` の `SavedOrder::apply` と同じ章見出し・順序を
  適用し、`convert_ordered_epub` と同じ入力順/見出しで再レンダリングする。
  空/reset の非 custom sidecar は通常の `convert_only` と同じ原順。
- バーチャル小説: メンバー順・各メンバー TOC/本文・挿絵索引/画像を解決し、メンバー
  ごとの章見出しと挿絵エイリアス (`挿絵/v<id>-<ordinal>...`) を適用して
  1 冊に結合・レンダリングする。`load_book` と同じ規則。
- 条件を外れた場合 (S3 入力にできない本文/挿絵、TOC/検証不整合、成果物なし、
  ON/OFF 設定 OFF、挿絵上限超過) は supported:false と fallback_reason を返す。
  呼び出し側は従来の /api/read/v1/novels/{id}/epub (または
  /api/narou/novels/{id}/epub → 302) にフォールバックする。

source レーンの plan はサーバー側で TOC/セクション/挿絵候補を解決し、
S3 入力の presigned URL を含める。wasm は各セクション YAML を取得・サイズ/SHA-256/
世代検証してから本文をレンダリングし、既存の AozoraEpub3_Lite 経路で EPUB を組む。
詳細は §3 と §5。

## 2. エンドポイント (v1 / v2 / read v1)

### 2.0 ON/OFF 設定 (Web UI Global タブ)

- グローバル設定 `convert.browser-epub` (Boolean、既定 true) を Web UI の
  「設定 → Global」タブ (GET/POST `/api/global_setting`) から変更できる。
- false にすると Worker の plan API は supported:false、fallback_reason
  `browser_epub_disabled` を返し、入力の presign も engine 参照も行わない。
  各クライアントは従来の Worker EPUB 取得へフォールバックする。
- plan は設定を毎回 fresh に読む (30秒キャッシュ越しに読まない) ため、保存直後
  から挙動が切り替わる。Native の plan API も毎回 fresh に読み、false のときは
  S3 presign も engine 参照も行わず `browser_epub_disabled` を返す。
- Dantalian 側の `narou.browser_epub` はクライアント側のオプトイン設定で、
  narou.rs の convert.browser-epub とは独立。両方有効なときだけ使う。
- グローバル設定のデフォルト表示のため、`default_global_setting_value` で
  convert.browser-epub の既定値 true を Web UI に返す。

### 2.1 エンドポイント一覧

すべて GET / HEAD のみ。カスタムリクエストヘッダー不要。

| パス | 認証 | CORS | 備考 |
|---|---|---|---|
| GET/HEAD /api/v1/novels/{id}/browser-epub/plan | Bearer トークン (または CF Access Service Token、既存 authorize) | なし (API クライアント用) | 外部 API v1 |
| GET/HEAD /api/v2/novels/{id}/browser-epub/plan | 同上 | なし | 外部 API v2 |
| GET/HEAD /api/read/v1/novels/{id}/browser-epub/plan | 既存 UI セッション/Access 認証 | 既存の external-api.allowed-origins による credentialed CORS (GET/HEAD、Range のみ preflight 許可) | Dantalian 等ブラウザ連携用 |

Native でも同じ 3 ルートを認証込みで登録し、Worker と同じ schema 3 plan を
返す (認証失敗は既存どおり 401/403、不正な ID は 400、存在しない作品は 404)。
応答はすべて Cache-Control: no-store、HEAD は GET と同じヘッダで body なし。
許可 Origin の preflight は既存の read API と同じ。

Native のフォールバック理由:

- `convert.browser-epub=false` (fresh 読出し): `browser_epub_disabled`
- 非 GPL ビルド (`--features lite` なし): S3 構成なら `engine_unavailable`
- ローカル (非 S3) 保存: `unsupported_platform`
- S3 コンテンツバックエンド (`s3.content-backend=s3`、環境変数
  `NAROU_RS_CONTENT_BACKEND=s3`): cached converted_text レーン、通常 source
  レーン、独自 EPUB 順、バーチャル小説 (schema 3 metadata-only plan) を提供。
  入力が S3 に無い/非 S3 参照/欠落/世代不一致/挿絵上限の場合は Worker と同じ
  `s3_unavailable` / `text_not_s3` / `sections_not_s3` /
  `illustrations_not_s3` / `section_missing` / `section_changed` /
  `toc_missing` / `virtual_not_supported` / `illustration_limit` を返す。
- S3 presign は `NativeStores::presigned_input_resolved` が解決する
  (transfer 参照 → content_objects → Native remote marker → 挿絵/直接キー)。
  通常挿絵は S3 pool/legacy レイアウトを probe して署名する。Native plan は
  読み取り専用で、Worker の virtual manifest S3 キャッシュは書き込まない。
- 逆プロキシ配下では `server-reverse-proxy.enable=true` のときだけ
  `X-Forwarded-Proto` を scheme に採用し、Host は許可リスト検証済みの
  Host ヘッダを使う (`X-Forwarded-Host` は信頼しない)。

Dantalian ブラウザは既存の connection.api_base (= {narou.url}/api/read/v1) を
使い、credentials: "include", cache: "no-store", referrerPolicy: "no-referrer"
で plan を取得する。外部ツール/API クライアントは /api/v1 か /api/v2 に
Bearer トークンでアクセスできる (v1/v2 は従来どおり CORS を提供しないので、
ブラウザからの直接クロスオリジンアクセスには /api/read/v1 を使う)。

## 3. Plan レスポンス

形 (例。engine URL/hash と inputs は実際の値):

```json
{
  "schema_version": 3,
  "supported": true,
  "plan": {
    "schema_version": 3,
    "engine": {
      "build_id": "218b4a43...64hex",
      "abi_version": 2,
      "schema_version": 3,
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
    "illustration_sources": {},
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
```

### フィールド

- schema_version: DTO スキーマ番号 (現在 3)。plan は 3 を返し、wasm は
  schema_version 3 のみ受け付ける。一致しなければフォールバック。
- supported / fallback_reason: false の理由。既知の理由:
  browser_epub_disabled, engine_unavailable, s3_unavailable, text_not_s3,
  sections_not_s3, illustrations_not_s3, section_missing, section_changed,
  toc_missing, virtual_not_supported (メンバー所属が読めないバーチャル小説),
  illustration_limit。未知の理由もフォールバックとして扱う。
  以前の custom_order / keep_txt_off / not_cached は source レーンで扱うため
  通常は返らない。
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
  挿絵/<filename>)。Worker の既存判定と同じ規則で解決し、S3 dedup プールに
  だけ実体がある挿絵も、サーバーが converted_text (source レーンでは生本文/
  索引) を scan して参照を probe し、S3 に存在する参照画像を出力対象に含める。
- cover_image: 明示的 cover.jpg/cover.png/cover.jpeg のファイル名。
- object_prefix: NovelObjectKeys.prefix。wasm は画像入力キーを
  <prefix>/挿絵/<sanitized> または <prefix>/<root file> として扱う。
- inputs: すべての取得対象。role は次のいずれか。
  - cached lane: "text" (converted_text 1件) と "illustration" (0..512件)。
  - source lane: "section" (本文 YAML、出力順に話数分) と "illustration" (0..512件)。
  key は論理 ObjectKey (section は実際に読む正規/legacy キー、仮想はメンバー
  のキー)。url はストレージの実体を指す presigned GET。size は論理/デコード後
  サイズ、stored_size は生バイト長。encoding は "none" | "brotli" | "deflate"。
  crc32 はデコード後 CRC32 (未検証なら 0)。sha256 は分かる場合のデコード後
  小文字 hex (text は必須、section/画像は通常 content row の値)。
  expires_at は URL の失効時刻 (UTC RFC3339)。TTL は 300 秒。
  source レーンでは本文話数 + 参照画像数に比例して入力が増える。
- source: source レーンのときだけ存在する。
  - record/settings/toc: NovelRecord / NovelSettings / TocFile の JSON。
  - converter_yaml: 作品の converter.yaml 生テキストまたは null。
  - sections: 最終出力順の [{input_key, override_headings,
    virtual_transform?}]。override_headings は独自順で見出しを TOC から上書き。
    virtual_transform は {member_index,index,href,chapter} を持つ。
  - virtual_members: バーチャル小説の [{id, aliases, dynamic_aliases?, sitename?,
    file_title?, use_subdirectory?, illustration_index?}]。メンバー順の schema 3
    plan は dynamic_aliases=true とメンバー識別子・挿絵索引を返し、wasm が本文を
    取得しながら `image_key` と同じ規則で初出順にエイリアスを割り当てる。
    独自 EPUB 順など discovery が必要な経路では従来どおり aliases を返す。
- illustration_sources: バーチャル小説でエイリアス (例 挿絵/v1-0.png) -> メンバーの
  元論理キーを引くためのマップ。wasm が画像入力の key 解決に使う。schema 3 の
  dynamic_aliases 経路では plan では空で、wasm 内で割り当て時に構築される。

### エラー / フォールバック

- plan は認証・CORS・ID 検証のエラー以外は 200 JSON で supported:false を返す。
- 401/403: 既存のログイン導線へ。フォールバックで隠さない。
- 404 (作品なし) / 5xx / 非 JSON / CORS 失敗 / supported:false / engine
  build_id・schema 不一致 / artifact 取得失敗 / URL 403 (TTL 切れ) / 変換・
  EPUB 検証失敗: 既存 Worker EPUB 取得へフォールバックする。
- TTL 切れや変換中の更新検出時は plan を再取得してよい。再取得 plan が同じ
  novel.revision と入力なら再試行、変わっていれば新しい plan で最初から。

バーチャル小説のメンバー順 plan は、メタデータのみのマニフェストを S3 の
`virtual-cache/<virtual_id>/<fingerprint>/manifest.json` にキャッシュする。
バーチャル小説ごとに最新 8 件を残し、保存時に古い指紋を整理する。詳細は
[virtual-manifest-cache.md](virtual-manifest-cache.md) を参照。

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
  Native の plan API は lite ビルドで埋め込み manifest の build_id /
  abi_version=2 / schema_version=3 / loader_sha256 / wasm_sha256 を engine に載せる。
  非 GPL ビルドは S3 構成でも engine_unavailable を返す (presigned S3 を発行しない)。
  GPL 版の成果物同梱は local-build --gpl / GPL release zip / GPL Linux
  workflow で NAROU_RS_REQUIRE_EPUB_ARTIFACTS=1 により fail-closed 検証される。
  package-release.ps1 は -Variant GPL のとき -EpubArtifactsManifest を必須にする。
- ブラウザ実装は loader JS を (1) 同一 origin にホスト/ベンダーするか、
  (2) worker の CSP で narou.rs origin を許可して import する。wasm は
  engine.wasm_url から fetch し sha256 を engine.wasm_sha256 と照合して
  wasm-bindgen init({module_or_path: wasmBytes}) に渡す。

## 5. コールバック ABI (BROWSER_EPUB_ABI_VERSION = 2)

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

JS 側 staged slot はメモリ上の `key` → バイト列/Blob 部品でよい（変換終了時に
wasm が全 staged key を `staged_delete` する）。入力 `key` は staged にせず、
`read_input` で処理する。`convert_epub` は `plan.schema_version == 3` を照合し、
`plan.source` があれば全セクション入力を読んで本文レンダリング（独自順・バーチャル
小説を含む）を wasm 内で行い、生成した `converted_text` を staged slot に書いて
から従来の AozoraEpub3_Lite 変換へ渡す。`plan.source` が無ければ従来の `role=text`
入力を読む。Dantalian 側 JS は plan を加工せずそのまま渡し、入力 URL は `key` ごとに
一度だけ fetch して保持する。source レーンでは通常の plan 応答が大きくなる
（本文話数分の section 入力）ため、URL をログ・永続化しないこと。

## 6. 実装・検証

- Native plan builder: `src/native/browser_epub_plan.rs`
  (`build_plan_response`, `plan_response_for_web`, cached / normal source /
  virtual metadata / discovery lanes) が `NativeStores::presigned_input_resolved`
  と `application::virtual_book` を再利用する。`web/external.rs` の
  `/api/v1`・`/api/v2` と `web/read_api.rs` の `/api/read/v1` が同じ
  ビルダーを呼び、認証・CORS は既存ミドルウェアのまま。engine は
  `web::frontend::EPUB_ARTIFACT_MANIFEST` から解決する。
  回帰テスト: `tests/native_browser_epub_plan.rs` (DTO / engine URL / GPL
  manifest 配信) と `src/native/browser_epub_plan.rs` の単体テスト
  (cached / source / 独自順 / virtual schema 3 / 構造化フォールバック)、
  `src/web/external.rs` のルートテスト (401/403/400/404、HEAD、CORS、
  fresh toggle、Local fallback)。
- 通常ソース/cached plan builder: `worker_entry/src/epub_stream.rs`
  （`browser_epub_plan_response`, `resolve_text_input`,
  `resolve_illustration_inputs`, `probe`, `options`, `cached_lane_eligible`）。
  fresh settings read で `convert.keep-txt` やトグルの変更をキャッシュ越しに読まない。
- 全ソース plan builder: `worker_entry/src/browser_epub_source.rs`
  （`source_settings`, `normal_source_plan`, `virtual_source_plan`、section 入力を
  `transfer`/`content_objects` から S3 presign）。通常作品は TOC/order 適用、生本文
  の世代検証/画像参照探索、リスト/索引/生参照の画像候補解決を行う。バーチャル小説は
  core `application::virtual_book::load_plan`（`load` と同じ discovery/alias/順序
  適用）の結果を S3 入力へ写す。
- WASM ソースレンダリング: `epub_wasm/src/lib.rs` の `render_source_text` が
  `plan.source` の検証・バーチャル小説のエイリアス書換・章見出し上書き・世代検証を適用し、
  shared core `application::convert::render_epub_source_stream`
  （`ConvertService` と同じ `NovelConverter` pipeline）で本文を生成して、staged slot
  経由で AozoraEpub3_Lite の EPUB 構築へ渡す。画像参照は
  `illustration_sources` を優先し、エイリアスをメンバー論理キーへ解決する。
- EPUB 画像の内容ハッシュ重複排除と明示表紙の分離（2026-12-23）:
  `epub_wasm/src/lib.rs`・Worker `worker_entry/src/epub_stream.rs`・Native `src/epub_lite.rs`
  共通で、`StreamingPreparation::mark_explicit_cover` により明示指定された表紙アセットを
  先に確定させた上で、`epub_lite::deduplicate_assets_by_content` が同一 SHA-256 を持つ
  本文挿絵を先頭アセットへ統合する。バーチャル小説の複数メンバー間で別名共有される同一画像
  なども EPUB 内に 1 つだけ格納される一方、表紙として本文から昇格する明示表紙アセットは
  同一バイト列の本文挿絵を吸収せず独立して保持する。
- S3 署名: `S3Store::presign_storage_key` は `content`/`transfer` 行の bucket
  相対 blob キーに deployment prefix を前置して署名する。挿絵は
  `transfer` 参照なら `presign_storage_key` を使い、参照のない通常の挿絵キーは
  `S3Store::stat_with_presigned_get` が pool/legacy のメタデータ probe で layout
  を確定してその URL を署名するため、presign 前の再 probe を行わない。
  挿絵以外の通常アセット（`cover` 等）は従来どおり
  `presign_get_url_prefer_existing` を使う。
- plan の読み出しバッチ化（2026-12-24）: 通常ソース plan は
  `setting.ini`/`replace.txt`/`converter.yaml` を `lease.read_small_many` でまとめ、
  生本文は 64 話・4 MiB のウィンドウで `read_small_many` して既存の 4 並列 S3 GET と
  lease 検査の共有に載せる（canonical 欠落時だけ legacy filename fallback）。
  挿絵は `transfer_object_refs` を `IN` でまとめて参照ありは署名だけ、参照なしは
  通常アセットを 4 並列 stat/presign、挿絵キーは単一 probe で解決する。
  cached レーンとバーチャル小説（metadata/独自順）も同じ `resolve_illustration_inputs`
  を使う。以前は 205 話の通常ソース plan が本文ごとに単独 `read_small`
  （各 S3 GET の前後で lease 確認）と `transfer` 参照の単独 `SELECT` を繰り返し、
  挿絵も 1 枚ずつ D1 参照・stat・pool 再 probe を直列に行っていた。
- 現行 artifact: `build_id` `7dce7a0cb7cc15b58eb156c6e933de5625e84e4979b166ede0a7b6b80addac84`
  （schema 3 / abi 2、loader / wasm はビルドごとに `manifest.json` が正）。
- 検証項目:
  - `cargo test --lib`: Native ルート・DTO・settings・virtual・source の純関数。
  - `cargo clippy -p narou_epub_wasm --target wasm32-unknown-unknown -- -D warnings`
  - `node scripts/build-epub-wasm.mjs --verify`
  - `node epub_wasm/tests/smoke.mjs`: cached および source（uncached / custom-order / virtual）。
  - Native frontend tests:
    - standard: 欠落 / 404 を確認。
    - `--features lite` + `NAROU_RS_REQUIRE_EPUB_ARTIFACTS=1`: manifest / build_id / 全 artifact / MIME / CORS の一致を確認。
  - `scripts/package-release.ps1`: GPL manifest 必須チェックと Temp zip 検査。
  - workerd `read_worker.mjs` (48/48 checks): `/api/v1`・`/api/v2`・`/api/read/v1` の plan、オリジン拒否、CORS、Web UI `convert.browser-epub` ON/OFF、brotli `converted_text` と pool-only 挿絵の presigned 取得、実 wasm 変換を確認。さらに通常 cached・未変換（keep-txt off）・独自 EPUB 順・バーチャル小説（メンバー画像エイリアス）のそれぞれで plan→wasm→EPUB を実行し、Worker 生成 EPUB との全 entry 一致（OPF の `dcterms:modified` のみ正規化）と staged slot の完全クリーンアップを確認。
  - plan 回帰計測: S3 遅延下の 205 話通常ソース plan が 29,546 ms（単独 transfer SELECT 211・lease/参照を含む D1 呼び出し 856）から 6,885 ms（同 3・48）へ短縮し、24 枚の cached 挿絵 plan は 1,378 ms・画像 GET 40 回（旧 probe 構成なら 56 回）・transfer SELECT 5 回で完了することを固定。
