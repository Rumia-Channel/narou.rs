# narou_rs

narou_rs は、日本の Web 小説を取得・管理・変換する CLI / Web UI ツールです。
外部から観測できる挙動、設定ファイル、YAML、出力形式について [narou.rb](https://github.com/whiteleaf7/narou) との互換性を重視しつつ、Rust で保守しやすく安全に実装しています。

この README では、導入方法、基本操作、主な注意点をまとめます。

## ドキュメント案内

- **[便利機能・隠れ機能まとめ（FEATURES.md）](FEATURES.md)** — Windows タスクトレイ常駐（`--hide-console`）、MCP / 外部公開 API、バーチャル小説、作者トラッキング、非表示管理、Web UI ショートカットなど、独自機能を用途別にまとめています。
- **[変更履歴（VERSION.md）](VERSION.md)** — 各バージョンの主な変更点。
- **[コマンド仕様（COMMANDS.md）](COMMANDS.md)** — すべてのコマンド・オプションの互換性仕様。
- **[Web UI 仕様（WEBUI.md）](WEBUI.md)** — Web UI の画面・API・設定項目の詳細。
- **[Native Server 運用ガイド](docs/native-server-operations.md)** — セルフホスト / Rootless Podman / systemd Quadlet / 任意の Cloudflare Tunnel でのヘッドレス運用、ヘルスチェック、S3 バックエンド、D1 からの移行、バックアップの入口。
- **[Quadlet サンプル](deploy/examples/quadlet/README.md)** — 汎用の `narou-rs.container` / `.volume` / 環境変数サンプル。本番固有のインフラ設定は含めず、利用者またはインフラ管理リポジトリで管理します。
- **[Native Server 設計と互換性](docs/native-server-vps.md)** / **[S3 バックエンド](docs/native-s3-backend.md)** / **[D1 → SQLite 移行](docs/d1-to-sqlite-migration.md)** / **[コンテナ](docs/container.md)** / **[GHCR](docs/ghcr.md)**

## 謝辞

このソフトウェアは [whiteleaf氏](https://github.com/whiteleaf7) が作成した [narou.rb](https://github.com/whiteleaf7/narou) および [ponpon.USA氏](https://github.com/ponponusa) の [フォーク版](https://github.com/ponponusa/narou-mod) をベースに作成されています。

素晴らしいソフトウェアを開発していただいたお二方に感謝いたします。

## できること

- Web 小説のダウンロード、更新、変換
- なろう・R18 なろう・カクヨムのシリーズ / コレクション URL からの一括登録
- `.narou/` 配下の管理データと設定の読み書き
- `webnovel/*.yaml` によるサイト定義ベースの取得
- 端末向け出力、メール送信、差分確認、バックアップ
- ブラウザから操作できる Web UI（Windows のタスクトレイ常駐、ブックマークレット、ショートカット対応）
- `narou_rs` 独自の拡張機能（バーチャル小説、作者トラッキング、非表示管理、ZIP 持ち出し・取り込み、外部公開 API / MCP 連携など → [FEATURES.md](FEATURES.md)）

## 対応サイト

小説家になろうを含めて、下記のサイトに対応しています。

- 小説家になろう http://syosetu.com/
- ノクターンノベルズ http://noc.syosetu.com/
- ムーンライトノベルズ http://mnlt.syosetu.com/
- ミッドナイトノベルズ http://mid.syosetu.com/
- ハーメルン https://syosetu.org/ （R18 作品の https://h.syosetu.org/ も同一サイトとして対応）
- Arcadia http://www.mai-net.net/
- 暁 http://www.akatsuki-novels.com/
- カクヨム https://kakuyomu.jp/
- Pixiv https://www.pixiv.net/ （小説・小説シリーズ・イラスト / 漫画・漫画シリーズ）
- アルファポリス https://www.alphapolis.co.jp/ （公開小説・各話 URL・作者一覧）
- ノベルアップ＋ https://novelup.plus/

アルファポリスは作品トップの目次順・章構造を保ち、無料公開・レンタル済みの話を取得します。未レンタル話が混ざっていても作品全体を非公開扱いにせず、取得範囲を警告して閲覧可能な部分を保存します。各章の最初に閲覧できる話へ章名を付け、全話が閲覧不可の章は出力しません。作者一覧のページ送りにも対応します。電子書籍特典や CAPTCHA は本文として保存せずエラーにします。R18 作品にも既存の `over18` 設定を適用し、R18 表記だけでログイン必須とは判断しません。

## セットアップ

セットアップ方法は 2 つあります。通常利用では Release 版を使ってください。Rust 環境があり、自分でビルドしたい場合はリポジトリから実行できます。

### 1. Release からダウンロードして使う

[GitHub Releases](https://github.com/Rumia-Channel/narou.rs/releases) から利用環境に合う配布 zip をダウンロードし、任意の場所に展開してください。

配布 zip はプラットフォームごとに **GPL 版**（AozoraEpub3_Lite 組み込み）と **通常版**（外部 AozoraEpub3）の 2 種類があります。`narou_rs_win_x64-GPL.zip` のように `-GPL` が付くのが GPL 版、付かないのが通常版です。

- **GPL 版**: EPUB 変換エンジン（AozoraEpub3_Lite）を内蔵しており、外部ツールなしで EPUB 変換を行えます（配布物全体が GPL-3.0 の扱いになります）。
- **通常版**: BSD-2-Clause で配布されます。EPUB 変換を行うには別途 AozoraEpub3 が必要です。

なお、Cloudflare Workers 連携時のブラウザ EPUB 生成機能は、Web UI の「環境設定」→「Global」タブの `convert.browser-epub` で ON/OFF できます（既定 ON。対応エンジンは GPL 版のみ同梱）。

配布 zip は `narou/` フォルダをルートに持つ構成です。実行に必要なファイルはその中にまとまっています。

```text
narou/
  narou_rs(.exe)
  narou_rs_updater(.exe).new
  narou_rs_backup(.exe)
  narou_rs_login(.exe)
  narou_rs_mcp(.exe)
  webnovel/
  preset/
  LICENSE
  README.md
  Third-Party-License.md
  commitversion
```

`narou_rs` は、実行ファイルの近くにある `webnovel/`、`preset/`、`commitversion` を参照します。これらを分離しないでください。

`preset/` には EPUB 変換の設定が入っています。同梱されているのは既定値（`AozoraEpub3.ini.default` / `custom_chuki_tag.txt.default`）だけで、利用者が編集する設定は別の名前（`AozoraEpub3.ini` / `custom_chuki_tag.txt`）で同じフォルダに作ります。編集したいときは既定値をコピーしてください（例: `Copy-Item preset\AozoraEpub3.ini.default preset\AozoraEpub3.ini`）。利用者が作った設定は配布物に含まれないため、セルフアップデートで書き換わらず内容が残ります。設定の優先順位は「ユーザー設定 → 同梱の既定値」です。

Windows 版の zip に含まれる実行ファイル（`narou_rs.exe`、`narou_rs_updater.exe.new`、`narou_rs_backup.exe`、`narou_rs_login.exe`、`narou_rs_mcp.exe`）は Authenticode 署名済みです。署名のないバイナリはパッケージング時に検出して処理を中断するため、リリース zip に未署名の実行ファイルが含まれることはありません。

どちらの版も zip の展開後の手順は同じです。`self-update.variant` は今後のセルフアップデートで取得する版を決める設定で、実行中のバイナリは切り替わりません。Web UI の「環境設定」→「Global」タブで選ぶか、`narou_rs setting self-update.variant=gpl` または `narou_rs setting self-update.variant=standard` で変更できます。

Windows では、展開した `narou/` を `Path` に追加してから、小説を管理したいフォルダで `narou_rs init` を実行します。`$narouDir` は自分が zip を展開した `narou/` フォルダ、`$novelDir` は小説を管理したいフォルダに置き換えてください。

```powershell
$narouDir = "C:\Users\your-name\Downloads\narou"
$novelDir = "C:\Users\your-name\Documents\narou-novels"
$narouPath = (Resolve-Path $narouDir).Path
$currentPath = [Environment]::GetEnvironmentVariable("Path", "User")
[Environment]::SetEnvironmentVariable("Path", "$currentPath;$narouPath", "User")
```

`Path` の変更を反映するため、PowerShell を開き直してください。その後、小説を管理したいフォルダに移動して初期化します。

```powershell
New-Item -ItemType Directory -Force -Path $novelDir
Set-Location $novelDir
narou_rs init
```

Linux / macOS でも、展開した `narou/` を `PATH` に追加してから、小説を管理したいディレクトリで `narou_rs init` を実行します。`/absolute/path/to/narou` は展開した `narou/` の絶対パス、`~/narou-novels` は小説を管理したいディレクトリに置き換えてください。

```bash
echo 'export PATH="$PATH:/absolute/path/to/narou"' >> ~/.bashrc
source ~/.bashrc
mkdir -p ~/narou-novels
cd ~/narou-novels
narou_rs init
```

Windows 向けの配布バイナリで `VCRUNTIME140.dll` が見つからない場合は、Microsoft 公式の [最新の Visual C++ 再配布可能パッケージ](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist) から **Visual C++ v14 Redistributable (x64)** をインストールしてください。

Linux 向けの配布バイナリは GitHub Actions の Ubuntu 24.04 上で `*-unknown-linux-gnu` ターゲットとしてビルドしています。古い glibc の環境では `GLIBC_2.xx not found` のようなエラーで起動できない場合があるため、その場合は利用環境上で `cargo build --release` して実行してください。

### 2. リポジトリを clone して Rust で実行する

Rust のビルド環境を用意し、リポジトリを clone してからビルドします。

```powershell
$workDir = "C:\Users\your-name\Documents"
Set-Location $workDir
git clone https://github.com/Rumia-Channel/narou.rs.git
Set-Location .\narou.rs
cargo build
cargo run -- init
```

Release と同じ構成の `narou/` フォルダをリポジトリ直下に作る場合は、`cargo local-build` を使います。

```powershell
cargo local-build         # 通常版
cargo local-build --gpl   # GPL 版（AozoraEpub3_Lite 組み込み）
```

`cargo local-build` は GitHub Actions の release と同じ構成の `narou/` フォルダを作成します。release ビルドした `narou_rs(.exe)`、`narou_rs_updater(.exe).new`、`narou_rs_backup(.exe)`、`narou_rs_login(.exe)`、`narou_rs_mcp(.exe)`、`webnovel/`、`preset/`、`LICENSE`、`README.md`、`Third-Party-License.md`、`commitversion` を `narou/` に配置します。

通常版・GPL 版のいずれも、ブラウザ転送用の `transfer_wasm` をビルドするため、Rust の `wasm32-unknown-unknown` ターゲット、`wasm-bindgen-cli`、および Node.js が必要です。

未指定の場合は通常版をビルドし、コピーレフト条項を含まない `Third-Party-License-non-GPL.md` を `Third-Party-License.md` として同梱します。`--gpl` を指定すると本体に AozoraEpub3_Lite とブラウザ EPUB 変換エンジンを同梱し、GPL 版の `Third-Party-License.md` を配置します。いずれの場合も同じ `narou/` フォルダを再生成し、`--locked` や `--target <triple>` と併用できます。

作成された `narou/` は Release 版と同様に `Path` に追加し、小説を管理したいフォルダで `narou_rs init` を実行してください（※ `narou/` の中を作業ディレクトリにはしないでください）。

初期化時に AozoraEpub3 の場所も指定する場合は、次のように実行します。

```powershell
$aozoraDir = "C:\Users\your-name\Documents\AozoraEpub3"
cargo run -- init -p $aozoraDir -l 1.8
```

## 初期化後のディレクトリ

`narou_rs init` を実行すると、作業ディレクトリに主に以下を作成します。

```text
.narou/                  ローカル設定、キュー、タグ色、ログイン Cookie など
小説データ/             ダウンロードした小説データ
webnovel/               ユーザー編集用のサイト定義 YAML
```

あわせて、ホームディレクトリ側の `~/.narousetting/global_setting.yaml` をグローバル設定として使います。

## 基本操作

Release 版や `cargo local-build` で作った `narou/` を使う場合は、`narou_rs` コマンドで操作します。

```powershell
narou_rs init
narou_rs download "https://ncode.syosetu.com/n9669bk/"
narou_rs update
narou_rs convert 1
narou_rs web
```

リポジトリから直接実行する場合は、`narou_rs` の代わりに `cargo run --` を使います。例: `cargo run -- download "https://ncode.syosetu.com/n9669bk/"`。

## 主要コマンド

| コマンド | 主な用途 |
| --- | --- |
| `init` | 作業ディレクトリの初期化、AozoraEpub3 設定 |
| `download` | 新規ダウンロード |
| `update` | 既存小説の更新 |
| `convert` | テキスト変換、端末向け出力 |
| `list` | 登録小説の一覧表示 |
| `tag` | タグの追加、削除、色設定 |
| `freeze` | 更新対象からの除外、再開 |
| `remove` | 小説情報または保存ファイルの削除 |
| `setting` | 設定値の参照、変更、削除 |
| `diff` | raw データや本文差分の確認・履歴復元 |
| `send` | 端末向け送信 |
| `mail` | メール送信 |
| `web` | Web UI の起動 |
| `backup` | バックアップ作成 |
| `clean` | 孤立データや不要データの掃除 |
| `folder` | 保存フォルダを開く |
| `browser` | 掲載ページや感想ページを開く |
| `alias` | 別名の登録、削除、一覧 |
| `inspect` | 変換時の調査ログ確認 |
| `csv` | CSV export / import |
| `log` | ログ表示 |
| `trace` | panic 時のトレース表示 |
| `help` | ヘルプ表示 |
| `version` | バージョン情報表示 |
| `author` | 作者ページの継続追跡（Rust 拡張） |
| `hidden` | 作品・タグ・作者・サイトの非表示管理（Rust 拡張） |
| `virtual` | 複数作品を 1 つにまとめるバーチャル小説（Rust 拡張） |
| `epub-order` | EPUB 出力時の話順変更（Rust 拡張） |
| `export` / `import` | ポータブル ZIP での作品持ち出し・取り込み（Rust 拡張） |
| `login` | ログイン Cookie の取り込み・管理（Rust 拡張） |
| `illust` | 挿絵キャッシュのメンテナンス（Rust 拡張） |
| `db` | SQLite 管理データと本文データの保守（`verify` / `export-yaml` / `vacuum` / `repair-freeze` / `repair-sections`。Rust 拡張） |
| `api` | 外部公開 API の Bearer トークン管理（Rust 拡張） |

コマンドは narou.rb と同じ短縮規則（先頭 1〜2 文字）で呼べます。`w` / `we` は `web`、`s` / `se` は `setting` に解決されます。

すべてのコマンド仕様は [COMMANDS.md](COMMANDS.md)、独自機能の活用例は [FEATURES.md](FEATURES.md) にまとめています。

## よく使う例

### ダウンロード

```powershell
narou_rs download "https://ncode.syosetu.com/n9669bk/"
narou_rs download "https://ncode.syosetu.com/s3795b/"
narou_rs download "https://kakuyomu.jp/users/bottyan_1129/collections/16816452219618293895"
narou_rs download n9669bk
narou_rs download tag:未読
```

### 更新

```powershell
narou_rs update
narou_rs update 1 2 3
narou_rs update --gl
```

### 変換

```powershell
narou_rs convert 1
narou_rs convert 1 --inspect
narou_rs convert .\input.txt --enc shift_jis
```

### Web UI

```powershell
narou_rs web
narou_rs web --port 8888 --no-browser
narou_rs web --hide-console               # Windows でコンソールを出さずにタスクトレイ常駐
```

ブックマークレットやキーボードショートカット、タグ整理、常駐運用の詳細は [FEATURES.md](FEATURES.md) を参照してください。

### 外部公開 API と MCP

外部ツール（表生成・自動化・LLM など）からライブラリの読み取りと、API v2 の取得・更新ジョブの投入・状態確認ができます。MCP は HTTP 版（`POST /api/v1/mcp`・`POST /api/v2/mcp`）とローカルの標準入出力（stdio）版（`narou_rs_mcp`、`narou_rs web` 不要）の両方に対応しています。

```powershell
# Bearer トークンを作成・確認（Web UI の「環境設定」→「外部API」タブからも管理可能）
narou_rs api create 表生成
narou_rs api list

# 一覧・目次・本文を取得（format=json / jsonl / xml が選べる）
curl -H "Authorization: Bearer <token>" "http://127.0.0.1:8888/api/v1/novels?limit=20&format=jsonl"
```

MCP の設定例やエンドポイント一覧、ブラウザ連携用 `/api/read/v1` の詳細は [FEATURES.md](FEATURES.md) および [docs/external-api.md](docs/external-api.md) を参照してください。

### Web 公開時の上級者向け設定

通常の `web` 利用は localhost 前提です。LAN やリバースプロキシ経由で公開する場合は、接続先と認証、許可ホストを確認してください。

```powershell
# LAN から直接アクセスさせたいとき（どちらでも可）
narou_rs setting server-bind=0.0.0.0
narou_rs setting server-bind=192.168.1.10

# reverse proxy 経由の外側 Host / Origin や追加ホストを許可するとき
narou_rs setting server-reverse-proxy.enable=true
narou_rs setting server-add-accepted-hosts=narou.example.com,*.lan.example

# Basic 認証ガードを明示的に外す場合のみ（既定は true）
narou_rs setting server-basic-auth.require-for-external-bind=false
```

- `server-reverse-proxy.enable` と `server-basic-auth.require-for-external-bind` は CLI からのみ変更できます。
- `server-add-accepted-hosts` では `*.example.com` 形式のワイルドカードも利用可能です（最低 2 ラベル: `*.example.com` は可、`*.com` は不可）。
- 自宅 Relay / VPS Relay / Cloudflare Workers / Zero Trust を用いた運用は [FEATURES.md](FEATURES.md) から各ガイドを参照してください。

### ログインが必要な小説

ログインが必要なサイトの小説は、ブラウザで取得したログイン Cookie を保存してからダウンロードします。Cookie の取得は同梱の `narou_rs_login` が担当し、保存した値は `.narou/login.key` の鍵で暗号化されます。1 サイトに複数のログイン Cookie を保存でき、一覧の順に試行されます。

ブラウザと narou_rs が同じマシンにある場合は、ライブラリのフォルダで利用するサイトを選んで実行します。

```powershell
narou_rs_login ncode.syosetu.com
narou_rs_login alphapolis.co.jp --name 本垢
```

Chromium 系ブラウザがログイン URL で開くので、ログインが完了したら Enter キーを押してください。2 段階認証や CAPTCHA もそのままブラウザ上で通過できます。ブラウザが見つからない環境では `--browser <パス>` で指定するか、ブラウザからコピーした Cookie 文字列を直接渡せます。

```powershell
narou_rs_login ncode.syosetu.com --browser "C:\path\to\chrome.exe"
narou_rs_login ncode.syosetu.com --cookie "over18=yes; ses=..."
```

ブラウザのある端末と narou_rs を動かすサーバーが別の場合は、ブラウザ側で書き出しファイルを作って持ち込みます。ライブラリ外で実行した場合は書き出し (`narou_login_export.yaml`) が既定の出力になります。

```powershell
# ブラウザ側（ライブラリ外でも可）
narou_rs_login ncode.syosetu.com --export login.yaml --passphrase <パスフレーズ>

# narou_rs 側（ライブラリのフォルダ）
narou_rs login import login.yaml --passphrase <パスフレーズ>
```

`--passphrase` を付けると書き出しファイルは Argon2id + XChaCha20-Poly1305 で暗号化されます。Web UI の「環境設定」→「ログイン」タブからは、書き出しファイルの取り込みに加えて、ブラウザからコピーした Cookie ヘッダーの直接貼り付け登録にも対応しています。

`narou_rs_login` の主なオプションは以下です。

| オプション | 意味 |
| --- | --- |
| `--cookie <文字列>` | ブラウザを開かず、コピーした Cookie 文字列を保存 |
| `--browser <パス>` | 使用する Chromium 系ブラウザを指定 |
| `--export <ファイル>` | 取得した Cookie を書き出しファイル（YAML）に出力 |
| `--passphrase <パス>` | 書き出しファイルを暗号化（書き出し時は 8 文字以上） |
| `--clear-text` | パスフレーズ指定時でも平文で書き出す |
| `--name <名前>` | 取得したログインに名前を付ける |
| `--profile <DIR>` | 既存のブラウザプロファイルを使う（未指定時は毎回新しい一時プロファイル） |
| `--list` | 保存済みの Cookie を表示（値ではなく名前のみ） |
| `--clear` | 指定サイトの Cookie を削除 |
| `--port <ポート>` | ブラウザのリモートデバッグポート（既定 0 = 自動検出。`DevToolsActivePort` を検証して接続） |
| `--timeout <秒>` | ログイン完了を待つ秒数（既定 300） |

保存済みの情報は `narou_rs login` サブコマンドでも管理できます。

```powershell
narou_rs login list                                       # 一覧 (値は伏せて表示)
narou_rs login import login.yaml --name 本垢              # 名前を付けて取り込み
narou_rs login rename <サイト> 1 本垢                      # 保存済みログインの名前を変更
narou_rs login order <サイト> 2,1                          # 全件を指定して試行順を入れ替え
narou_rs login export login.yaml --passphrase P           # 書き出し
narou_rs login import login.yaml --replace                # 取り込みに無いサイトを削除
narou_rs login clear <サイト>                              # 1 サイト分を削除
narou_rs login clear <サイト> --index 1                    # そのサイトの 1 件だけ削除
narou_rs login clear                                      # すべて削除
```

※ CLI の `login set` / `login add` コマンドは廃止されました。資格情報の登録には、`narou_rs_login`、書き出しファイルの取り込み、または Web UI の「環境設定」→「ログイン」タブでの Cookie ヘッダー直接貼り付け登録をご利用ください。

複数のログイン Cookie は一覧の順に試行され、成功した資格情報は小説レコードに記憶されるため、同じ小説の次回以降は最初のリクエストからその Cookie が使われます。

保存した Cookie は、ダウンロード時に 404 またはサイト定義の `login_pattern` に一致するログイン壁が返った場合に自動で使われます。`webnovel/*.yaml` に `login_url`（`narou_rs_login` が開く URL）と `login_pattern`（ログイン壁を検出する正規表現）を定義すると、サイトごとの挙動を調整できます。

アルファポリスの Cookie は親ドメインと `www` を同一のログインとしてまとめ、無関係な他の `*.co.jp` ドメインは含めません。未レンタル話が含まれる場合は保存済みのログインを試行し、閲覧可能な話数が増加した場合に採用します。閲覧権が付与されていない場合でも無料公開分は取得可能で、後からレンタルした話は `narou_rs update <登録ID>` で追加取得できます。権利失効などで保存済みの話が目次から欠落した場合は、既存データを保護して更新を見送ります。※ 電子書籍特典には未対応です。

#### カクヨムネクスト

無料公開されている話はログインなしで取得できます。有料部分まで取得する場合は、有効な閲覧権を持つアカウントの Cookie を保存します。作品 URL を `narou_rs_login` に渡すと、保存後にその作品の閲覧制限も確認します。

```powershell
# 有料部分の閲覧権を持つアカウントを使う場合
narou_rs_login https://kakuyomu.jp/works/2912051601247823656 --name NEXT
narou_rs download https://kakuyomu.jp/works/2912051601247823656
```

目次に閲覧できない有料話があれば、保存済みのログインを順に試します。ログインだけでは有料部分を読めない場合があり、制限が残ると「現在閲覧できる N 話のみ」の警告を出して無料分を取得します。無料分を先に登録した作品は、Cookie 保存後に `narou_rs update <登録ID>` で追加分を取得できます。本文の代わりに返された作品トップは空本文として保存しません。通常の公開作品には Cookie を送りません。

現在の部分一覧に以前保存した話が含まれない場合は、強制指定でも既存データを保持して更新を見送ります。閲覧制限を話の削除や作品の非公開と取り違えず、保存済みの有料部分を無料分で置き換えません。閲覧できる話が 0 件の場合も空の小説として登録しません。

## グローバルオプション

主なグローバルオプションは以下です。

| オプション | 意味 |
| --- | --- |
| `--no-color` | カラー表示を無効化 |
| `--multiple` | 複数引数を区切り文字で展開 |
| `--time` | 実行時間を表示 |
| `--backtrace` | エラー時に詳細を表示 |
| `--user-agent <UA>` | User-Agent を明示指定 |
| `-h`, `--help` | ヘルプ表示 |
| `-v`, `--version` | バージョン表示 |

`default_args.<command>` や `force.*` などの設定も [narou.rb](https://github.com/whiteleaf7/narou) 互換を意識して扱います。

## 動作上の要点

- 作業ディレクトリ単位で `.narou/` を持つ設計です。`download`、`update`、`convert` などは基本的に初期化済みディレクトリで実行してください。
- サイトごとの取得・抽出ルールは `webnovel/*.yaml` を使います。ユーザーがこの YAML を編集すると、挙動もそれに追従します。
- 全作品を `小説` または `漫画` に分類し、通常タグと別の項目に保存します。サイト定義の `work_type_rules:` と `preprocess:` DSL で判定を変更でき、条件が無い場合は小説です。Pixiv の `a` / `c` は漫画扱い（単体イラスト・うごイラを含む）です。編集不可の属性タグとして表示・検索する機能は既定 OFF で、Web UI のタグメニューまたは `narou_rs setting tag.attributes-enabled=true` で有効にできます。ON 時の個別表示は `tag.show-novel`（既定 false）と `tag.show-manga`（既定 true）で切り替えます。OFF 中も分類は保持されます。定義例と既存データの扱いは [コマンド一覧](COMMANDS.md) を参照してください。
- 保存データや設定ファイルは [narou.rb](https://github.com/whiteleaf7/narou) 互換の YAML / ディレクトリ構成を重視しています。
- Pixiv は本文・目次・作品情報を `/ajax/*` の JSON から取得します（`webnovel/www.pixiv.net.yaml`）。挿絵（`[pixivimage:]` / `[uploadedimage:]`）は画像 URL を追加 API から解決して `挿絵/` に取り込みます。ログイン限定作品やログインでしか全部見えない作品一覧は、保存したログイン Cookie を順に試して再取得します。
- Pixiv のイラスト・漫画（`/artworks/A`）と漫画シリーズ（`/user/U/series/S`）も扱えます。イラストは 1 話・本文がページ画像のみの作品として、漫画シリーズは各作品を 1 話とする連載として登録し、画像は `挿絵/` に取り込みます。うごイラ（フレーム集約 ZIP）は自動で APNG に変換して取り込みます。R18 作品はログインしていないと一覧に表示されないため、R18 作品を含むシリーズは事前に `narou_rs_login` で Cookie を保存してください。
- 変換結果は青空文庫向け整形を基準にし、設定や device 指定に応じて追加出力を行います。
- `update` は最新話掲載日の事前確認（`--gl`）、更新前の差分保存、同日改稿の本文比較（`update.strong`）、凍結作品の更新除外などの挙動を持ちます。
- `web` は localhost 利用を基本にしています。ローカル以外で公開する場合は認証設定を行ってください。
- Windows では `narou_rs web --hide-console` でコンソールを出さずに起動し、タスクトレイから `終了` / `再起動` を選べます。

## 注意点

- `narou_rs init` 前に多くのコマンドを実行しても、初期化を促す表示になります。
- `webnovel/*.yaml` を Rust 側のハードコードより優先する方針です。サイト追従が必要な場合は、まず YAML の更新を検討してください。
- 配布物を移動するときは、実行ファイルだけでなく `webnovel/` と `preset/` も一緒に配置してください。
- `send`、`mail`、AozoraEpub3 連携は、端末や SMTP の実環境設定が前提です。
- `mail` 機能と Kindle / Kobo などの実機送信は、開発者の手元に実機端末がないため十分な実地確認ができていません。動作確認や不具合報告、再現情報、修正提案にご協力いただけますと幸いです。
- 管理データの保存形式は既定で従来どおりの YAML / ファイル構成です。SQLite 管理はオプトインで、Web UI の初回ツアーか `.narou/storage-backend`（`sqlite` / `yaml`）で切り替えます。`narou_rs db verify` / `export-yaml` / `vacuum` で SQLite 側を保守できます。
- 新機能ツアーは Web UI 起動時に、まだ見ていないバージョンの項目だけを表示します。表示メニューの「新機能ツアーを表示」から全項目を再表示でき、「以降新機能ツアーは表示しない」で自動表示を止められます。既読バージョンと表示設定はライブラリのローカル設定に保存されます。

## 開発用コマンド

```powershell
cargo build
cargo test
cargo check
```

この 3 つで、通常のビルド、テスト、型検査を確認できます。
