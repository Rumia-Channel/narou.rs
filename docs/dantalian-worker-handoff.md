# Dantalian 側組み込み実装仕様・引き継ぎガイド — narou.rs ブラウザ EPUB 変換対応

本書は、Dantalian リポジトリ（`<dantalian-repo>`）で narou.rs 側（`<narou-rs-repo>`, `develop`）のブラウザ EPUB 変換 API / WASM に対応するための実装仕様・引き継ぎガイドである。以下の仕様に従って、Dantalian の Web 小説 (narou.rs) 直接連携を拡張する。

参照する narou.rs 側実装: `develop` 最新 (`browser-epub-all-sources` 統合後)。
正本仕様: [browser-epub-api.md](browser-epub-api.md)

作業開始前に Dantalian の `AGENTS.md` と既存のテスト規約を確認し、ブランチ・作業ツリー（Dantalian には未追跡の `.wrangler/` がある）を汚さないこと。narou.rs 側のファイルは編集対象外であり、不明点が残る場合は実装前に Lead へ確認する。

## 1. ゴールとスコープ

- 対象: Dantalian の読書画面 `/reader/?narou=<id>` で narou.rs の作品を開く経路。
- 従来: ブラウザが Dantalian `/api/narou/novels/{id}/epub` → 302 → narou.rs `/api/read/v1/novels/{id}/epub` を取得 → Bibi + IndexedDB キャッシュ。
- 変更後: IndexedDB キャッシュミス時、設定が有効ならブラウザが narou.rs の `plan` を取得し、必要なら wasm を取得、S3 から入力を直接取得して AozoraEpub3_Lite wasm で EPUB を生成し、その Blob を従来どおり Bibi に渡して IndexedDB キャッシュへ保存する。変換できなければ **従来の Dantalian 302 → narou.rs Worker EPUB へ自動フォールバック**する。
- キャッシュヒット時は `plan`/wasm/S3 GET を一切行わず、従来どおりキャッシュを読む。
- Dantalian サーバーは `plan` のプロキシ・narou トークン預かり・本文/EPUB の中継を行わない。S3 への書き戻し/ライブラリ取り込みは今回のスコープ外である。
- 対象は **cached `converted_text` lane に限らない**。Worker が `plan` を返す作品はすべて対象である: 未変換/`convert.keep-txt=false`、独自 EPUB 順 (話の並び替え)、バーチャル小説 (メンバー結合・メンバー内画像)、通常作品すべて。cached `converted_text` (`novel.txt`) は任意の高速経路であり、前提ではない。
- `plan` は schema 3。cached lane なら `source` 無しで `role:"text"` 入力、それ以外は `plan.source` に生の TOC・本文セクション・設定・バーチャル小説メンバー情報を入れ、wasm が本文レンダリングから AozoraEpub3_Lite を通して EPUB を生成する。
- ブラウザ/Worker が扱えない入力だけが structured fallback になる: 入力や参照画像が S3 に無い (D1/legacy、transfer backend != s3)、または作品読み取り不整合。`supported:false` の理由が何であれ、従来の Worker EPUB へ自動フォールバックする。

## 2. narou.rs 側の契約 (実装済み・参照: [browser-epub-api.md](browser-epub-api.md))

正本仕様は [browser-epub-api.md](browser-epub-api.md)、関連設計は [browser-epub-conversion-design.md](browser-epub-conversion-design.md) および [dantalian-browser-epub-integration-design.md](dantalian-browser-epub-integration-design.md) である。API 詳細/ABI/フォールバック理由は `browser-epub-api.md` が正である。

### 2.1 API

- `GET|HEAD {connection.api_base}/novels/{id}/browser-epub/plan`
  - `connection.api_base` は既存 `/api/narou/connection` が返す `"{narou.url}/api/read/v1"`。
  - 既存の `external-api.allowed-origins` に Dantalian の exact origin が必要である (既存の Web 小説連携と同じ)。`credentials: "include"`、`cache: "no-store"`、`referrerPolicy: "no-referrer"`。独自ヘッダーは付けない (`read/v1` の preflight は `GET`/`HEAD` と `Range` のみ許可)。
  - 200 JSON: `{schema_version, supported, fallback_reason?, plan?}`。`supported:false` ならフォールバックする。`401`/`403` はログイン UI へ誘導し、フォールバックで隠さない。`/api/v1` と `/api/v2` にも同じパスがあるが Bearer トークン用 (CORS なし) のため、Dantalian ブラウザは必ず既存の `read/v1` 経路を使う。
  - `Cache-Control: no-store`。`plan` の URL はログ・`localStorage`・IndexedDB・Service Worker キャッシュ・通知へ保存/出力しない。

### 2.2 Plan の主な値 (詳細は [browser-epub-api.md](browser-epub-api.md))

- `plan.engine`: `build_id`, `abi_version=2`, `schema_version=3`, `manifest_url`, `loader_url`, `loader_sha256`, `wasm_url`, `wasm_sha256`。
- `plan.novel`: `id`, `revision` (RFC3339 `last_update`), `title`, `author`, `filename`。
- `plan.options`: `title`, `author`, `vertical`, `cover_from_first_image`, `font_always`, `line_height`, `rotate_image`, `image_compress` (サーバー解決済み)。
- `plan.illustration_index`: `IllustrationIndex` を JSON 化したものまたは `null`。
- `plan.stored_illustrations`, `plan.object_prefix`, `plan.max_images`, `plan.inputs`, `plan.url_ttl_seconds` (300)。
- `plan.inputs`: `[{key, role, url, size, stored_size, encoding, crc32, sha256, expires_at}]`。入力の種類は以下のとおり。
  - cached lane: role `"text"` が 1 件 (`converted_text`) + role `"illustration"` 0..512 件。
  - source lane: role `"section"` が本文話数分 (生の本文 YAML) + role `"illustration"` 0..512 件。role `"text"` は無い。
  URL は presigned GET (TTL 300 秒、S3 直)。S3 バケット CORS に Dantalian origin の `GET`/`HEAD` を許可する運用要件がある (narou.rs 側の `allowed-origins` とは別)。S3 からは `credentials: "omit"` で取得し、Cookie を送らない。JS は `stored_size` の生バイトを取得するだけでよい。brotli/deflate のデコード、セクション YAML の parse・TOC 世代照合・サイズ/SHA-256 検証、本文変換、`ConvertedText` の検証は wasm が行う。
- `plan.source` (source lane のみ): `{record, settings, converter_yaml?, toc, sections, virtual_members?}`。Dantalian は中身を解釈・改変・保存せず、`plan` JSON をそのまま wasm `convert_epub` に渡すだけである。`sections` は最終出力順の `{input_key, override_headings, virtual_transform?}`、`virtual_members` は `[{id, aliases, dynamic_aliases?, sitename?, file_title?, use_subdirectory?, illustration_index?}]`。メンバー順の schema 3 `plan` は `dynamic_aliases=true` とメンバー識別子・挿絵索引を返し、wasm が本文を取得しながら `image_key` と同じ規則で初出順にエイリアスを割り当てる。独自 EPUB 順など discovery が必要な経路では従来どおり `aliases` を返す。
- `plan.illustration_sources` (バーチャル小説): 挿絵参照/エイリアス → メンバーの元論理キー。wasm が画像入力の解決に使う。通常作品および schema 3 の `dynamic_aliases` 経路では空/省略される (`dynamic_aliases` 経路では wasm 内で割り当て時に構築する)。
- `stored_illustrations` は初期一覧である。wasm がステージング/描画後の参照を probe して S3 プールだけの画像等を追加する。source lane では `plan` 側が生本文参照を先回りして入力に含めるため、S3 にある参照画像は probe で見つかる。

### 2.3 Engine artifact

- 現時点の artifact manifest `build_id`: `218b4a43d864195884b2aa25d92ec4e5a7ec0124a3119de238540641bc3aa636` (schema 3 / abi 2)。artifact のサイズは `manifest.json` を参照（本文レンダラーを wasm に含むため schema 1 の約 6.6MB から増加）。
- narou.rs Worker が `/assets/epub-wasm/epub_wasm.js`, `epub_wasm_bg.wasm`, `manifest.json`, `LICENSE.md`, `SOURCE.txt` を配信する。`Access-Control-Allow-Origin: *` (公開 GPL artifact)。`?v=<build_id>` で immutable、`manifest` は `no-cache`。
- **推奨する Dantalian 側の持ち方**:
  - Dantalian のビルドに `wasm-bindgen` が生成したローダー JS (`epub_wasm.js`) を同梱する (例: ビルド時に `<narou-rs-repo>/target/epub-artifacts/epub_wasm.js` を `static/wasm/` へコピーし、GPL notice/`LICENSE.md`/`SOURCE.txt` も同梱)。Dantalian の厳しい CSP (`script-src 'self'`) を変えずに同一 origin の ES module として Worker から import できる。ローダーの版は `plan.engine.abi_version`/`schema_version` と計画の ABI に合わせる。`plan.engine.loader_sha256` とローカルローダーの sha256 が違う場合はフォールバックする (または明示的にローダー更新)。
  - wasm バイナリは `plan.engine.wasm_url` から `fetch` (`credentials: "omit"`) し、`plan.engine.wasm_sha256` と照合してから `init({module_or_path: wasmBytes})` する。wasm は Dantalian の IndexedDB/Cache Storage に `build_id` キーでキャッシュし、手元に無い/古い `build_id` のときだけ narou.rs から取得する (「手元に無ければ取得」)。ローダー/wasm とも `build_id` 変更時に更新する。
  - Dantalian の CSP は既存の `connect-src 'self' https: ...` と `wasm-unsafe-eval` / `worker-src 'self' blob:` で足りる見込みである。Worker script 自身や module import に CSP が適用されるか実機で確認し、CSP を安易に広げない。外部 origin のローダーを直接 import する案は `script-src` の追加が必要になるため推奨しない。
- GPL: `AozoraEpub3_Lite` は GPL-3.0-only。Dantalian がローダー/成果物を同梱・配布する場合は `LICENSE.md` と対応ソース URL を配布物/UI に明示する (narou.rs の `SOURCE.txt` を参照)。既存の第三者ライセンス一覧への追加と設定画面の説明も行う。

## 3. WASM ABI (Worker 内 JS からの呼び方)

[browser-epub-api.md](browser-epub-api.md) §5 が正である。要点は以下のとおり。

- ローカルローダー import 例 (module worker):
  ```js
  import init, { codec_info, convert_epub } from "/wasm/epub_wasm.js?v=...";
  await init({ module_or_path: wasmBytes });
  const info = JSON.parse(codec_info());
  ```
- `convert_epub(planJson, readInput, stagedRead, stagedWrite, stagedDelete, writeOutput, progress)` は `Promise<string>` を返し、JSON `{bytes_written, images}`。
- コールバック:
  - `readInput(key, offset, length) -> Promise<Uint8Array>`: `plan.inputs` の `key` ごとに `input.url` を一度 `fetch(credentials:"omit", cache:"no-store", referrerPolicy:"no-referrer")` して `ArrayBuffer`/`Blob` を保持する。`stored_size` と実バイト長を照合 (違えば reject)。`offset..offset+length` (<=65536) の `Uint8Array` を返す。入力 `Blob` は変換終了まで保持する。
  - `stagedRead(key, offset, length) -> Promise<Uint8Array>` (<=65536)
  - `stagedWrite(key, chunk: Uint8Array) -> Promise<void>` (末尾へ追記)
  - `stagedDelete(key) -> Promise<void>` (無ければ no-op、reject しない)
  - `writeOutput(chunk: Uint8Array) -> Promise<void>` (<=65536): 背圧のため Promise を await する。メインへ transferable で送って ack を待つ、または File System Access の `writable.write` を await する。全 EPUB を wasm/JS の単一配列へ溜め込まない。
  - `progress(phase, done, total)` 同期。`phase` は `scan`/`stage`/`writing`/`done`。
- `staged` は Worker 内の `Map<key, Uint8Array[]>` でよい。wasm が終了時に全 `staged` を delete する (smoke で確認済み)。入力を `staged` にしないこと。
- 入力 URL の 403 (TTL 切れ) や変換失敗時: `plan` を再取得して同じ `revision` なら再試行し、違えばフォールバックする (無限リトライしない)。キャンセル時は Worker を terminate し `fetch` を abort する。自動フォールバックしない。

## 4. Dantalian 側で必要な変更

### 4.1 設定

- 新規グローバル設定 `narou.browser_epub` (`true`/`false`、既定 `false`) を追加する。
- narou.rs 側にも Web UI の Global タブ / `GET`・`POST /api/global_setting` で変更できるグローバル設定 `convert.browser-epub` (boolean、既定 `true`) があり、OFF にすると `plan` が `supported:false` / `fallback_reason:"browser_epub_disabled"` を返す。Dantalian の設定と narou.rs の設定の両方が有効なときだけブラウザ変換を使い、どちらかが OFF なら従来の 302 EPUB にフォールバックする (エラー画面にしない)。
- 変更箇所: `src/narou.rs` (`Config`/`Connection` に `browser_epub` を追加。`Connection` JSON に `browser_epub: bool` を返す)、`src/api/settings.rs` と `worker/src/settings_api.rs` (allowlist と `"true"`/`"false"` 検証)、`static/js/narou-manage.js` (チェックボックス、narou.rs 側 `plan`/S3 CORS 要件、GPL notice、失敗時は従来 EPUB へフォールバックする説明。`keep-txt` は要件外)。
- DB マイグレーション不要。既存の `/api/narou/connection` と `/api/narou/novels/{id}/epub` 302 は維持する (既存利用者を壊さない)。

### 4.2 新規ブラウザモジュール

- 例: `static/js/narou-epub-conversion.js` (メインスレッドのオーケストレータ) と `static/js/narou-epub-conversion-worker.js` (Dedicated Worker)。
- メインは設定・キャッシュミス・オンラインを確認し、`narouClient` と同じ `connection.api_base` へ `plan` を `fetch` する。`plan.supported && plan.schema_version===3` を確認し、`novel.id`/`revision` が現在 loaded novel と一致することを確認する。`keep-txt` や `novel.txt` の有無、独自順、バーチャル小説かどうかで門前払いしない (それらは `plan` 側/`plan.source` が扱う)。`plan` JSON は加工せず Worker に渡す。Worker は `plan.source` があれば生 TOC/セクションから本文をレンダリングし、無ければ従来の `converted_text` 入力を使う (wasm が自動判別)。
- Worker へ `plan`/engine/ローカルローダー URL を渡して起動し、必要なら wasm を narou.rs から取得し sha256 検証・キャッシュする。
- 進捗・キャンセル・エラー分類・フォールバックを管理する。
- `plan`/input URL をログ・通知・エラー文面へ出さない。

### 4.3 `epub-cache-reader.js` への組み込み

現状 (実装時は必ず実ファイルを読んで確認する):
- `static/js/epub-cache-reader.js` の `describe()` が `narouClients.loadNovel(id)` で `novel`/`connection` を取得し `descriptor` を作る。`download(descriptor)` が `fetch(descriptor.url, {credentials: descriptor.credentials,...})` で従来 EPUB を取得し、`consume()` が cache を引き、miss なら `download` → `parse(blob)` → `descriptor.unchanged()` → `window.epubCache.put` を行う。
- `static/js/epub-cache-bibi.js` は `Blob` を `consume` の `parse` に渡す既存契約のため、`Blob` を返す限り変更不要。

実装要件:
- `descriptor` に `connection` / `novelId` / `browserEpub` (`connection.browser_epub`) を持たせる。narou.rs がオフライン/旧版 narou.rs のときは変換を試みない。
- cache miss の `download` で、条件を満たせばまず browser 変換 `Blob` を試す:
  1. 設定 off / offline / 条件不足 → `null` を返し従来 `fetch` へ。
  2. `plan` 取得 (`credentials: "include"`, `no-store`, `no-referrer`)。
  3. `supported:false` / engine 不一致 / CORS / artifact 取得失敗 / 変換失敗 / parse 失敗 → 1 回だけ従来 `fetch` へフォールバック (同じ cache operation 内)。ユーザーが見る警告は短く、設定確認に役立つ内容にする。
  4. `401`/`403` → フォールバックで隠さず既存のエラー/ログイン導線へ。
  5. ユーザーキャンセル/ページ離脱 → worker terminate・`fetch` abort。自動フォールバックしない。
  6. 出力 `Blob` を返し、既存の `parse(blob)` → `unchanged()` → `epubCache.put` に流す。変換成功かつ revision 一致のときだけキャッシュし、失敗/破損をキャッシュしない。
- 既存の cache hit / offline 警告 / LRU / 容量制限 / locks の挙動を変えない。
- 進捗/キャンセル UI は `epub-cache-reader.js` または読書ページの控えめな表示に追加する (既存 `state.warning` / Bibi 通知と衝突させない)。自動フォールバックは静かに行い、ログ/通知を過剰にしない。
- 既存のナビゲーション/読書位置 (`contentHash` 等) を変えない。`revision` 確認は `plan.novel.revision` と最後の `loadNovel` の `last_update` を併用し、既存 `unchanged()` も終了後に確認する。

### 4.4 アセット / ビルド / テスト

- Dantalian の Worker は `worker/build_assets.mjs`、Native は `build.rs` の静的資産一覧、Service Worker は `static/sw.js` の `SHELL_LAZY_ASSETS` 等に新規 JS/ローダーを登録する。asset version / `sw_offline_unit` の期待リストがあれば更新する。
- ローダー同梱のビルド手順を追加する (`scripts/` にコピー/検証スクリプト)。GPL notice とソース URL を `README`/docs/ライセンス表示へ反映する。
- テスト:
  - Node unit mock: `plan` 取得 (パス/credentials/no-store/no-referrer/prefix URL)、`supported:false`、`401`/`403`、CORS/ネットワーク失敗、offline、設定 off、cache hit で変換しない、成功で `Blob` が parse/cache へ、更新検出でキャッシュしない、キャンセルでフォールバックしない、S3 URL が例外/ログに漏れない。
  - 設定の Native/Worker 検証と connection 応答。
  - SW/asset manifest テスト。
  - 実ブラウザ E2E (可能なら): narou.rs dev fixture + Dantalian で `plan` → wasm 取得/キャッシュ → S3 直 GET → Bibi 表示、再読込で cache hit。通常 (cached・未変換/`keep-txt` off)・独自 EPUB 順・バーチャル小説 (メンバー画像あり) の全経路で Worker 生成 EPUB と entry 内容一致。CORS 未設定/旧 narou/破損/非 S3 入力でフォールバック、ログイン切れ導線。
  - 変換出力は narou.rs の Worker 生成 EPUB と entry 内容一致 (OPF の `dcterms:modified` 時刻のみ差あり) を確認する。
- ドキュメント: Dantalian の `README`, `docs/EXTERNAL_APIS.md`, `docs/BIBI_INTEGRATION.md`, `docs/DEPLOYMENT_CHECKLIST.md` (S3 CORS に Dantalian origin、GPL notice、CORS) を更新する。`convert.keep-txt` はブラウザ変換の必須条件ではない。

## 5. フォールバック一覧 (必須)

| 状況 | 動作 |
|---|---|
| Dantalian 設定 off / narou 側 `supported:false` (`browser_epub_disabled`, `sections_not_s3`, `illustrations_not_s3`, `section_missing`, `section_changed`, `toc_missing`, `engine_unavailable`, `illustration_limit` 等) | 従来 302 EPUB |
| cache hit | 変換せず既存キャッシュ |
| offline cache miss | 変換しない (既存 offline 挙動) |
| `plan`/network/CORS/S3 artifact 失敗 | 従来 EPUB へ 1 回フォールバック |
| `plan` `401`/`403` | 既存ログイン案内 (`401`/`403` を隠さない) |
| wasm `build_id`/schema/loader hash 不一致 | エンジン再取得を試すか従来 EPUB |
| 変換 error / EPUB parse error | 従来 EPUB へ 1 回フォールバック、キャッシュしない |
| ユーザーキャンセル | abort/terminate、フォールバックしない |
| 変換中に novel 更新 | キャッシュしない。再 `plan` 1 回またはフォールバック |

## 6. やらないこと

- narou.rs ファイルの変更、Dantalian サーバーでの `plan` 中継/本文保存/トークン保存。
- presigned PUT、Dantalian ライブラリへの自動取り込み (必要なら別フェーズ)。
- 既存の Dantalian 302 ルート / 既存キャッシュ契約の破壊。
- 無関係な未追跡ファイル (`.wrangler/`) の commit。

完了時は、変更ファイル・テスト結果・未確認事項・必要な運用手順 (narou.rs 側の `allowed-origins`、S3 CORS、GPL notice。`convert.keep-txt` は必須条件ではない) を報告事項としてまとめる。
