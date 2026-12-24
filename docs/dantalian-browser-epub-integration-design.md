# Dantalian を narou.rs のブラウザ EPUB 変換に対応させるための設計検討

日付: 2026-12-22 / 状態: **設計検討**。narou.rs 側は実装済み ([browser-epub-api.md](browser-epub-api.md))、Dantalian 側は未改造。Dantalian 実装用の引き継ぎガイドは [dantalian-worker-handoff.md](dantalian-worker-handoff.md) を参照（実装は `plan` に signed URL を含める単一 API であり、`inputs` ページ API は廃止済み）。

対象は Dantalian の **Web 小説 (narou.rs) 連携**である。利用者が Dantalian の読書画面から narou.rs の作品を開いたとき、従来の narou.rs Worker EPUB 応答ではなく、ブラウザ内の AozoraEpub3_Lite で EPUB を作って読む経路を追加する。Dantalian に取り込んだ一般の EPUB / PDF / 音声を変換する機能ではない。

## 0. 結論

Dantalian 側の改造だけで完結はしない。**narou.rs 側にブラウザ変換用の read-API 契約 (`plan` / CORS / wasm artifact) を追加すること**が前提であり、その上に Dantalian 側で次を実装する。

1. narou.rs 連携の管理者設定と capability 判定 (両方 `true` のときだけ使う)
2. narou.rs read API から変換計画・短期 presigned GET URL を取得するクライアント
3. Dedicated Worker 上で canonical な `epub_wasm` を実行し、入力を S3 から直接取得、EPUB をローカル `Blob` へストリーミングする変換モジュール
4. 既存の読書起動 `/reader/?narou=<id>` → Bibi の EPUB 取得経路への組み込み。キャッシュミス時だけブラウザ変換し、既存 IndexedDB キャッシュへ保存する。Worker EPUB への自動フォールバック、キャンセル、更新検出を維持する
5. 新しい静的アセット・wasm のビルド/キャッシュ/SW/ライセンス通知と回帰テスト

- **想定フロー**: (1) 作品を開く → IndexedDB キャッシュヒットなら変換せず Bibi 表示。(2) キャッシュミス → Dantalian のブラウザが narou.rs read API へ `plan` 要求。(3) 手元に必要な `engine_build_id` の wasm が無ければ narou.rs から取得・検証・保存。(4) `plan` に従い入力 (変換済みテキスト/挿絵、または生セクション/挿絵) の presigned URL を使い、ブラウザが S3 から直接取得。(5) wasm で EPUB をローカル生成し、Bibi へ渡して IndexedDB にキャッシュする。失敗時は従来の Dantalian `302` → narou.rs Worker EPUB にフォールバックする。

Dantalian のサーバー (Native / Worker) は引き続き narou.rs の書誌・本文・EPUB・アクセストークンを保存せず、本文を中継しない。既存の `GET /api/narou/novels/{id}/epub` → narou.rs `/api/read/v1/.../epub` への `302` はフォールバックとしてそのまま残す。

## 1. 現在の Dantalian の narou.rs 連携 (変更の起点)

- サーバー: `src/narou.rs` / `worker/src/narou_api.rs` が設定 `narou.url`, `narou.tags`, `narou.use_favorites` を返す `GET /api/narou/connection` と、EPUB を narou.rs read API へ `302` する `GET /api/narou/novels/{id}/epub` だけを持つ。
- ブラウザ: `static/js/narou-client.js` が `connection.api_base` (`{url}/api/read/v1`) へ `credentials: "include"` で直接読み、`static/js/narou-catalogue.js` が一覧へ統合する。
- 読書: `static/js/reader-launch.js` が `/reader/?narou=<id>` から Bibi 用 URL を組み立てる。`static/js/epub-cache-reader.js` が narou.rs の `last_update` を版として IndexedDB キャッシュ (`static/js/epub-cache.js`) を引き、キャッシュミス時は `/api/narou/novels/{id}/epub` を `fetch` (`302` 先 `/api/read/v1/novels/{id}/epub`) して Bibi に渡す。`static/js/epub-cache-bibi.js` が Bibi の EPUB 読み込みをこの `consume` に差し替える。
- Dantalian は既にブラウザ WASM の実績がある: `scripts/build_audio_preprocessor.mjs`, `static/wasm/audio_preprocessor_bg.wasm`, `static/js/audio-preprocessor.js`。Worker の `worker/build_assets.mjs` と `static/sw.js` が資産をキャッシュする。

## 2. 前提: narou.rs 側に必要な契約

> ※ 現行仕様の注記: 本節は初期設計検討時の記述である。現行の narou.rs 実装では **`inputs` ページ API (§2.2) は廃止**され、単一の `GET .../browser-epub/plan` 応答内に presigned GET URL が直接含まれる。また cached `converted_text` に限らず、未変換／`convert.keep-txt=false`・独自 EPUB 順・バーチャル小説を含む**全ソースレーンが実装済み**（schema 3）である。最新契約は [browser-epub-api.md](browser-epub-api.md) を正とすること。

Dantalian が呼べるよう、narou.rs 側は UI 専用 API ではなく **read API の credentialed CORS 境界内**に次の読み取り専用 API を追加する必要がある。Dantalian の既存 `external-api.allowed-origins` に Dantalian origin が入っていること、`/api/read/v1` と同じ既存ユーザー認証/CORS を使うことが前提である。

### 2.1 変換計画 API (GET, no-store)

`GET {api_base}/novels/{id}/browser-epub/plan`

- narou.rs が現在の小説スナップショットから `plan` を作る。
- 既存の EPUB 入力確定処理と同等の正規化済み設定・オプション、変換元 `converted_text` の blob/サイズ/SHA-256、挿絵一覧/役割、独自順やバーチャル小説等の制約、出力上限、互換な `epub_wasm` の `build_id` (または supported build IDs) を含む version 付き JSON。**初期案では入力バイトや署名 URL を含めない構成としていた**（現行実装では presigned GET URL も `plan.inputs` に含まれる）。
- 対象外なら明示的なフォールバック理由 (未変換テキスト、独自順、バーチャル小説、D1 本文、S3 利用不可、CORS 設定未了、narou 側機能 off など) を返す（※ 現行の schema 3 では未変換・独自順・バーチャル小説も対象）。
- 応答は `Cache-Control: no-store`、認証は `401`/`403`、未対応/条件外は Dantalian が通常の Worker EPUB 取得へ戻れる分類にする。
- 認可は既存の小説閲覧権限に従う。ブラウザに Dantalian 用の新トークンを配らない。

### 2.2 入力 presigned GET URL 発行 API（※ 旧案・廃止済み）

`GET {api_base}/novels/{id}/browser-epub/inputs?...` (`plan` の job/id と `cursor`)

※ 現行実装ではこの別 API は存在せず、以下の制約・TTL（現行 300 秒）を含め `GET .../plan` 応答の `plan.inputs` に統合されている。

- `plan` を確定したスナップショットの入力 ID だけを、1 ページ最大 64 件程度 `{id, url, size, sha256, expires_at}` で返す。
- URL は既存 S3 presign GET、TTL 60 秒程度 (最大 120 秒)。必要になったページだけ取得し、期限切れは再取得させる。1 オブジェクト 1 GET。
- 署名対象はその `plan` の入力だけ。`plan` 外キーは署名しない。削除・差替えでスナップショットが変わっていたら再作成を促す。
- 既存の `/api/read/v1` と同じく `Access-Control-Allow-Origin` は Dantalian の exact origin、credentials 許可、ワイルドカードなし。
- **S3 バケット側の CORS にも Dantalian origin を追加**する (narou.rs の origin だけではブラウザから直取得できない)。`GET`/`HEAD`、必要なヘッダのみ、`Content-Length`/`Content-Range`/`ETag` 程度を expose。presigned PUT は Phase 1 では不要。
- URL をログ・計測・Referer に載せない。

### 2.3 変換エンジン成果物の契約 (案)

- narou.rs はブラウザ用 `epub_wasm` (`AozoraEpub3_Lite` を含む GPL-3.0-only の別成果物) と、`plan` が要求する `engine_build_id` / schema version を公開する。Worker と変換ロジックを二重実装しない。
- **取得方式 (2026-12-22 更新・ユーザー希望を反映)**: ブラウザはまず Dantalian の origin にキャッシュしたエンジン (versioned wasm とローダー) を確認し、無い/古い場合だけ narou.rs の versioned artifact URL から取得する。narou.rs は artifact 配信用に Dantalian の exact origin へ CORS を許可し、Dantalian 側は取得物の SHA-256 と `engine_build_id` を検証して Cache Storage / IndexedDB に保存する。以降の変換は手元の wasm を使い、narou.rs から再取得しない (新しい `build_id` のときだけ更新)。
- 実装上の注意: wasm バイナリだけでなく `wasm-bindgen` の glue JS と埋め込みデータが必要になる。CSP の `script-src 'self'` を維持するなら、Dantalian は薄いローダー/glue を同一 origin に置き、wasm バイナリだけを narou.rs から `fetch` して instantiate する構成が扱いやすい。glue も narou.rs から cross-origin で読む場合は Dantalian の CSP に narou.rs の exact origin を追加する必要がある。
- **代替方式**: Dantalian の `static/wasm/` に固定 build をビルド同梱する。CORS/取得失敗の経路が減るが、narou.rs の更新に追従するビルド工程が必要。どちらの方式でも `plan` の `engine_build_id` と schema version の照合は必須である。

### 2.4 変換出力の保存は Phase 1 では不要

読み取り専用の GET URL だけでブラウザ内変換・ローカル閲覧が成立する。Dantalian サーバーへ書き戻す必要はない。保存まで行く場合は §7 の追加機能とする。

## 3. Dantalian 側のサーバー / 設定変更

### 3.1 設定キー

- 新規 `narou.browser_epub`: `true` / `false`、既定 `false`。
- narou.rs 側の有効化設定と **両方 `true`** のときだけ使う。Dantalian 側を管理者が off に戻せば即フォールバックする。
- 変更箇所 (両ランタイムで同じ意味):
  - `src/narou.rs`: `Config` に追加、`Connection` JSON に `browser_epub: bool` を追加 (機密情報ではない)。
  - `src/api/settings.rs`, `worker/src/settings_api.rs`: キーの許可リストと `true`/`false` 検証。DB マイグレーションは不要 (既存 `settings` 行)。
  - `static/js/narou-manage.js`: 設定画面にチェックボックスと説明 (ブラウザ内変換、narou.rs 側の有効化、S3 CORS 要件、`AozoraEpub3_Lite` の GPL/ソース案内、未対応時は従来経路へフォールバックする旨)。
  - `src/narou.rs` / `worker/src/narou_api.rs`: 既存の `/api/narou/connection` 応答と `/api/narou/novels/{id}/epub` `302` は維持。
- 設定を変更したら `/api/narou/connection` 応答でブラウザ側へ反映。認証・CORS は既存 narou read 経路と同じなので、新たなサーバー側 read/write 経路やリバースプロキシは不要。

### 3.2 サーバーがやらないこと

- `plan`/`inputs` のプロキシ・narou トークンの預かり・EPUB/入力バイトの中継。
- IndexedDB キャッシュのサーバー保存 (従来どおり端末内のみ)。
- 変換結果の自動アップロード (Phase 1)。

## 4. Dantalian 側のブラウザ構成 (新規実装の中心)

### 4.1 新規モジュール (責務分離)

- **`static/js/narou-epub-conversion.js`** (メインスレッド):
  - 設定・capability・キャッシュミスを確認し、worker を起動する。
  - narou read API から `plan`（初期案では必要ページの入力 URL も）を取得 (`credentials: "include"`, `cache: "no-store"`, `referrerPolicy: "no-referrer"`)。
  - Dedicated Worker へ `plan`、入力ページ取得結果、出力チャンク、進捗を `MessageChannel` / transferable で橋渡し。
  - キャンセル (`AbortController` / worker `terminate`)、タイムアウト、エラー分類、Worker へのフォールバックを管理。
- **`static/js/epub-conversion-worker.js`** (Dedicated Worker):
  - Dantalian origin にキャッシュ済みの versioned ローダー/wasm を確認し、無い・`plan` の `engine_build_id` と不一致なら narou.rs の artifact URL から取得・SHA-256/`build_id` 検証・保存してからロード。schema を照合。
  - WASM から要求された入力 ID ごとに、main から渡された presigned URL を `fetch` (`credentials: "omit"`, `cache: "no-store"`, `referrerPolicy: "no-referrer"`) で直接 S3 から取得。必要な image だけ遅延取得し、`plan` のサイズ/SHA-256 を検証。
  - `narou_rs::epub_lite` 相当の変換 Rust コードを実行 (Worker と同じ canonical エンジン)。入力/出力は 64 KiB チャンク、背圧付き。
  - 出力 EPUB チャンクを main へ転送。メモリに EPUB 全体を二重保持しない。
  - main のキャンセルで `fetch` を abort、worker を terminate。
- 既存 **`static/js/epub-cache-reader.js`**:
  - `describe()` の narou descriptor に `connection` / `novelId` / `browser_epub: connection.browser_epub` を持たせる。
  - cache miss 時の `download(descriptor)` で、条件を満たせばまず `convertNarouEpub(...)` を呼ぶ。成功した `Blob` を既存の `parse(blob)` と `epubCache.put(...)` にそのまま流す。失敗・非対応なら従来の `fetch(descriptor.url)` (`302` → Worker EPUB) にフォールバックする。
  - cache hit と offline の既存動作は不変 (cache hit なら `plan` も変換もせずキャッシュを読むだけ。オフラインで cache miss なら変換せず従来のオフライン挙動/エラー)。
  - `unchanged()` の版比較に加え、`plan` の snapshot digest が変換前後で一致することを確認してからキャッシュする。変換中に更新されたら破棄 (または一度だけ再 `plan`) し、古い成果物を新 revision として保存しない。
- 既存 **`static/js/epub-cache-bibi.js`**: `Blob` が `consume` から返る限り変更不要。将来、streaming のまま Bibi の `loadZippedBookData` に渡す最適化をするときだけ adapter を拡張。
- **進捗・キャンセル UI**: `epub-cache-reader.js` / 読書ページに「ブラウザでEPUBを変換中…」、取得済み入力数・画像処理段階・保存中等の控えめな表示とキャンセル。既存の `state.warning` / Bibi 通知と衝突させない。フォールバック時は既存の Worker EPUB ダウンロードへ静かに切り替え、CORS/未対応等は設定確認を促す短い通知とする。認証 `401`/`403` は既存ログイン案内 (`narouClient.openUrl`) を使い、フォールバックで隠さない。

### 4.2 cached EPUB との関係

- 変換結果は既存 `static/js/epub-cache.js` の IndexedDB キャッシュに通常 EPUB と同じ key (`narou:<id>@<source>`)、revision で保存する。2 回目以降・オフライン時は変換も S3 GET もせずキャッシュヒット。
- 既存の容量上限・LRU・`epub-cache-manage`・端末キャッシュ警告はそのまま効く。変換中は input bytes と `Blob` 断片の同時保持数を制限する。
- 変換出力の再現性は `engine_build_id` / `plan_schema_version` に紐付ける。narou.rs 更新で変換エンジンや設定が変わった場合、`plan` の version/hash をキャッシュ revision に加えるか、既存 `last_update` と併記して無効化する設計を検討する (既存 server EPUB キャッシュは `last_update` 基準なので、まず同じ挙動に合わせ、設定変更追従は別途改善)。

## 5. フォールバック / エラー分類

| 状況 | 挙動 |
|---|---|
| 変換設定 off (Dantalian または narou)、旧 narou (`404`) | 従来の Dantalian `302` → Worker EPUB |
| `plan` の `fallback_reason` (未変換・独自順・バーチャル小説・D1 等) | 同上 |
| wasm `build_id`/schema 不一致、Worker/WASM 非対応 | 同上 (必要なら変換無効を memory にキャッシュ) |
| S3 CORS 失敗、presigned URL 取得失敗、入力欠落 | 従来の Worker EPUB へフォールバック。設定不全なら通知 |
| 変換エラー、EPUB パース失敗、出力検証失敗 | 一度だけ Worker EPUB へフォールバック |
| `plan` `401`/`403` (narou 未ログイン) | フォールバックで隠さず既存のログイン案内 |
| ユーザーキャンセル / ページ離脱 | abort。自動フォールバックしない |
| 変換中に作品更新 | 出力を破棄。再 `plan` 1 回またはフォールバック |
| オフライン | cache hit は既存の警告付き表示、miss は変換しない |
| cache hit | 変換せず既存どおり (成功済みキャッシュを検証) |

フォールバックはキャッシュ汚染を避けるため、**parse 成功・revision 一致を確認してから**保存する。サーバー応答が `200` でない/login HTML の場合は従来のエラー処理に委ねる。

## 6. セキュリティ・ライセンス・CSP

- Dantalian は narou の Cookie を S3 URL へ送らない (`credentials: "omit"`)。narou API へだけ既存 read API 用の `credentials: "include"` を使う。
- Presigned URL は JS メモリ内のみ。`localStorage`/IndexedDB/Service Worker/ログ/通知/analytics に保存しない。worker のエラー文にも URL を入れない。
- `plan`（初期案の `inputs` 含む）の URL は既存 `connection.api_base` からの固定パスだけ。クライアントから任意 URL をエンジンに渡す API は作らない。
- EPUB は既存 Bibi の DOMPurify / `allow-scripts-in-content: false` 経路で開く。変換出力でもサニタイザを迂回しない。
- CSP: Dantalian は元々 `connect-src 'self' https: ...`, `wasm-unsafe-eval`, `worker-src 'self' blob:` を許可済み。canonical wasm を同一 origin 配信するなら新規の緩和は不要な見込み (Worker の CSS/HTML 側含めテスト)。CORS は narou API と S3 の二者で、`*` を追加しない。
- **`AozoraEpub3_Lite` は GPL-3.0-only**。Dantalian が wasm を同梱・配布する場合、別成果物としてライセンス本文・対応ソース入手先・ビルド版を `/licenses` や設定/変換 UI に明記し、Dantalian 本体 (BSD-2-Clause) や audio preprocessor と混ぜない。narou.rs から取得する方式でも、UI に同等の notice とソース案内を置く。配布物とライセンス表テストを追加。

## 7. 追加機能 (Phase 2 以降・必要なら)

1. **ローカルファイルとして保存**: Dantalian の読書画面/一覧から「ブラウザで変換して EPUB をダウンロード」ボタン。変換 `Blob` をそのまま保存するだけでサーバー変更なし (Blob URL / File System Access)。
2. **Dantalian のライブラリへ取り込む**: 明示操作で、変換 `Blob` を Dantalian の既存 presigned multipart 直送 (`static/js/upload.js`, `worker/src/book_epub_api.rs`) に載せ、書籍ファイルとして登録する。対象書籍レコード・重複ファイル・既存の book 新規作成/編集フローとの統合、出所 (narou.rs) 記録、明示同意が必要。narou.rs サーバーへのアップロードではない。Dantalian の「narou の書誌・EPUB をサーバーに保存しない」原則を変える場合は、利用者ごとの明示的 import として別設計にする。
3. **本文未変換・独自順・バーチャル小説**: narou.rs Phase 2a のテキスト変換まで wasm に入った後に対象拡大（※ schema 3 で実装済み）。Dantalian 側は `plan` の対応フラグに追従するだけで基本構成は変わらない。
4. **性能改善**: 画像入力の並列取得数、S3 からの入力バイト再利用、ブラウザキャッシュ/OPFS の一時出力、長編での進捗・再開。まず計測してから判断する。

## 8. 実装ファイル一覧 (Dantalian 側の目安)

| ファイル | 変更 |
|---|---|
| `src/narou.rs`, `src/api/settings.rs`, `worker/src/settings_api.rs` | `narou.browser_epub` 設定、`Connection` 拡張 |
| `static/js/narou-manage.js` | 設定 UI・注意書き |
| `static/js/narou-client.js` または新規 `static/js/narou-epub-conversion.js` | read API の `plan` 取得、エラー分類 |
| 新規 `static/js/epub-conversion-worker.js` | Dedicated Worker、wasm 実行、S3 直 `fetch`、ストリーム |
| 新規 `static/wasm/epub_wasm.js` + `_bg.wasm` (またはビルド取得スクリプト) | canonical 変換エンジン成果物 |
| 新規 `scripts/build_epub_converter.mjs` / `worker/build_assets.mjs` | artifact 取得・固定・同梱ビルド |
| `static/js/epub-cache-reader.js` | cache miss の変換経路、進捗、cancel、fallback、revision 確認 |
| `static/js/epub-cache-bibi.js` | 基本不要 (`Blob` `consume` の契約維持) |
| `static/js/reader-launch.js` / `static/js/pages/reader.js` | descriptor に接続情報を渡す、進捗/通知 UI (必要に応じて) |
| `static/sw.js` | 新規 JS を `SHELL_LAZY_ASSETS` に、wasm は versioned runtime cache |
| `build.rs` | 新規 JS/wasm を資産ハッシュ・Native 埋め込み一覧へ |
| `worker/build_assets.mjs` | artifact ビルド/コピーと `_headers` 確認 |
| `README.md`, `docs/EXTERNAL_APIS.md`, `docs/BIBI_INTEGRATION.md`, `docs/DEPLOYMENT_CHECKLIST.md`, `about.toml` / license notice | 設計・設定・GPL/CORS 手順 |
| `package.json`, `worker/tests/*_unit.mjs`, E2E | 下記テスト |

## 9. 検証計画

### Dantalian Node/Worker テスト

- narou client の新規 `plan` URL 組み立て (パス接頭辞あり接続先を含む)、`credentials`/`no-store`/`no-referrer`、`401`/`403` と fallback 分類。
- 設定 `narou.browser_epub` の Native/Worker 保存・検証・connection 応答。
- `epub-cache-reader` の判定: cache hit→変換しない、offline miss→変換しない、`plan` fallback→既存 `fetch`、CORS/変換失敗→既存 `fetch` 1 回、キャンセル→自動 `fetch` しない、更新検出→キャッシュしない、変換成功→既存 `cache.put`。
- `sw_offline_unit` / asset version / `build.rs` の新規資産一覧・GPL notice。
- mock 入力/URL での expired URL 再取得、`plan` 外キー拒否、worker `terminate`。

### 実ブラウザ E2E (narou.rs dev fixture + Dantalian dev)

- 許可 Origin、narou side browser conversion on、S3 CORS 設定ありで Dantalian `/reader/?narou=<id>` → Bibi 表示完了。Network で `plan` → S3 直 GET を確認し、**Worker EPUB (`/epub`) が呼ばれない**。
- 再読込で cache hit (`plan`/S3 なし)、作品更新で cache invalidate、オフラインではキャッシュ警告付き表示。
- narou 側 off / 旧 narou / `plan` fallback / S3 CORS 未設定 / 変換破損 / wasm 読み込み失敗 → 従来 Worker EPUB フォールバック。
- 未ログイン → ログイン導線。キャンセル/離脱で worker 停止・`fetch` abort。
- 実測: 変換時間、ブラウザ wasm peak memory、S3 GET 数、Dantalian Worker/Native の CPU (変換なし) と出力 EPUB の同一性 (Worker 生成との比較)。

## 10. 先に決めたいこと

1. Dantalian の reader 内キャッシュ用変換だけでよいか、変換結果の Dantalian ライブラリ取り込み (Phase 2 §7.2) まで必要か。
2. Dantalian の新規設定既定値 (提案: `false`、narou 側と両方 on)。
3. canonical wasm を Dantalian に同梱するか、narou.rs から配信するか (提案: 固定 build を同梱し、GPL notice と `plan` `build_id` を検証)。
4. narou.rs 側の browser conversion read API 実装ブランチと同時進行のスケジュール。
