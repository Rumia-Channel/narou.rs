# ブラウザ側 AozoraEpub3_Lite 変換 設計案 (opt-in S3 直接取得)

日付: 2026-12-22 / 状態: **narou.rs 側実装済み (全ソースレーン・schema 3)** (現行契約は [browser-epub-api.md](browser-epub-api.md) と [dantalian-worker-handoff.md](dantalian-worker-handoff.md) が正。以下の設計記述は経緯で、現行実装は cached converted_text だけでなく未変換/keep-txt off・独自 EPUB 順・バーチャル小説もブラウザ wasm で本文レンダリングする。単一 GET plan に入力 presigned URL を含め、/api/v1・/api/v2・/api/read/v1 に公開。Dantalian 側 UI 組み込みは同引き継ぎガイドに従い別途)

## 1. 結論

実現可能。narou.rs 側には全ソースレーン実装済み。

- 対象はブラウザ連携用の plan API (`/api/v1`・`/api/v2`・`/api/read/v1`)。
  Web UI の既存 EPUB ダウンロードや定期更新・キュー変換ジョブは従来どおり
  Worker が生成する (必要なら Dantalian 等のクライアントが plan/wasm を使う)。
- cached `converted_text` (`novel.txt`) は任意の高速経路。未変換・
  `convert.keep-txt=false`・独自 EPUB 順・バーチャル小説も、TOC/本文/設定を入力に
  wasm が本文レンダリングから EPUB 構築まで実行する。
- Worker が担うのは認証、変換入力とスナップショットの確定、短期 presigned
  **GET** URL の発行、ソース plan の検証/参照画像探索のための入力読み出し。
  ブラウザへの入力中継、出力 EPUB の生成、本文レンダリング、
  AozoraEpub3_Lite の実行は Worker で行わない。S3 に無い D1/legacy 入力や
  transfer backend != s3 の入力だけは presign できないため Worker EPUB へ
  フォールバックする。S3 への書き戻し (presigned PUT) は行わない。
- 変換ロジックは JS へ移植せず、既存の shared Rust コード
  (`narou_rs::epub_lite` の `StreamingPreparation` / `EpubStreamWriter`) を
  **別成果物の wasm** としてブラウザ Dedicated Worker で動かす。Worker と
  同じコード・同じ入力計画 DTO を使い、出力差を作らない。
- AozoraEpub3_Lite は GPL-3.0-only のため、既存の非GPL `transfer_wasm` には
  混ぜず、専用の GPL 成果物 (`epub_wasm`) として opt-in ビルド・配布する。

「Worker は一時 URL の発行だけ」に近づくが、実際には認証・入力確定・
URL 発行のための軽量な D1/設定読み出しは残る。一方、重いバイト転送・
画像デコード・テキスト整形・EPUB 圧縮はすべてブラウザへ移る。

## 2. 現状のボトルネック

Worker の EPUB 応答は `worker_entry/src/epub_stream.rs` が担当する。

1. 小説レコード、設定 (`NovelSettings`)、EPUB 順、挿絵索引を読む。
2. `converted_text` が無ければ `ConvertService` で本文を変換し直す
   (独自順・バーチャル小説もここで再構成)。
3. `StreamingPreparation::scan` で入力全文を走査し、画像参照・同梱画像を
   確定する。挿絵は 1 枚ずつ S3 から取得して画像処理・再圧縮する。
4. `EpubStreamWriter` で EPUB 3 (XHTML + 画像 + ZIP) を生成し、HTTP 応答として
   ストリーム返却する。

重い処理は (a) 本文レンダリング/再変換、(b) AozoraEpub3_Lite の EPUB 構築、
(c) 画像デコード・圧縮、(d) Worker を経由する S3 バイト中継。Worker の
1 リクエスト CPU 上限・同時実行・S3 サブリクエストの制約下では、大きな挿絵や
長編で待ち時間が積み上がる。ブラウザのローカル CPU はマルチコア・高性能な
場合が多く、S3 → ブラウザの直接 GET なら Worker の CPU/中継も経由しない。

## 3. なぜブラウザで動かせるか

- `aozora_epub3_lite` は既に `wasm32-unknown-unknown` で Worker 上で動作して
  いる。wasm では ZIP タイムスタンプに `js_sys::Date::now()` を使う分岐があり、
  native 専用のファイル I/O は既存 wrapper (`src/epub_lite.rs` /
  `src/epub_lite_stream.rs`) が使わない。
- `StreamingPreparation::scan` / `EpubStreamWriter` / 画像処理ヘルパーは
  非同期の `AssetStore` とチャンク sink 越しに動くため、ブラウザでは
  「JS fetch で presigned URL から読む AssetStore」と「JS の保存先へ書く sink」
  を差し込める。変換アルゴリズムの再実装は不要。
- ただし `epub_stream.rs` のオーケストレーション (入力選択・設定解決・
  スナップショット検証・画像列・ファイル名) は現状 Worker 専用である。
  **shared な `BrowserEpubPlan` + 共通ビルダーへ切り出す** 必要がある。
  ここを分けないと Worker とブラウザで出力が drift する。

## 4. アーキテクチャ

> ※ 初期設計案。現行仕様は単一の `GET .../browser-epub/plan` に presigned GET URL を含める構成であり、`POST .../plan` + `POST .../inputs` の 2 段階 API は廃止されている。最新契約は [browser-epub-api.md](browser-epub-api.md) を参照。

```
Web UI (メインスレッド)
  │ 1. POST /api/novels/{id}/browser-epub/plan (既存UI認証)
  ▼
Worker: レコード/設定/変換テキスト/挿絵一覧を確定
  │ 2. version付き plan (小さなJSON; 入力バイトは含まない)
  ▼
メインスレッド → Dedicated Worker へ plan を渡す
  │ 3. epub_wasm (GPL成果物) をロード・build_id検証
  │ 4. WASMが必要な入力IDを要求 → JSが presigned GET URL を取得
  │    (WorkerのURL発行APIはページ単位・短TTL) → S3へ直接GET
  │ 5. WASMが復号/画像処理/EPUB生成し 64KiBチャンクで返す
  ▼
既存のダウンロード sink (File System Access / Service Worker pull)
  → ユーザーの端末へ保存 (Phase 1はS3書き戻しなし)
```

### 4.1 新しい API (案)

いずれも既存の Web UI 認証 (Native の UI token / CSRF / Workers の認証) の内側。
`Cache-Control: no-store`。URL をレスポンスログに残さない。

- `POST /api/novels/{id}/browser-epub/plan`
  - 小説の現在スナップショットから plan を作る。S3 外や未対応なら
    `{ "fallback_reason": "not_cached" | "custom_order" | "not_s3" | "virtual" | ... }`
    を返し、クライアントは既存ダウンロードへフォールバック。
  - plan 例 (schema_version 付き。実際の全フィールドは実装時に定義):
    ```json
    {
      "schema_version": 3,
      "job_id": "...",
      "filename": "...epub",
      "novel_id": 123,
      "record_revision": 17,
      "build_id": "<epub_wasm content hash>",
      "options": { "...": "NovelSettings / EpubBuildOptions の正規化済み値" },
      "source": {
        "converted_text": { "id": "text", "size": 123456, "sha256": "..." },
        "illustration_index": { "mode": "normal|virtual" },
        "order": null
      },
      "output_limits": { "max_epub_bytes": "...", "max_images": 512 }
    }
    ```
  - `options` は Worker が既存の `load_local_settings_map` / global settings /
    `NovelSettings` から解決した値を明示 DTO に写す。ブラウザに自由な設定解釈や
    ローカル YAML 探索をさせない。`schema_version` と wasm `build_id` が
    合わなければ即フォールバック。
  - 挿絵の一覧は Worker が既存の `collect_stored_illustrations` 相当で確定し、
    入力 ID とメタデータ (size/role/名前) を plan に含める。最大512枚などの
    既存上限を plan 作成時にも再確認する。

- `POST /api/novels/{id}/browser-epub/inputs`
  - body: `{ job_id, cursor }` (または取得したい入力 ID の配列)。
  - 応答: 1ページ最大 64 入力程度の
    `[{ "id": "text" | "illust:...", "url": "<presigned GET>", "expires_at": ..., "size": ..., "sha256": ... }]`。
  - URL は `S3Store::presign_get_url` と同じ SigV4 query 署名。**その plan の
    入力キーだけ**を、短い TTL (既定 60 秒、上限 120 秒) で発行する。
  - URL は必要になった時点でページ取得する。長い変換で期限切れになったら
    同じ入力 ID を再取得する。plan と現在レコードの `toc_url`/blob/ハッシュが
    変わっていたら `409 snapshot_changed` → フォールバック。

- 既存の `/novels/{id}/download` はそのまま **Worker 変換のフォールバック**
  として残す。外部 API 用の既存 EPUB エンドポイントは変更しない。

### 4.2 ブラウザ側

- 専用 Dedicated Worker に `epub_wasm` をロードする。メインスレッドでは
  ZIP/画像処理を一切しない。既存の transfer WASM と同じく、64KiB 単位の
  コールバックと背圧で入出力を渡し、全 EPUB を JS Blob や wasm 線形メモリに
  丸ごと載せない。
- `AssetStore` 実装は JS コールバック経由:
  - read: input ID → presigned URL ページ取得 → fetch (S3直) → チャンクを
    WASM へ返す。fetch は `credentials: 'omit'`、`cache: 'no-store'`、
    `referrerPolicy: 'no-referrer'`。同時 fetch は既存の 4 程度に制限し、
    入力サイズ/SHA-256 を plan と照合する。
  - write: WASM が生成した EPUB の各エントリ/チャンクを既存の sink
    (File System Access、未対応ブラウザは既存の SW pull ストリーミング) へ。
    `showSaveFilePicker` はユーザー操作中に取得する (既存 transfer と同じ)。
  - cancel/タブ終了時は Worker を terminate し、ブラウザ fetch を abort する。
- 変換完了は「ローカルにダウンロードできた」まで。`File System Access` の
  書込み完了 (close) を待ってから完了表示にする。
- 進捗は「WASM/成果物準備 → 入力取得 → EPUB 構築 → 保存」の段階とバイト数。
  plan 取得・入力 URL 取得・S3 GET の失敗は **既存 Worker ダウンロードへ
  自動フォールバック** する (UIに理由を短く表示)。CORS 設定漏れもここで検出。

## 5. セキュリティ境界 (重要)

> ※ 初期設計案。既定 `off`・ページ単位発行等の記述は検討時点のもので、現行仕様（グローバル設定 `convert.browser-epub` 既定 `true`、単一 `GET .../plan`、URL TTL 300 秒など）は [browser-epub-api.md](browser-epub-api.md) を参照。

現行の [client-transfer-design.md](client-transfer-design.md) §3 は
「ブラウザに S3 鍵、物理 ObjectKey、D1 ID、native パスを渡さない。任意の S3 に
対する CORS 設定や presigned PUT を必須にしない」を境界にしている。
本設計は **opt-in の管理者設定でのみ、この境界を限定的に緩める**。

- 既定 `off`。既存の転送・読み出し API・Worker 変換の認証境界は不変。
  この機能のためだけにバケット全体の公開や CORS `*` を要求しない。
- presigned GET URL は TTL 中はベアラ資格情報。URL を知る者は誰でも
  その1オブジェクトを取得できる。緩和策:
  - exact-key・GET/HEAD のみ、短 TTL、ページ単位・必要時発行、plan 外の
    キーは署名しない。
  - URL・署名をログ、エラーメッセージ、Referer、アクセス解析（analytics）に載せない。
  - 認証・csrf・グローバル設定を URL 発行のたびに確認。設定を off に
    戻しても既発行 URL は TTL まで有効 (完全即時失効はできない) ため、
    TTL は短く既定 60 秒、最大 120 秒程度に固定する。
  - 小説名・作者名などのファイルパスを物理 S3 キーに使っている場合、URL の
    パスからそれらが見える。content blob キーは不透明な nonce、挿絵は
    hash 名だが、この点は「ブラウザに物理キーを見せない」原則との意図的な
    トレードオフとして管理者に明示する。
- バケットは private のまま。必要な CORS の例 (値は自身の配備環境の exact origin):
  ```json
  [{
    "AllowedOrigins": ["https://narou.example.com"],
    "AllowedMethods": ["GET", "HEAD"],
    "AllowedHeaders": ["Range"],
    "ExposeHeaders": ["Content-Length", "Content-Range", "ETag"],
    "MaxAgeSeconds": 3600
  }]
  ```
  `Range` を使わない実装なら AllowedHeaders は最小化する。`*` や
  credentials 付き CORS は要求しない。UI は最初の URL で preflight を含む
  小さなプローブを行い、失敗したら理由を表示して Worker 変換を使う。
- CSP に S3 endpoint の origin を `connect-src` として追加する必要がある
  (既存 CSP の設定箇所を更新)。wasm 成果物は同一 origin の immutable な
  ハッシュ付きパスから配信する。
- 認可単位はあくまで小説レコード。plan は現在のライブラリ権限で作成し、
  入力が削除・差替えされた場合は snapshot mismatch で失敗させる。

## 6. Dantalian の S3 直送方式との関係 (採用可能)

Dantalian は同じ
Cloudflare Workers + Wasabi (S3 互換) 構成で、**ブラウザと S3 の直接送受信 +
Worker は署名・セッション・finalize だけ**という方式を既に実装している。
今回のブラウザ EPUB 変換にその接続方式をそのまま採れる。確認した実装:

- Worker の独自 SigV4 (`worker/src/wasabi/sigv4.rs`, `client.rs`):
  - presigned GET / HEAD (TTL 300 秒) と presigned PUT (TTL 600 秒)
  - CreateMultipartUpload / UploadPart / Complete / Abort をサーバー間で実行
  - `head_object` 代替に `Range: bytes=0-0` の 206 / Content-Range を使う
    (Wasabi が認証付き HEAD に 403 を返すため)
- ブラウザ `static/js/upload.js`:
  - `POST /api/uploads/multipart/init` → パートごとに
    `POST .../parts/:n/sign` で presigned UploadPart URL を取得 → `PUT` を
    8 MiB パート・3 並列で S3 へ直接送信 → `POST .../complete` →
    `POST /api/books/:id/files/finalize`
  - ETag は CORS の `ExposeHeaders` で取得し、complete に渡す。
  - 直送経路の失敗時に Worker 本文プロキシへフォールバックしない。
- 配備要件 `docs/DEPLOYMENT_CHECKLIST.md` §4: origin はサービス自身の exact
  origin のみ、AllowedMethods `PUT, GET, HEAD`、AllowedHeaders 追加不要、
  ExposeHeaders `ETag`。CORS 未設定をブラウザ側で検出して案内する。
- ダウンロードは署名付き Wasabi URL への `302` リダイレクトで、Worker を
  本文中継に使わない。EPUB キャッシュも Wasabi に置く。
- Native 側のバックアップ / メディア同期は `aws-sdk-s3` を使うが、Worker
  ランタイムには AWS SDK を持ち込まず独自 SigV4 クライアントにしている。
- ライセンスは Dantalian / narou.rs とも BSD-2-Clause。コードを持ち込む場合も
  個別にライセンス表記を付け、Dantalian 固有の書籍/音声ドメイン型は持ち込まず、
  narou.rs の S3 抽象・転送 journal / lease に合わせて移植するのがよい。

### 6.1 この設計への採用方針

1. **入力 (Phase 1)**: Dantalian の presigned GET と同じ方式。Worker が入力
   キーの最短 TTL URL をページ単位で発行し、ブラウザが直接 S3 から読む。
   すでに narou.rs に `S3Store::presign_get_url` があるので、ページ API と
   CORS 運用を足すだけでよい。Dantalian と同じく `302` で単一オブジェクトを
   渡す方法は、EPUB の複数入力にはそのままでは使えないため、plan/inputs API
   で複数 URL を返す形にする。
2. **出力をローカル保存だけ (Phase 1)**: 書き込みは不要。Dantalian 方式は
   入力取得にだけ採用する。
3. **変換結果をライブラリへ保存 (Phase 2, 必要なら)**:
   Dantalian の presigned multipart 直送 + finalize をそのまま採用する。
   ただし Dantalian は単純な書籍行への最終紐付けだが、narou.rs は YAML /
   SQLite / D1 の在庫、Virtual 小説、folder prefix、reader/writer lease、
   transfer journal の原子性があるため、finalize は直接レコードを書き換えず、
   **隔離キーへ direct multipart 完了 → Worker がサイズ/SHA-256/Content-Type /
   multipart 完了メタデータを検証 → 既存の staged/publication 境界 (または
   転送の durable stage/journal) に取り込んで atomic に公開** する。中止・
   期限切れセッションの abort / orphan object 削除も必要。
4. **Dantalian の GET 302 方式**: 変換済み EPUB を S3 に保存できた場合は、
   Web UI の通常ダウンロードを presigned GET へ 302 する最適化も同じく採用
   できる。ただし `/api/v1`・`/api/read/v1` の外部クライアントが 302 を
   追う保証はないため、それらは従来どおり Worker 応答、または明示的仕様変更を
   別途決める。
5. **対象ストレージ**: Dantalian は Wasabi 固定で検証されている。narou.rs は
   R2 / S3 / MinIO も対象なので、presigned UploadPart と CORS `ExposeHeaders:
   ETag` が対象プロバイダで使えることを capability 検証してから有効化する。
   使えない環境ではブラウザ保存 (直送) を無効化し、必要なら既存 Worker
   経由/サーバー変換へフォールバックする。

これにより Phase 1 は「Dantalian の presigned GET 方式」を入力に、
Phase 2 は「Dantalian の presigned multipart 方式」を保存に取り込む形になり、
設計の安全性を保ったまま既に実証済みの接続方式を再利用できる。

## 7. GPL / 成果物

- `aozora_epub3_lite` は **GPL-3.0-only**。ブラウザへ wasm を配信する行為は
  そのバイナリの配布に当たるため、ライセンス文言・対応ソースの入手先・
  ビルド版 (`build_id`) を成果物と設定画面に明記する。既存の
  [assets/aozora_lite/LICENSE.md](../assets/aozora_lite/LICENSE.md) と
  同一の取り扱いに従う。
- **`transfer_wasm` (非GPL) には絶対にリンクしない**。`--assert-lean` の禁止
  クレートに `aozora_epub3_lite` が含まれる前提を維持し、別 crate
  `epub_wasm` / 別配布物としてビルド・ハッシュ検証する。
- リリースでは GPL 有効ビルドでのみ成果物を同梱するか、/assets/epub-wasm を
  別工程で配備するかを選ぶ。成果物が無ければ設定が on でも機能を無効化し
  Worker 変換にフォールバックする。
- 初期サイズは未計測。Worker 全体の wasm は現状約 20 MiB だが、epub_wasm は
  専用最小構成 + wasm-opt で小さくする。目標サイズとモバイルでの最大メモリを
  実測してから既定 on の可否を判断する (少なくとも初回は off、ブラウザに
  immutable キャッシュ、必要なら手動「ブラウザ変換を有効化」)。

## 8. 設定とフォールバック

> ※ 初期設計案。現行仕様は [browser-epub-api.md](browser-epub-api.md) を参照（設定キーは `convert.browser-epub`、既定 `true`、`converted_text` 未キャッシュや独自 EPUB 順・バーチャル小説も対象）。

- グローバル設定 (管理者/配備単位) を提案:
  - `convert.browser-epub.enabled: false` (既定 off)
  - 必要なら内部固定/上限付き: URL TTL 60s (30〜120)、入力ページ 64 件。
- 小説ごとの `setting.ini` やローカル設定では有効化できない (信頼境界と
  CORS 前提を小説データに委ねない)。Web UI の設定画面には管理者向けに
  機能説明・GPL 表示・CORS 要件・テスト実行ボタンを置く。
- 発動条件: Web UI ダウンロード、設定 on、epub_wasm 配布あり、レコードが
  通常作品、S3 content が `s3`、挿絵も S3 (または browser から取得可能)、
  `converted_text` キャッシュあり、独自 EPUB 順なし。外れたら理由付きで
  Worker 変換へ。ブラウザが Worker/WASM/stream sink 非対応、CORS 失敗、
  URL 失効、OOM、出力保存キャンセル時も Worker 変換へ戻す (保存キャンセルは
  自動ダウンロードにしない)。
- バックグラウンドの convert ジョブ・更新後自動変換は従来どおり Worker。
  **「保存済み変換を速く」** は Phase 2 (下記) の別課題。

## 9. 性能見込みと制約

- Worker CPU から AozoraEpub3_Lite のテキスト走査/画像処理/ZIP 圧縮が消え、
  S3 → Worker → クライアントの中継バイトも消える。Worker は plan と URL 署名
  だけなので、同時変換リクエストで Worker CPU/サブリクエストを枯渇させない。
- クライアントは既に必要だった EPUB バイトを受け取る代わりに、入力
  (変換済みテキスト+挿絵) と wasm 成果物 (初回のみ) をダウンロードする。
  画像はサーバー変換でもクライアントへ送るため、通常は追加転送より
  中継削減が勝つが、**未使用の挿絵を含む入力一括取得は避け**、必要な画像だけ
  遅延取得する。S3 直接 egress の費用・帯域はインフラ側で確認する。
- ブラウザ時間は端末性能に依存する。デスクトップでは高速でも、低電力端末や
  巨大画像・500枚挿絵では遅い/OOM の可能性がある。wasm は既存の
  `StreamingPreparation` の有界メモリを再利用し、全体をメモリに載せない。
  必要なら画像サイズ/EPUB サイズ上限を plan で下げるか Worker へ戻す。
- CPU 時間・実経過・Worker リクエスト数 (変換前後)、ブラウザ側 wasm heap、
  ダウンロード量を同じ fixture で before/after 計測する。数値目標は実測前
  なのでこの設計では断定しない。

## 10. 実装範囲 (完了)

- 新規 `epub_wasm` (GPL別成果物)、単一 GET plan API、ブラウザ Dedicated Worker、
  presigned GET (短 TTL)、既存 sink、Worker フォールバック。
- cached converted_text 経路に加え、未変換・`convert.keep-txt=false`・
  独自 EPUB 順・バーチャル小説 (メンバー順/エイリアス画像) の生ソースレンダリングを
  wasm に実装済み。plan が生 TOC/本文/設定/バーチャル小説メンバーを渡し、shared
  `narou_rs::converter` pipeline と AozoraEpub3_Lite を同じ wasm で実行する。
- schema_version=3 / abi_version=2。出力はブラウザ内で完結し、S3 への
  書き戻し (presigned PUT) や Worker への本文保存は行わない。生成 EPUB の
  ライブラリ保存や変換結果の S3 書き戻しは今後の独立した要求 (本 API の範囲外)。

## 11. 代替案

- **Worker 側のまま最適化を続ける**: 既定経路として維持・併用。既に S3
  並列読み出し ([s3-parallel-reads.md](s3-parallel-reads.md)) や D1 最適化を
  実施済み。ブラウザ offload は Worker 負荷をゼロに近づける追加策で、
  サーバー側最適化の代わりではない。
- **生成 EPUB を Worker でキャッシュする**: 初回コストは残り、独自順/設定
  変更・容量で陳腐化する。EPUB の永続保存が要件なら Phase 2b または既存の
  出力ファイル保存で別途検討。
- **JS で AozoraEpub3_Lite を再実装**: 出力差・巨大な移植・GPL の扱いが
  悪化するため不採用。必ず同じ Rust/wasm を使う。
- **Worker が入力一式を ZIP 化して presigned GET 1本にする**: Worker が
  S3 → Worker → S3 のパッケージングを行い、CPU/一時領域が増える。
  Phase 1 の入力は converted_text 1本 + 必要な挿絵なので、 per-object URL
  ページ発行で十分。帯域や RTT の実測で必要なら将来比較する。

## 12. 検証計画 (実装時)

- **出力等価性**: 同じ小説・設定・画像で Worker 変換とブラウザ変換の EPUB を
  比較。バイト一致を必須にするか、少なくとも ZIP entry 順・全 XHTML/CSS/
  OPF/画像バイト・メタデータ・カバー・ZIP の単体検証を全数照合する。
  日本語注記、濁点フォント、外字、表紙、画像回転/圧縮、アニメーション
  挿絵、欠落画像フォールバック、最大512枚、大きい小説を含める。
- **実ブラウザ**: Chromium 系 + Firefox (少なくとも保存 sink は SW pull)、
  CORS 成功/未設定、CSP、Worker キャンセル、OOM/フォールバック、URL 期限切れ
  再取得、認証失効後の plan/inputs 拒否。既存ブラウザ回帰基盤を再利用する。
- **セキュリティ**: URL が plan 外キーを署名しない、ログ/Referer に URL を
  出さない、期限切れ URL が S3 で 403、認証なしで plan/inputs が 403、CORS
  `*` なし、wasm 成果物の build_id/ハッシュ検証、presigned PUT なし。
- **負荷**: Worker CPU/サブリクエスト/実行数、Worker から S3 への GET が
  出力パスで 0 件 (plan のメタデータ参照を除く)、S3 からの直 GET 数、ブラウザ
  wasm peak memory、長編・大量挿絵での成功率を計測する。
- **ライセンス**: epub_wasm 成果物に GPL 通知・ソース提供 URL・第三者表示が
  含まれること、非GPL transfer artifact に混入しないことを検査する。

## 13. 未決事項 (実装前に確認したいこと)

1. 遅いのは **Web UI の EPUB ダウンロード** か、**キュー変換ジョブの保存** か。
   後者が主なら Phase 2b (書込み/確定) または Worker 最適化が先。
2. 対象ライブラリは content/挿絵とも S3/R2 か。D1 のみ/混在を許可するか。
3. バケットに CORS を設定し、S3 直接 GET の egress/監査を受け入れられるか。
4. GPL-3.0-only の wasm 成果物をブラウザ配布するビルド・通知方針の承認。
5. 出力の本格保存 (ライブラリへ変換保存) まで必要か、まずローカル保存だけか。
