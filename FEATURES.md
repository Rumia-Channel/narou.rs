# narou_rs 便利機能・隠れ機能まとめ

`narou_rs` には、`narou.rb` 互換の基本機能に加えて、日常の運用や整理・外部連携を楽にする独自機能が多数入っています。このページでは `README.md` や各仕様書の中に埋もれがちな便利機能を、やりたいこと別にまとめています。

詳しいコマンド仕様は [COMMANDS.md](COMMANDS.md)、Web UI の細かな仕様は [WEBUI.md](WEBUI.md) もあわせて参照してください。

## やりたいこと別クイックガイド

| やりたいこと | 使う機能・コマンド | 主な利用場所 |
|---|---|---|
| Windows で黒い画面を出さずに常駐させたい | `narou_rs web --hide-console` | CLI (Windows) |
| Claude などの LLM から蔵書を検索・閲覧したい | `narou_rs_mcp` / `POST /api/v1/mcp` | MCP / CLI / Web |
| 外部スクリプトや自作リーダーから蔵書を読みたい | `/api/v1` / `/api/read/v1` (`narou_rs api`) | HTTP API |
| 複数の短編・シリーズを 1 冊の EPUB にまとめたい | バーチャル小説 (`narou_rs virtual`) | CLI / Web UI |
| 好きな作者の新作を自動で追いかけたい | 作者トラッキング (`narou_rs author`) | CLI / Web UI |
| 特定の作品・タグ・作者・サイトを一覧から隠したい | 非表示管理 (`narou_rs hidden`) | CLI / Web UI |
| ブラウザで開いている小説をすぐ登録したい | ブックマークレット (`/bookmarklet`) | Web UI |
| 増えすぎたタグを整理・固定したい | お気に入りタグ / 並び順 / 属性タグ | Web UI / 設定 |
| 作品を別の PC や環境へ丸ごと移したい | `narou_rs export` / `narou_rs import` | CLI |
| 過去バージョンの本文に戻したい・一部だけ戻したい | `narou_rs diff --history` / `--restore` / `--merge-from` | CLI / Web UI (SQLite) |
| ブラウザのないサーバーでログイン限定作品を取りたい | `narou_rs_login --export` + `narou_rs login import` | CLI / Web UI |

## Windows での常駐・運用を快適にする機能

### コンソールを出さずにタスクトレイ常駐 (`--hide-console`)

Windows では `--hide-console` を付けて Web UI を起動すると、コンソールウィンドウを表示せずにタスクトレイへ常駐できます。

```powershell
# タスクトレイに常駐して起動（ブラウザは自動で開く）
narou_rs web --hide-console

# ブラウザも開かずに静かに常駐（スタートアップ登録向け）
narou_rs web --hide-console --no-browser
```

- タスクトレイアイコンの右クリックメニューから **「終了」** や **「再起動」** を実行できます。
- Web UI からのサーバー再起動やセルフアップデート時も `--hide-console` の状態が引き継がれ、子プロセスが余計なコンソールウィンドウを開きません。
- Windows 専用オプションです（他の OS では警告を出して通常起動します）。

### 異サイト並列ダウンロードと自動リトライ

複数の小説サイトをまたいで更新するとき、異なるドメイン同士を並列で取得したり、一時的な通信エラーを自動で再試行したりできます。

```powershell
# 異なるドメインの並列更新数を調整
narou_rs setting update.max-parallel-domains=3

# 失敗したジョブの自動リトライ間隔を設定
narou_rs setting queue.retry-backoff=...
```

- 同一サイトへの連続アクセス負荷はサイト側の待機ルールで制御されるため、別サイトの作品だけを効率よく並列取得できます。
- 失敗したジョブはキュー上で自動的に再投入され、Web UI にもリトライ状況が通知されます。

### セルフアップデートのエディション選択

Web UI や自動更新で取得するバイナリの種類を、`self-update.variant` で通常版・non-GPL 版から選択できます。Linux サーバー上で systemd サービスとして動かしている場合の自動更新手順は [docs/systemd-self-update.md](https://www.google.com/search?q=docs/systemd-self-update.md) にまとまっています。

## 外部連携：MCP サーバー & 外部公開 API

外部のツール（表計算・自動化スクリプト・LLM・自作リーダーなど）から、ライブラリの読み取りと、API v2 の取得・更新ジョブの投入・状態確認ができます。仕様の詳細は [docs/external-api.md](https://www.google.com/search?q=docs/external-api.md) を参照してください。

### LLM からローカル蔵書を読む（MCP サーバー）

MCP (Model Context Protocol) に対応したクライアント（Claude Desktop など）から、ダウンロード済みの作品一覧・目次・本文・タグを直接参照できます。

- **ローカル stdIO 版 (`narou_rs_mcp`)**: ローカルライブラリを直接読むため、**`narou_rs web` を起動していなくても動作します**。
- **HTTP 版 (`POST /api/v1/mcp`)**: JSON-RPC 2.0 経由で、リモート環境や Cloudflare Workers 上のライブラリにも接続できます。

ローカル stdIO 版の設定例:

```json
{
  "mcpServers": {
    "narou": {
      "command": "narou_rs_mcp"
    }
  }
}
```

MCP で利用できるツール:

| ツール名 | 主な引数 | 内容 |
|---|---|---|
| `list_novels` | 一覧の絞り込み条件 + `format` | 作品一覧を取得（JSON / JSON Lines / XML） |
| `get_novel` | `id` | 指定した作品 1 件のメタデータを取得 |
| `get_novel_toc` | `id` | 指定した作品の目次を取得 |
| `get_novel_section` | `id`, `key` | 指定した 1 話の本文を取得 |
| `list_tags` | なし | ライブラリ内のタグ一覧を取得 |
| `create_job` | `kind` (`download` / `update`), `targets`, `force` | 取得・更新ジョブを投入（`POST /api/v2/jobs` と同じ）。stdIO 版では `narou_rs web` のキューワーカーが実行し、未起動なら待機のまま残ります |
| `get_job_status` | `job_id` | 投入したジョブの状態・進捗・作品ごとの結果を取得（`GET /api/v2/jobs/{id}` と同じ） |

### スクリプト・自動化向けの読み取り専用 HTTP API (`/api/v1`)

Bearer トークンを発行するだけで、Web UI の認証とは独立して読み取り専用 API を叩けます。出力形式は `format=json` / `jsonl` / `xml` から選べます。

```powershell
# Bearer トークンを作成（Web UI「環境設定 → 外部API」からも作成可能）
narou_rs api create 表生成
narou_rs api list

# JSON Lines 形式で一覧を取得
curl -H "Authorization: Bearer <token>" "http://127.0.0.1:8888/api/v1/novels?limit=20&format=jsonl"
curl -H "Authorization: Bearer <token>" "http://127.0.0.1:8888/api/v1/novels/1/toc"
curl -H "Authorization: Bearer <token>" "http://127.0.0.1:8888/api/v1/novels/1/sections/1"
```

### ブラウザ連携リーダー向け API (`/api/read/v1`)

別の Web アプリ（ブラウザ上のリーダーなど）から、既存の `narou_rs` ログインセッションをそのまま使って作品一覧・EPUB・お気に入りタグを取得できる専用入口です。トークンをクライアントへ渡す必要がありません。

- 利用するにはグローバル設定 `external-api.allowed-origins` に接続元 Origin をカンマ区切りで登録します（例: `http://127.0.0.1:8080`）。
- 対応エンドポイント: `/api/read/v1/novels`、`/api/read/v1/novels/{id}`、`/api/read/v1/novels/{id}/epub`、`/api/read/v1/favorite-tags`。

## ライブラリ整理の独自機能

### バーチャル小説（複数作品を 1 冊にまとめる）

シリーズものの短編集や複数に分かれた作品を、1 つの仮想的な作品（Nコード `vs_<ID>`）としてまとめて管理・EPUB 化できます。詳細は [docs/v0.5.0-virtual-novels.md](https://www.google.com/search?q=docs/v0.5.0-virtual-novels.md) を参照してください。

```powershell
# 作品 ID 1, 2, 3 を 1 つのバーチャル小説にまとめる
narou_rs virtual add --title "シリーズまとめ" --author "作者名" --site カクヨム 1 2 3

# 一覧確認と結合順の変更
narou_rs virtual list
narou_rs virtual order vs_1 2,1,3
```

- Web UI からも、作品を選択して「バーチャル小説にまとめる」「既存のバーチャル小説へ追加」「登録順の変更」「変換」「削除」が行えます。
- メンバーになった個別作品は通常の一覧から自動で隠れ、話数・最新話掲載日・タグはまとめて再計算されます。

### 作者トラッキング（新作の自動チェック）

作者ページを登録しておくと、まだライブラリに入っていない新作を自動で検出してダウンロードします。

```powershell
# 作者ページを追跡対象に追加
narou_rs author add https://mypage.syosetu.com/2842627/

# 登録済み作者の一覧確認
narou_rs author list

# 追加予定の作品だけを確認（ダウンロードしない）
narou_rs author check --dry-run

# 追跡を解除（取得済みの作品は消えません）
narou_rs author remove 1
```

- 対象を省略した `narou_rs update` の後段や、定期更新のタイミングで自動的に新作をチェックします。
- Web UI の **「環境設定 → 作者」** タブからも登録・解除・今すぐ確認が可能です（即時保存）。
- 通常のダウンロード欄に作者 URL を入れた場合は「その時点の作品を一括取得するだけ」で、継続追跡にはなりません。追い続けたい場合は `author add` または作者タブから登録してください。

### 作品・タグ・作者・サイトの非表示管理 (`hidden`)

ライブラリから消さずに、一覧表示だけスッキリさせたいときに使えます。非表示にしても、更新・変換・バックアップなどの内部処理は通常通り対象になります。

```powershell
# 作品 ID・タグ・作者・サイト単位で非表示にする
narou_rs hidden add 123 --tag 秘密
narou_rs hidden add --site kakuyomu.jp

# 現在の非表示ルール一覧
narou_rs hidden list

# 非表示の作品も含めて一覧表示する
narou_rs list --show-hidden
```

- Web UI では、一覧上部の「非表示も表示」、作品行の右クリックメニュー、オプションメニューの「非表示設定...」から切り替えられます。

### SQLite 版のバージョン履歴・復元・部分マージ (`diff`)

SQLite バックエンドを有効にしている場合、`convert` 実行時に自動でスナップショット履歴が残ります。過去の改稿前バージョンを確認したり、特定の話だけを戻したりできます。

```powershell
# 作品のバージョン履歴を一覧表示
narou_rs diff 1 --history

# 指定バージョンの差分を表示
narou_rs diff 1 --show <バージョンID>

# 指定バージョンの状態へ丸ごと復元
narou_rs diff 1 --restore <バージョンID>

# 指定バージョンから特定の話（例: 3話と5話）だけを作業セットへマージ
narou_rs diff 1 --merge-from <バージョンID> --merge-sections 3,5
```

### 挿絵メンテナンス (`illust`)

壊れた拡張子の修復や孤立ファイルの整理、S3 互換ストレージとの同期など、挿絵まわりの保守コマンドが揃っています。

| サブコマンド | 用途 |
|---|---|
| `narou_rs illust orphan` | 参照されていない孤立挿絵の検出・整理 |
| `narou_rs illust migrate` | 挿絵データの移行 |
| `narou_rs illust fix-ext` | 実体と異なるファイル拡張子の修復 |
| `narou_rs illust rebuild` | 挿絵インデックスの再構築 |
| `narou_rs illust s3-push` / `s3-verify` / `s3-dedup` | ローカルと S3 互換ストレージ間の挿絵同期・検証・重複排除 |

## Web UI の便利機能

### ブックマークレットでワンクリック登録

Web UI の `/bookmarklet` ページを開くと、ブラウザ用のブックマークレットを取得できます。

- 小説ページを開いた状態でブックマークレットを押すと、確認モーダル付きで Web UI が開き、そのままダウンロードキューへ登録できます。
- 従来のクロスオリジン方式ではなく same-origin の確認フローを使うため、セキュリティガード（CSRF / Origin チェック）とも両立します。

### キーボードショートカット（全 12 種）

作品一覧画面ではキーボード操作だけで選択やフィルタリングができます。

| キー | 動作 |
|---|---|
| `Ctrl+A` | 現在表示されている小説をすべて選択 |
| `Shift+A` | すべての小説を選択 |
| `Ctrl+Shift+A` | 選択をすべて解除 |
| `ESC` | モーダル・コンテキストメニューを閉じる → 選択解除 |
| `F5` | テーブルを再読み込み |
| `W` | 小説リストの表示幅を広げる切替 |
| `F` | 凍結中の作品のみ表示 |
| `Shift+F` | 凍結中以外の作品を表示 |
| `S` | シングル選択モード |
| `R` | 範囲選択モード |
| `H` | ハイブリッド選択モード |
| `T` | タグ編集モーダルを開く（作品選択時） |

### タグ管理の強化（お気に入り・並び順・色・属性タグ）

自動付与タグが増えても埋もれないように、4 つの整理機能が用意されています。

- **お気に入りタグ**: タグ編集画面の「★」または作品タグの「☆」で登録すると、検索なしで先頭に常設表示されます。2 件以上あるときはドラッグ＆ドロップで並び替え可能です。
- **タグ一覧の並び順 (`webui.tag-sort-order`)**: メニューと作品一覧のタグ順を `favorites_first`（お気に入り優先・既定）/ `alphabetical` / `count`（使用件数順）/ `registered`（ライブラリ登録順）から選べます。
- **新規タグの既定色 (`webui.new-tag-color`)**: 新しく作られるタグに自動で付く色を設定できます。
- **属性タグ (`小説` / `漫画`)**: 通常タグとは別に作品の種別を自動保持します。「タグ」メニューの「属性タグ機能を使う」または `narou_rs setting tag.attributes-enabled=true` で有効化できます（既定は OFF）。

### テーマ切替・言語切替・新機能ツアー

- **6 種のテーマ**: Cerulean（既定）、Darkly、Readable、Slate、Superhero、United を画面上から切り替えられます（初期値は `webui.theme` で指定可能）。
- **JP / EN 言語切替**: Web UI の表示言語を日本語・英語で切り替えられます。
- **新機能ツアー**: アップデート後に追加された主要機能をモーダルで案内します。後から一覧を見返すこともできます。

## データ移行・ログイン共有・セルフホスト運用

### ポータブル ZIP での作品持ち出し・取り込み (`export` / `import`)

選んだ作品の本文・メタデータ・設定・挿絵を 1 つの ZIP にまとめて、別 PC や別環境へ移行できます。

```powershell
# 作品 ID 1, 2 を ZIP に書き出す（-o 省略時は narou-export-<日時>.zip）
narou_rs export 1 2 -o novels.zip

# 別ライブラリへ取り込む（既定は既存作品をスキップ、--overwrite で上書き）
narou_rs import novels.zip
narou_rs import novels.zip --overwrite
```

- バーチャル小説を指定した場合も、メンバー作品をまとめて同梱し、取り込み先で親子関係を再構築します。
- ZIP 書式の詳細は [docs/transfer-archive-format.md](https://www.google.com/search?q=docs/transfer-archive-format.md) を参照してください。

### 別マシン間でのログイン Cookie 共有 (`narou_rs_login`)

VPS やヘッドレスサーバーなどブラウザを入れにくい環境でも、手元の PC でログインして Cookie だけを安全に持ち込めます。

```powershell
# ブラウザがある PC 側（--passphrase で暗号化書き出し）
narou_rs_login ncode.syosetu.com --export login.yaml --passphrase <パスフレーズ>

# narou_rs を動かすサーバー側（Web UI「環境設定 → ログイン」からも取り込み可能）
narou_rs login import login.yaml --passphrase <パスフレーズ>
```

- 1 サイトに複数アカウントの Cookie を保存でき、登録順に自動で試行されます。

### LAN 公開・リバースプロキシ・Relay / Cloudflare Workers

ローカル専用だけでなく、自宅サーバーやクラウド上で常時運用するための仕組みも用意されています。

- **LAN 公開・リバースプロキシ**: `server-bind`、`server-add-accepted-hosts`（`*.example.com` 形式のワイルドカード対応）、`server-reverse-proxy.enable`（CLI 専用）、外部公開時の Basic 認証強制ガード `server-basic-auth.require-for-external-bind`（既定 `true`）を備えています。
- **自宅 Relay / VPS Relay / Cloudflare Workers / Zero Trust**: 構成ごとの手順は以下のドキュメントにまとまっています。
  - [relay.md](relay.md) / [docs/home-relay.md](https://www.google.com/search?q=docs/home-relay.md) / [docs/vps-relay.md](https://www.google.com/search?q=docs/vps-relay.md)
  - [docs/zero-trust-service-token.md](https://www.google.com/search?q=docs/zero-trust-service-token.md)
  - [docs/cloudflare-workers-migration-plan.md](https://www.google.com/search?q=docs/cloudflare-workers-migration-plan.md)
