# 外部公開 API と MCP

外部ツールから作品一覧・目次・本文・EPUB を取得する API と、取得・更新ジョブを開始して結果を確認する API v2 について説明します。MCP は v2 と同じ面 (読み取り + ジョブの投入・状態確認) をツールとして公開します。

- HTTP API: `/api/v1`（既存の読み取り）、`/api/v2`（v1 と同じ読み取り + 取得・更新ジョブ）。Native の `narou web` と Workers で利用できます。
- ブラウザ連携: `/api/read/v1`（既存の Web UI / Access ユーザー認証を利用）
- MCP: `POST /api/v1/mcp` / `POST /api/v2/mcp` (HTTP) と `narou_rs_mcp` (stdIO)

## Workers の配信用 Worker

Workers の配備は、管理・更新用の既存 Worker と、同じ名前に `-reader` を付けた
配信用 Worker に分けます。同じ D1 と S3 を参照し、作品データの複製・同期はしません。
Native の API と EPUB 生成経路は変更しません。

| Worker | 担当 |
|---|---|
| 管理・更新用 (`NAROU_WORKER_ROLE=writer`) | download / update / convert、設定・タグ・作品の変更、Queue、定期更新 |
| 配信用 (`NAROU_WORKER_ROLE=reader`) | `/api/v1`・`/api/v2` の読み取り、`/api/read/v1`、作品情報・挿絵、EPUB 生成。v2 のジョブ要求と MCP (`/api/v1/mcp`・`/api/v2/mcp`) は管理側へ転送 |

同じ公開ホストの対象パスを Cloudflare の Route で配信用 Worker へ直接振り分けるため、
連携ソフトの URL・Cookie・Bearer トークン・Access の設定は変更不要です。
Web UI の `/novels/{id}/download`、既存の `/api/novels/{id}/download.epub`、
`/api/virtual_novels/{id}/download.epub` も対象です。Route はパスの途中の ID だけを
ワイルドカードにできないため、同じプレフィックスにある編集要求は
`NAROU_WRITER` Service Binding 経由で管理側へ転送します。認証・本文はそのまま引き継ぎ、
配信側で編集ハンドラを実行しません。トークンの発行・削除も管理側のままです。
MCP (`/api/v1/mcp`・`/api/v2/mcp`) は 1 つのエンドポイントで読み取りとジョブ投入を扱うため経路を分割できず、POST はツール全体ごと管理側へ転送します (読み取りツールの結果はどちらで実行しても同じです)。

配信側では作品・設定・保存方式マーカーの書き換えや旧データの補完を行いません。
ただし EPUB の有界ストリーム生成には、非公開 stage と
`.narou-stage-journal/` への書き込み・削除が必要です。この一時領域だけを許可し、
作品の保存先への書き込みは拒否します。途中終了で残った一時データは、
管理側の既存の期限付き回収が扱います。D1 の binding 自体に読み取り専用権限を
設定するものではなく、配信ルートと保存アダプタで処理を制限します。

Cloudflare Workers のメモリ上限は [1 isolate あたり 128 MB](https://developers.cloudflare.com/workers/platform/limits/#memory)
で、同じ isolate の同時要求・JavaScript・Wasm の割当を合わせた値です。
Worker の分離は更新と配信のメモリ・重い処理の実行枠を切り離しますが、
EPUB 単体の上限を増やしたり、共有 D1 / S3 の競合までなくしたりするものではありません。
配備手順は [`cloudflare-workers-migration-plan.md` §2.2.8](cloudflare-workers-migration-plan.md#228-ci-からのデプロイ-p0e-2026-09-26-実装) を参照してください。

## 認証の連鎖

外部 → [Cloudflare Zero Trust] → [Bearer トークン] → API / MCP

| レイヤー | 利用環境 | 条件 |
|---|---|---|
| Cloudflare Zero Trust (Access) の Service Token | Cloudflare Workers だけ | `CF-Access-Client-Id` と `CF-Access-Client-Secret` ヘッダが Worker の secret (`NAROU_CF_ACCESS_CLIENT_ID` / `NAROU_CF_ACCESS_CLIENT_SECRET`) と一致する |
| narou の Bearer トークン | native (VPS を含む) | `Authorization: Bearer <token>` または `x-narou-api-token: <token>` が保存済みトークンに一致する |

- **Zero Trust の内側にある場合** (Workers に Access の資格情報を設定した場合): Service Token の検証のみで認証を通過し、narou の Bearer トークンは不要です。
- **Access を設定していない場合**: narou の Bearer トークンによる認証が必要です。
- いずれの環境でも **`external-api.require-token=false`** を設定することで、Bearer トークンの検査を省略できます (Access の保護下で利用する場合など)。
- トークンが 1 件も登録されていない状態では、Bearer 認証はすべて拒否されます (fail-closed)。
- **v2 も同じ資格情報を使います。** 既存の外部 API トークンは取得・更新ジョブも開始できます。読み取り専用の権限分離はありません。`external-api.require-token=false` は v2 のジョブにも適用されるため、信頼できる認証境界の外では無効にしないでください。

### トークンの作成と確認

- CLI: `narou api create <名前>` / `narou api list` / `narou api delete <ID>` /
  `narou api info`
- Web UI: 設定ページの「外部API」タブ (トークンの作成・表示・削除)
- 保存先: 在庫 `api_tokens` (Native は `.narou/api_tokens.yaml` / SQLite
  `app_state`、Worker は D1 `app_state`)

トークン本体は**平文**で保存されます (`server-basic-auth.password` と同様の扱い)。これは後から値を確認できる利便性を優先した仕様であり、トークンは `narou api list` や設定ページからいつでも確認可能です。紛失した場合は再作成してください。

### Cloudflare Access の資格情報を Web UI で確認する

Workers 環境では Access の Service Token は CI 経由で secret として登録されます。Web UI の「外部API」タブには、その secret (`NAROU_CF_ACCESS_CLIENT_ID` / `NAROU_CF_ACCESS_CLIENT_SECRET`) の値が表示されるため、外部ツールへ簡単にコピー＆ペーストできます (※ native 環境にはこの項目はありません)。

## 既存のユーザー認証で読むブラウザ API

`/api/read/v1` は `/api/v1` の外部ツール用トークン認証とは別の読み取り専用入口です。
Native は既存の UI Cookie / Basic 認証、Worker は既存の UI 認証
（Access が境界ならそのユーザーセッション）をそのまま使います。
新しいトークン発行・Access アプリ・ポリシーの追加は不要です。

| メソッド | パス | 内容 |
|---|---|---|
| GET / HEAD | `/api/read/v1/novels` | 一覧（`limit=all`、検索・並び順は既存 API と共通、JSON 固定） |
| GET / HEAD | `/api/read/v1/novels/{id}` | 作品情報（JSON） |
| GET / HEAD | `/api/read/v1/novels/{id}/epub` | 既存の EPUB 配信・オンデマンド生成 |
| GET / HEAD | `/api/read/v1/novels/{id}/browser-epub/plan` | ブラウザ EPUB 変換 plan (presigned S3 GET URL 入り。詳細は [browser-epub-api.md](browser-epub-api.md)) |
| GET / HEAD | `/api/read/v1/favorite-tags` | お気に入りタグ（`success` と `tags`） |

クロスオリジン連携はグローバル設定 `external-api.allowed-origins` が空なら拒否します。
許可する Origin をカンマ区切りで指定してください
（例: `https://dantalian.rumia-ch.uk,http://127.0.0.1:8080`）。
scheme・host・port が一致する Origin だけを許可し、`*` や `null` は許可しません。
設定は narou.rs の既存グローバル設定画面 / API から変更でき、Worker の判定は
isolate キャッシュや read replica を介さず primary の最新設定を読みます。

ブラウザは narou.rs を一度開いて既存のログインを済ませ、`credentials: "include"`、
`cache: "no-store"`、`referrerPolicy: "no-referrer"` で直接取得します。
長期トークン・Service Token・独自の認証ヘッダーを連携先へ渡してはいけません。
Cookie の SameSite / 第三者 Cookie 制限はブラウザのまま適用されます。
Native の SameSite=Strict Cookie を使う場合は同じ site に配置してください。

許可済み Origin の CORS 応答には credentials と `Vary: Origin` を付けます。
preflight は GET / HEAD と `Range` だけを許可し、管理・更新 API は公開しません。
実際の GET / HEAD では既存のユーザー認証が必要です。
Access 側の OPTIONS 設定は変更しません。連携クライアントは独自ヘッダーを付けず、
EPUB の単一範囲 `Range: bytes=0-0` または通常 GET を使います。
応答は `Cache-Control: no-store` です。


## 出力形式

読み取りエンドポイントは `format` パラメータで選びます。v2 のジョブ API は JSON 固定です。

| 値 | Content-Type | 形 |
|---|---|---|
| `json` (既定) | `application/json` | 1 つの JSON ドキュメント |
| `jsonl` | `application/x-ndjson` | 1 行 1 レコード |
| `xml` | `application/xml` | XML |

一覧の `json` だけは件数のラッパーが付く (`records_total` /
`records_filtered` / `offset` / `limit` / `data`)。`jsonl` は 1 行 1
作品、`xml` は `<novels>` の下に `<novel>` が並ぶ。

未知の `format` はどのデータ取得エンドポイントでも 400 になる。
タグ一覧の `jsonl` は 1 行 1 タグ、配列の `xml` は必ず 1 つのルート要素に包む。

## エンドポイント

| メソッド | パス | 内容 |
|---|---|---|
| GET | `/api/v1` | 案内 (エンドポイント一覧) |
| GET | `/api/v1/novels` | 一覧 |
| GET | `/api/v1/novels/{id}` | 作品 1 件の情報 |
| GET | `/api/v1/novels/{id}/toc` | 目次 (バーチャル小説は連結) |
| GET | `/api/v1/novels/{id}/sections` | 全話の本文 |
| GET | `/api/v1/novels/{id}/sections/{key}` | 1 話の本文 |
| GET | `/api/v1/novels/{id}/epub` | EPUB (バーチャル小説は結合 EPUB) |
| GET | `/api/v1/novels/{id}/browser-epub/plan` | ブラウザ EPUB 変換 plan (v2 にも同じパス。仕様は [browser-epub-api.md](browser-epub-api.md)) |
| GET | `/api/v1/tags` | タグと使用数 |
| POST | `/api/v1/mcp` | MCP (JSON-RPC 2.0) |

エラーは出力形式に関係なく `{"error": {"code": "...", "message": "..."}}`
で返す。入力不正は 400 (`bad_request`)、作品・目次・本文の欠落は
404 (`not_found`)、状態競合は 409 (`conflict` / `novel_epoch_conflict`)、
作品のロック競合は 423 (`novel_busy`)、転送・復旧中やリース失効による
一時的な読み取り不能は 503 (`novel_recovering` / `novel_lease_expired` /
`recovery_required`)、保存データの破損やストレージ障害は 500
(`internal_error`)。未認証は 401 (`authentication_required`)。Native／Workers で同じ対応を使う。

## API v2: 取得・更新ジョブ

v0.7.0 で追加。v1 は変更せず引き続き利用できます。読み取りは `/api/v1` を
`/api/v2` に置き換えるだけで、残りのパス・引数・出力形式・本文の識別子は同じです。
`/api/v2/mcp` も同じ MCP サーバーで、読み取りツールに加えてジョブの投入・状態確認 (`create_job` / `get_job_status`) を提供します。`/api/v1/mcp` は v2 への案内のために残る同じ入口で、ツールの内容は同じです。
`/api/read/v1` は変更せず、ブラウザ連携にジョブ操作を追加しません。

| メソッド | パス | 内容 |
|---|---|---|
| POST | `/api/v2/jobs` | 取得・更新を待機キューへ投入 |
| GET / HEAD | `/api/v2/jobs/{id}` | 状態・進捗・作品ごとの結果を確認 |

### 開始

```sh
curl -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"kind":"download","targets":["https://ncode.syosetu.com/n1234ab/"]}' \
  "$BASE_URL/api/v2/jobs"
```

| 入力 | 意味 |
|---|---|
| `kind` | `download`（新規取得・再取得）または `update`（更新） |
| `targets` | 管理 ID・ncode・HTTP(S) URL の文字列配列。1〜100 件。複数作品は対象ごとに別ジョブ |
| `force` | 省略時 false。download は全話再取得、update は凍結を無視して更新 |

ID の例は `"12"`、ncode の例は `"n1234ab"`。`update` の複数作品指定は
`{"kind":"update","targets":["12","34"]}` です。対象省略による全作品更新や、
CLI のタグ選択式・任意のコマンドラインオプションは受け付けません。
URL の取得可否・サイト定義・ログイン・アクセス間隔は通常の取得経路と同じです。
作者・シリーズ URL が複数作品に展開される場合、Workers は展開先ごとのジョブを返します。

成功時の HTTP 200 は**投入結果**であり、取得完了ではありません。
`jobs` の各要素には `target`・`status`・`job_id` が入ります。

| `jobs[].status` | 意味 |
|---|---|
| `queued` | 新しく投入した。`job_id` で状態を確認する |
| `already_active` | 同じ対象・オプションのジョブが待機・実行中。既存の `job_id` を返す |
| `blocked` | 実行できない。`reason` を確認する（Worker の対応外処理など） |

同じリクエスト内の重複は `duplicates`、対象として解釈できない値は `invalid`
に分けて返します。これらがあっても有効な対象は投入されます。
不正 JSON・未対応の `kind`・空の対象配列・件数超過は 400 です。
投入中のストレージ障害は失敗になります。失敗前に投入済みのジョブは取り消さないため、
再送時は `already_active` と返された ID を使ってください。

### 確認

```sh
curl -H "Authorization: Bearer $TOKEN" "$BASE_URL/api/v2/jobs/$JOB_ID"
```

| フィールド | 内容 |
|---|---|
| `job_id` / `kind` / `target` | ジョブの識別子・処理種別・正規化済み対象 |
| `status` | 下表の共通状態 |
| `raw_status` | 保存方式固有の状態。制御には共通の `status` を使う |
| `progress` | `done`（完了した話数）、`total`（全話数）、`percent`。未確定の項目は省略 |
| `results` | 取得済み作品ごとの結果。まだ無い場合は省略 |
| `error` | 失敗・一部完了・保留の理由。再試行待ちでは直前の失敗理由を返すことがある |
| `attempts` | 開始した試行回数。再試行は加算し、継続処理は同じ試行として数える |
| `created_at` / `updated_at` | 記録されている作成・更新日時 |

| `status` | 対処 |
|---|---|
| `pending` | 待機・再試行待ち。時間を空けて再確認 |
| `running` | 実行中。時間を空けて再確認 |
| `succeeded` | 完了。`results` から作品 ID と新着話を読む |
| `partial` | 一部完了・スキップ。`results` と `error` を確認 |
| `failed` | 失敗・中止。`error` を確認 |
| `blocked` | ログイン・年齢確認など利用者の対応が必要 |

ポーリングは 1〜数秒間隔を目安にします。進捗は話の取得・挿絵処理が完了した時点の値で、
Worker ではチェックポイント保存の間隔だけ表示が遅れることがあります。
Native の実行中の進捗はサーバー再起動で失われる場合があります。
再起動後の未完了キューが復元確認待ちになった場合は、従来どおり Native の Web UI で復元してください。
Worker の予算切れによる継続処理は、最終結果が出るまで `pending` / `running` を追ってください。
存在しない ID は 404。履歴は無期限保持ではないため、完了結果は連携側でも保存してください。
v2 導入前に開始したジョブは、進捗・試行回数・作品ごとの結果の記録が不完全な場合があります。
バーチャル小説自体は取得・更新の対象外です。構成メンバーの管理 ID を指定してください。

`results[]` の各作品は次を持ちます。

| フィールド | 内容 |
|---|---|
| `novel_id` / `title` | 管理 ID と作品名。以後の目次・本文・EPUB 取得にこの ID を使う |
| `status` | `ok`（取得・変更あり）、`none`（変更なし）、`canceled`、`failed`。実行途中の観測結果は `partial` |
| `new_sections` | 新着話の配列。各要素は `index`（文字列の話番号）と `subtitle`（題名）。新着なしは省略 |
| `total_sections` | 目次上の全話数 |
| `updated_count` | 保存・更新した回数。既存話の再取得も含み、同じ話を強制再取得した試行も数える |

再試行や Worker の継続実行を挟んでも、先に取得した新着話は消さず、
話番号で重複を除いた一覧を返します。`new_sections[].index` を通常作品の
`/api/v2/novels/{novel_id}/sections/{key}` の `key` として使えます。
変更なしの場合も `novel_id` と空の新着一覧（省略）が得られるので、CLI の文言を解析する必要はありません。
既存の自動変換設定はそのまま適用されます。EPUB の取得は従来どおり EPUB エンドポイントを使います。


## 一覧の絞り込み

| パラメータ | 内容 |
|---|---|
| `q` (別名 `search`) | 自由検索。`tag:` / `author:` / `site:` / `title:` / `status:`、`-` での否定、`a\|b` の OR、引用符で囲んだフレーズ |
| `title` | 題名の部分一致 |
| `author` | 作者名の部分一致 |
| `site` | サイト名 (完全一致) |
| `tag` | タグ (完全一致・大文字小文字を区別)。繰り返すと AND、1 つの値の中の `a\|b` は OR (`tag=a&tag=b\|c` は `a AND (b OR c)`)。タグ名に `\|` は使えない |
| `not_tag` | 除外するタグ (完全一致)。繰り返しも `\|` 区切りもすべて除外対象になり、いずれかを持つ作品は返さない |
| `ncode` | ncode (完全一致) |
| `attribute` | 属性タグ (`小説` / `漫画`) |
| `novel_type` | 種別 (0 / 1 = 連載、2 = 短編) |
| `end` / `suspend` / `frozen` | 完結 / 中断 / 凍結で絞る |
| `include_hidden` | 非表示設定で隠した作品も含める (既定 false) |
| `virtual` | バーチャル小説の扱い (下記) |
| `sort` | 並び順 (`id` / `last_update` / `general_lastup` / `title` / `author` / `sitename` / `length` / `general_all_no` など) |
| `order` | `asc` (既定) / `desc` |
| `offset` | 0 以上の開始位置 (既定 0)。`limit=all` と併用でき、末尾以降は空の一覧 |
| `limit` | 件数上限 (既定 100、上限 10000)。`limit=all` または `limit=0` で無制限 |

EPUB の話順変更も検知する場合は `last_update`（作品の更新日）を参照してください。`general_lastup`（最新話掲載日）は話順変更では変わりません。

### バーチャル小説の扱い

| `virtual` | 出力 |
|---|---|
| `group` (既定) | バーチャル小説を 1 行にまとめ、メンバーは出さない (Web UI と同じ) |
| `expand` | メンバーを個別の行として出す (バーチャル小説の行は出さない) |
| `exclude` | バーチャル小説もメンバーも出さない (どのバーチャル小説にも入っていない元の作品だけ) |

`q` などの自由検索では、バーチャル小説の行は自身の列に加えて構成メンバーの
`ncode` にも一致します（既定の `group` でもメンバーの `ncode` を指定して
バーチャル小説を検索できます）。

バーチャル小説の行には `virtual_novel` (構成メンバー) が、メンバー側の行に
は `virtual_parent_id` が入る。

## 目次と本文

- 目次の各要素は `key` (本文取得用の識別子)、`index` (話番号)、
  `member_id`、`chapter`、`subchapter`、`subtitle`、`href` などを持つ。
- 通常の作品では `key` は話番号 (`"3"`)、バーチャル小説では
  `メンバーID:話番号` (`"12:3"`)。
- 本文は `body` (HTML) / `introduction` / `postscript` / `data_type` を返す。
  変換済みの青空文庫テキストではない。
- 全話取得は目次にある本文をすべて読み出せた場合だけ成功する。
  1 話でも欠落・破損していれば上記のエラーを返し、欠けた話を飛ばした
  部分的な本文を 200 として返さない。
- 通常作品の EPUB は native では保存済みのファイルを返し、無ければその場で
  生成する (`lite` ビルド / 外部 AozoraEpub3)。Worker は都度生成する。
  バーチャル小説は native・Worker とも、現在のメンバーの目次・本文・挿絵を
  登録順に結合し、仮想小説自身の変換設定で毎回生成する。保存済みの結合 EPUB
  でメンバー変更を隠さないため、通常作品のファイルキャッシュは使わない。
  Content-Type は `application/epub+zip`。

## EPUB 配信の経路と速度の比較

| 経路 | Native | Workers |
|---|---|---|
| Web UI `/novels/{id}/download` | 設定した端末の保存済みファイル（無ければ EPUB）を優先。EPUB が無ければ Lite で生成 | 配信用 Worker で都度生成 |
| 外部 API `/api/v1/novels/{id}/epub` | 端末設定によらず保存済み EPUB を優先。生成処理は UI と共通 | UI と同じ EPUB 生成・ストリーム処理。入口の認証が異なる |
| ブラウザ API `/api/read/v1/novels/{id}/epub` | 外部 API と同じ EPUB 配信。既存の UI 認証を使う | UI と同じ EPUB 生成・ストリーム処理。異なる Origin からの要求では許可元を primary D1 で再確認 |

API の通常 GET だけが別の変換器を使うわけではない。Workers は完成 EPUB を
保存せず、本文・画像の検証と非公開 stage の準備を終えてから ZIP を配信する。
このため「ダウンロードが始まるまで」と「通信で全バイトを受信するまで」を分けて
計測する必要がある。話数の多い作品では、話ごとの D1 参照・S3 本文取得が前者に含まれる。

比較では同じ作品・保存方式・端末設定を使い、次の時点を区別する:

- HTTP ヘッダ到着（`fetch()` の解決）
- 応答本文の EOF（`response.blob()` / stream の読み切り）
- 閲覧ソフトの表示完了（ZIP 展開・本文解析・キャッシュ保存等を含む）

UI の保存開始と閲覧ソフトの表示完了は同じ指標ではない。外部ソフトのリダイレクトや
事前確認も、EPUB の取得本体と別に記録する。`Range` を送ってもサーバーが
`200` で全体を返した場合、その本文を利用し、捨てて通常 GET をもう一度送らない。
`206` / `Accept-Ranges: bytes` が無い応答をランダムアクセス対応と解釈しない。

Workers の外部 API は認証に使ったストア・サービスを EPUB 配信でも共用し、
再構築に伴う D1 照会を重ねない。本文取得・変換・画像処理そのものは UI と共通である。

Workers の EPUB `HEAD` は認証とメタデータ確認だけで応答し、本文の取得・変換・
一時 stage の生成・重い処理の実行枠の取得を行わない。生成後のサイズは不明なので
`Content-Length` を付けず、`Accept-Ranges` も広告しない。`HEAD` の成功は
本文の破損や変換エラーが無いことを保証せず、実際の GET は引き続き検証して失敗し得る。

外部 API は `/api/v1/` 以下の空のパス要素を無視する。
`/api/v1/novels/{id}/epub/` や途中に連続 `/` を含む経路の HEAD も、
ルータと同じ正規化で判定し、本文を生成しない。

## MCP

`POST /api/v1/mcp` は JSON-RPC 2.0。対応するメソッドは `initialize` /
`notifications/initialized` / `ping` / `tools/list` / `tools/call`。

| ツール | 引数 | 内容 |
|---|---|---|
| `list_novels` | 一覧の絞り込みと同じ引数 + `format` | 一覧 (JSON / JSON Lines / XML) |
| `get_novel` | `id` | 作品 1 件 |
| `get_novel_toc` | `id` | 目次 |
| `get_novel_section` | `id`, `key` | 1 話の本文 |
| `list_tags` | — | タグ一覧 |
| `create_job` | `kind` (`download` / `update`), `targets` (配列), `force` | 取得・更新ジョブの投入 (`POST /api/v2/jobs` と同じ) |
| `get_job_status` | `job_id` | ジョブの状態・進捗・結果 (`GET /api/v2/jobs/{id}` と同じ) |

`create_job` / `get_job_status` は HTTP の v2 ジョブ API と同じアダプタ
(native なら `NativeExternalJobService`、Worker なら
`WorkerExternalJobService`) を通るので、同じ要求にはどちらの面でも同じ
結果が返る。投入はキューへの登録で、実行は `narou web` (Workers では
Worker 自体) が行う。

### stdIO 版

`narou_rs_mcp` は同じツールを stdIO (1 行 1 JSON) で提供する。読み取り
ツールはローカルライブラリを直接読むので、`narou web` を起動する必要は
ない。`create_job` はローカルのキュー (`queue.yaml` / SQLite) に投入
し、`narou web` が起動していればそのキューワーカーが実行する。起動して
いなければジョブは待機のまま残り、次回の起動で処理される (HTTP の v2
API と同じ投入→状態確認のモデル)。`get_job_status` は読むたびに永続化
されたキューの状態を読み直すので、別プロセスで実行・完了したジョブの
結果も確認できる。

```json
{
  "mcpServers": {
    "narou": {
      "command": "narou_rs_mcp"
    }
  }
}
```

## 実装

| 場所 | 内容 |
|---|---|
| `src/application/external_api.rs` | 一覧・目次・本文の仕様と JSON / JSON Lines / XML の描画 (native / Worker 共通) |
| `src/application/mcp.rs` | MCP の JSON-RPC とツール |
| `src/application/job_status.rs` | v2 ジョブ API の wire 型と `ExternalJobService` ポート (HTTP / MCP 共通) |
| `src/native/external_jobs.rs` | native の `ExternalJobService` アダプタ (キュー。stdio MCP は observer モード) |
| `worker_entry/src/external_jobs.rs` | Worker の `ExternalJobService` アダプタ (D1 台帳) |
| `src/application/api_tokens.rs` | Bearer トークンの保存と管理 |
| `src/web/external.rs` | native の HTTP 層 |
| `worker_entry/src/webui/external.rs` | Worker の HTTP 層 |
| `src/bin/mcp.rs` | stdIO 版 MCP (`narou_rs_mcp`) |
