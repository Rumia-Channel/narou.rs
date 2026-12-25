# Dantalian 連携 API 契約

日付: 2026-12-25  
対象: Native Server / Cloudflare Workers 共通の Dantalian 連携  
関連: [ブラウザ EPUB API](browser-epub-api.md) / [Dantalian Worker 引き継ぎ](dantalian-worker-handoff.md) / [外部 API](external-api.md)

## 1. エンドポイント

すべて GET / HEAD (本文なし HEAD 可)。Native Server でも Worker と同じ経路・
スキーマを提供する。

| 用途 | パス | 認証 |
|---|---|---|
| 外部 API v1 のブラウザ EPUB plan | `/api/v1/novels/{id}/browser-epub/plan` | Bearer トークン (または Worker の Cloudflare Access Service Token) |
| 外部 API v2 のブラウザ EPUB plan | `/api/v2/novels/{id}/browser-epub/plan` | 同上 |
| ブラウザ読取 API (Dantalian 既存クライアント) | `/api/read/v1/novels/{id}/browser-epub/plan` | 既存 UI セッション / Cloudflare Access。`external-api.allowed-origins` の完全一致 Origin のみ credentialed CORS |
| 従来 EPUB フォールバック | `/api/read/v1/novels/{id}/epub` など既存経路 | 既存どおり |
| Engine 成果物 (GPL 版) | `/assets/epub-wasm/manifest.json`, `epub_wasm.js`, `epub_wasm_bg.wasm`, `LICENSE.md`, `SOURCE.txt` | 公開 (CORS `*`、credentials 不要)。manifest/license は no-store、loader/wasm は immutable |

## 2. Plan レスポンス契約

`schema_version` は 3、engine ABI は 2。形は [browser-epub-api.md](browser-epub-api.md)
§3 を正とする。

- `supported: true` のとき `plan` に:
  - `engine`: `build_id`, `abi_version`, `schema_version`, `manifest_url`,
    `loader_url`, `loader_sha256`, `wasm_url`, `wasm_sha256`
  - `novel`: `id`, `revision` (last_update RFC3339), `title`, `author`,
    `filename`
  - `options`: 変換オプション (サーバー解決済み)
  - `inputs`: 取得対象 (cached lane は `text` + `illustration`; source lane は
    `section` + `illustration`)。各入力の `key` は論理 ObjectKey、`url` は
    短命 (TTL 300 秒) の署名付き S3 GET URL、`size`/`stored_size`/`encoding`/
    `crc32`/`sha256`/`expires_at` を含む。
  - source lane では `source` (record/settings/toc/sections/converter_yaml/
    virtual_members 等) と `illustration_sources`。
  - 通常 cached/source、独自 EPUB 順、Virtual Novel (schema 3 dynamic aliases)
    を Worker と同じ規則で扱う。
- `supported: false` のとき `fallback_reason` を返す:
  `browser_epub_disabled`, `engine_unavailable`, `s3_unavailable`,
  `text_not_s3`, `sections_not_s3`, `illustrations_not_s3`,
  `section_missing`, `section_changed`, `toc_missing`,
  `virtual_not_supported`, `illustration_limit`, または Native Local
  ストレージの `unsupported_platform`。未知の理由もフォールバックとして扱う。
- 認証失敗は 401/403、不正 ID は 400、存在しない作品は 404。`Cache-Control:
  no-store`。`convert.browser-epub=false` では S3 への署名も engine 参照も行わず
  `browser_epub_disabled` を返す。

## 3. Dantalian ブラウザ側の責務

1. 既存の接続設定 `api_base = {narou.url}/api/read/v1` のまま
   `GET {api_base}/novels/{id}/browser-epub/plan` を
   `credentials: "include", cache: "no-store", referrerPolicy: "no-referrer"`
   で取得する。
2. `supported: true` なら engine の manifest/loader/wasm を `build_id` 付き URL で
   取得し、`loader_sha256`/`wasm_sha256` と manifest を照合する。不一致なら
   従来 EPUB へフォールバックする。
3. plan の `inputs` は S3 presigned URL からブラウザが直接取得する (Native Server を
   バイト中継に使わない)。`credentials: "omit"`。expires_at 切れ/403 は plan を
   再取得し、同じ `novel.revision` なら再試行する。
4. `supported: false` / 404 / 5xx / 非 JSON / CORS 失敗 / 検証失敗は従来の
   サーバー側 EPUB 取得 (`/api/read/v1/novels/{id}/epub` 等) にフォールバック
   する。UI 上で失敗理由を混同しない。
5. engine と入力 URL はログ・履歴・localStorage へ永続化しない。transform や
   入力 URL の改変をせず、plan をそのまま wasm に渡す。

## 4. Native / Worker の差

| 項目 | Native Server | Workers |
|---|---|---|
| Plan 生成 | Native の S3 参照解決 + 共有 DTO/Planner | 既存 Worker 実装 |
| 入力 URL | Native の S3 presign (content_objects / transfer refs / 挿絵プール) | 同左 |
| Engine 配信 | GPL バイナリに埋め込み済みの成果物を `/assets/epub-wasm/*` で配信 | 静的アセット |
| Local ストレージ | `unsupported_platform` (従来 EPUB) | — |
| 認証 | 既存 Native 認証 (Bearer / UI token / Basic / Host 許可) | Access / Bearer |

## 5. 別リポジトリ (Dantalian) 側に必要な対応

- ブラウザモジュール `epub-cache-reader.js` 等から上記 3 エンドポイントを
  利用する導線の実装・設定オプトイン。
- engine 成果物の取得/ハッシュ検証、presigned URL 直取得、フォールバック
  一覧の遵守。
- 認証情報・Access Service Token の配備は運用者が行い、CI で自動発行しない。
- 本リポジトリ側では契約 (schema 3 / ABI 2 / engine manifest / URL 期限) を
  固定し、Dantalian 実装そのものは変更しない。
