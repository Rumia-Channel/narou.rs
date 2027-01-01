# narou.rs コマンド互換性ドキュメント

narou.rb 全 24 コマンドのオプション・挙動と、Rust 側の実装状況・要件を整理する。Rust 拡張の `db`（SQLite 管理 DB 保守）・`illust`（挿絵メンテナンス）・`author`（作者追跡）・`hidden`（非表示設定）・`virtual`（バーチャル小説）・`export` / `import`（小説データ転送）・`login`（ログイン情報管理）・`api`（外部公開 API トークン管理）・`epub-order`（EPUB 話順変更）を含む全 34 コマンドを網羅する。

> 配布バイナリ名は `narou_rs` である。本ドキュメントでは narou.rb 互換仕様の慣例に従い、コマンド例を `narou <command>` と表記する。

---

## 互換性判定方針

- 互換性の対象は、CLI/API の引数・出力・終了コード・エラー、設定/YAML/.narou 配下データ構造、最終生成ファイルなど、外部から観測できる挙動である。
- Rust 側の内部ライブラリ、データ構造、処理順序、アルゴリズムは Ruby 版と同一である必要はない。外部挙動とデータ互換を維持できるなら、Ruby の逐語的移植よりも保守しやすく、安全で、検証しやすい実装を優先する。
- `COMMANDS.md` の ✅/🟡/❌ は Ruby 版の内部手順との一致ではなく、外部挙動の一致度で判定する。ただし外部挙動を把握するため、Ruby 版 `sample/narou/lib/command/*.rb` と周辺実装の細かい確認は必須とする。

---

## 目次

1. [互換性判定方針](#互換性判定方針)
2. [グローバルオプション](#グローバルオプション)
3. [コマンドショートカット](#コマンドショートカット)
4. [実装状況サマリ](#実装状況サマリ)
5. [各コマンドの詳細仕様](#各コマンドの詳細仕様)
6. [設定型定義参照](#設定型定義参照)

---

## グローバルオプション

全コマンドの前に処理される。`ARGV` から削除されてからコマンドに渡される。

| オプション | 説明 | Rust 実装 |
|-----------|------|:---------:|
| `--no-color` | カラー表示を無効にする（`global_setting.yaml` の `no-color` も反映） | ✅ |
| `--multiple` | 引数区切りに `,` も使えるようにする（`multiple-delimiter` 設定対応） | ✅ |
| `--time` | 実行時間を表示する | ✅ |
| `--backtrace` | エラー時に詳細バックトレースを表示 | ✅ |
| `--user-agent <UA>` | カスタム User-Agent | ✅ |

**補足**:
- `default_args.<command>` 設定でコマンドごとのデフォルト引数を `local_setting.yaml` に定義可能。CLIフラグがこれを上書きする。 ✅ 実装済
- `-v` / `--version` は `version` コマンドに変換される。`version --more` も受け付ける。 ✅
- `-h` / `--help` は clap ヘルプを表示。 ✅
- 引数なしは `help` コマンドにフォールバック。 ✅
- 【Rust 拡張】0.4.0 未満から 0.4.0 以上へアップデートした後の初回起動時に、ライブラリ全体バックアップ (ライブラリルート全体 = `小説データ/` + `.narou/` + `webnovel/` + その他ユーザー作成ファイル → exe と同じフォルダの `backup/narou-backup-<timestamp>.zip`) を対話プロンプトで提案する。実際の zip 作成は同梱サブ実行ファイル `narou_rs_backup` が行い、保存先はプロンプトで変更できる。保存先がライブラリ内にある場合は対象から除外する。前回起動バージョンは `.narou/last-run-version` に記録。`web`/`help`/`version`・非対話実行・`NAROU_ENV=test` では出さない。容量不足時は警告して既定を「いいえ」にする。Web UI でも `GET/POST /api/library_backup` で同じ提案・作成を行える。

---

## コマンドショートカット

narou.rb はコマンド名の先頭1文字または2文字でコマンドを一意に特定できる。優先度は upstream の `Command::COMMAND_LIST` の並び順で決まり、**先に並ぶコマンドが優先**される。 ✅ 完了

| コマンド | 1文字 | 2文字 | 備考 |
|---------|:-----:|:-----:|------|
| download | `d` | `do` | |
| update | `u` | `up` | |
| list | `l` | `li` | |
| convert | `c` | `co` | `clean` / `csv` より優先 |
| diff | | `di` | |
| setting | `s` | `se` | `send` と衝突するため `s` / `se` は setting |
| alias | `a` | `al` | |
| inspect | `i` | `in` | `init` と衝突するため `i` は inspect |
| send | | | ショートカット無し（`s` / `se` は setting） |
| folder | `f` | `fo` | `freeze` と衝突するため `f` は folder |
| browser | `b` | `br` | `backup` と衝突するため `b` は browser |
| remove | `r` | `re` | |
| freeze | | `fr` | 1文字 `f` は folder |
| tag | `t` | `ta` | |
| web | `w` | `we` | |
| mail | `m` | `ma` | |
| backup | | `ba` | 1文字 `b` は browser |
| csv | | `cs` | |
| clean | | `cl` | |
| log | | `lo` | |
| trace | | `tr` | |
| help | `h` | `he` | |
| version | `v` | `ve` | |
| init | | | ショートカット無し（`i` / `in` は inspect） |
| db（Rust 拡張） | | `db` | narou.rb コマンドのショートカットを奪わない |
| illust（Rust 拡張） | | `il` | 同上 |
| author（Rust 拡張） | | | ショートカット無し（フル名指定。`a` / `al` は `alias`） |
| hidden（Rust 拡張） | | | ショートカット無し（フル名指定。`h` / `he` は `help`） |
| virtual（Rust 拡張） | | | ショートカット無し（フル名指定。`v` / `ve` は `version`） |
| export（Rust 拡張） | | | ショートカット無し（フル名指定） |
| import（Rust 拡張） | | | ショートカット無し（フル名指定。`i` / `in` は `inspect`） |
| login（Rust 拡張） | | | ショートカット無し（フル名指定。`lo` は `log`） |
| api（Rust 拡張） | | | ショートカット無し（フル名指定。`a` は `alias`） |
| epub-order（Rust 拡張） | | | ショートカット無し（フル名指定） |

**注意**: v0.4.0 では `COMMAND_NAMES` の先頭に Rust 拡張の `db` が入っていたため `narou d` が `db` に解決されていた。現在は upstream と同じ並び（Rust 拡張は末尾）で、`d` は `download`。`src/cli.rs` のテストで並び順と主要な解決結果を固定している。

---

## 実装状況サマリ

| コマンド | narou.rb | Rust 完了度 | 備考 |
|---------|:--------:|:-----------:|------|
| `init` | ✅ | ✅ 完了 | AozoraEpub3 設定含め完全 |
| `download` | ✅ | 🟡 部分 | `--mail` と保存フォルダ欠落時の再DL確認まで実装。Pixiv (小説/小説シリーズ/イラスト・漫画/漫画シリーズ)、サイト定義の `headers:`/`min_interval:`、`narou login` のログイン Cookie フォールバックまで対応。`mail` 系の end-to-end は `tests/mail_e2e.rs` で完了済み |
| `update` | ✅ | 🟡 部分 | Ruby版ターゲット解決、freeze.yaml参照、完結タグ同期、`--gl`主要挙動、`update.strong` 相当の同日本文比較、section hash cache 永続化、digest選択肢、差分cache退避、Ctrl+C 中断、ドメイン別並列DL (`update.max-parallel-domains`)、hotentryのcopy/send/mailまでは実装済み。hotentry 周辺の細部が残る |
| `convert` | ✅ | 🟡 部分 | `--output` / `--enc` / テキストファイル入力 / `--inspect` / `convert.inspect` / `--no-open` / `--no-epub` / `--no-mobi` / `--no-strip` / `--make-zip` / `--no-zip` / `--verbose` / `device` 設定反映 / `convert.multi-device` / `convert.copy-to` / `convert.copy-zip-to` / `convert.copy-to-grouping` / `--ignore-default` / `--ignore-force` / `dc:subject` 埋め込み / `調査ログ.txt` 生成、`enable_erase_introduction` / `enable_erase_postscript`、表紙タイトルの `title_date` / 完結装飾反映、Ruby式の auto-indent 判定、保存済み/未保存の挿絵ローカル注記化と保存INFO、`lite` feature の組み込み EPUB エンジン (AozoraEpub3_Lite) フォールバックまでは実装。実機 send 最終確認が残る |
| `list` | ✅ | ✅ 完了 | `limit`, `--latest`, `--gl`, `--reverse`, `--url`, `--kind`, `--site`, `--author`, `--filter`, `--grep`, `--tag`, `--sort-by`, `--echo` と pipe 時ID出力まで実装 |
| `tag` | ✅ | ✅ 完了 | `--add`, `--delete`, `--color`, `--clear`、引数なしタグ一覧、タグ検索、`tag_colors.yaml` 自動色ローテーションと `webui.new-tag-color` 既定色まで実装 |
| `freeze` | ✅ | ✅ 完了 | `--list` / `--on` / `--off`、凍結集合と `frozen` タグの同期、URL/Nコード/alias/tag 解決まで実装 |
| `remove` | ✅ | ✅ 完了 | `--yes`, `--with-file`, `--all-ss`、確認、freeze/lock チェックを実装 |
| `web` | ✅ | 🟡 部分 | API / queue worker (自動リトライ含む) / auto-scheduler に加え、pure JS / pure CSS の分割 frontend、JP/EN 切替、theme/performance/reload 設定反映、「ログイン」設定タブ、`self-update.variant` によるセルフアップデート variant 選択、バージョン別機能ツアー (`/api/feature_tour/*`)、SQLite 移行の opt-in (`/api/storage/mode`) までは実装済み。一覧件数とバーチャル小説一覧を Native／Worker 共通化し、全件取得時の重複 COUNT・バーチャル小説の個別メタデータ取得・タグ色の同値再保存を除去（キャッシュ期間は変更なし、実測は `docs/v0.5.0-architecture.md`）。frontend は全件取得+client-side 描画のため narou.rb 細部 parity は継続中 |
| `setting` | ✅ | ✅ 完了 | 基本読み書き、`--burn`、dynamic `default/force/default_args`、hidden select 値検証、`setting -a` の全変数一覧まで Ruby 互換に揃えた。`self-update.variant` / `narou-compat` など Rust 拡張変数も管理する |
| `diff` | ✅ | ✅ 完了 | 外部 diff ツール、raw データ管理 |
| `send` | ✅ | ✅ 完了 | Kindle/Kobo/Reader 送信、`--without-freeze`、栞 backup/restore、hotentry を実装 |
| `mail` | ✅ | ✅ 完了 | `mail_setting.yaml` bootstrap / 不完全設定 path 表示 / spinner / hotentry / `last_mail_date` 差分送信、Pony寄りの SMTP/TLS オプション受理、添付ファイル名の正規表現置換まで実装。`smtp` 経路は `tests/mail_e2e.rs` の end-to-end テストで sender 側・受信側ヘッダまで自動確認済み |
| `backup` | ✅ | ✅ 完了 | `narou backup`/複数 target、`backup/` 除外、180バイト切り詰めまで対応 |
| `clean` | ✅ | ✅ 完了 | `latest_convert` 既定値、`--all`、`--force`/`--dry-run`、freeze スキップ、`raw/*.txt|*.html` と `本文/*.yaml` の orphan 判定を実装 |
| `illust` | — (Rust 拡張) | ✅ 完了 | `.illustration_cache.yaml` 運用のための `narou illust <sub>`。`orphan`/`migrate`/`fix-ext`/`rebuild` に加え、挿絵を S3 互換ストレージへ写す `s3-push`、突き合わせる `s3-verify`、旧 `挿絵/` 配置を dedup プールへ移す `s3-dedup` を実装。削除/改名/移行 (および `s3-push`/`s3-dedup`) は既定 dry-run (`-f` で実行) |
| `author` | — (Rust 拡張) | ✅ 完了 | 追跡する作者を登録すると (`narou author add <作者ページURL>`)、`narou update`（対象省略の一括更新）の後段で新しい作品を自動追加する（個別更新では追跡しない）。`add`/`list`/`remove`/`check`。作者ページの認識と作品一覧の取得はサイト定義 (`author_url` / `author_api_url` / `author_novel_pattern` / `author_work_url`) が担う。Pixiv は `preprocess:` の DSL が `author_novel::` / `author_series::` / `author_comic_series::` を emit し、シリーズに属する話/ページは `author_series_episodes_url` / `author_comic_series_pages_url` で除く (作品単位 = 単体小説 + 小説シリーズ + 漫画シリーズ + 単体イラスト・漫画)。`check --dry-run` は追加予定の URL だけを表示 |
| `hidden` | — (Rust 拡張) | ✅ 完了 | 作品・タグ・作者・サイトを一覧から非表示にする。`add`/`remove`/`list`/`clear`。`add 123 --tag 秘密 --author 作者名 --site kakuyomu.jp` のように単位を指定でき、タグ非表示はそのタグを持つ作品も隠す。設定は在庫 `hidden`（Native は `.narou/hidden.yaml` / SQLite `app_state`、Worker は D1 `app_state`）に保存し、`narou list --show-hidden` と Web UI の「非表示も表示」で解除表示できる。更新・変換などの内部処理は非表示作品も対象 |
| `virtual` | — (Rust 拡張) | 🟡 部分 | 複数の実小説を `vs_<ID>` の 1 作品として `novels` に登録する。`add`（タイトル・作者・サイト・タグ・メンバー・`--attribute`）/`append`（既存のバーチャル小説へメンバーを追加）/`list`/`order`/`attribute`/`remove`、Web API `/api/virtual_novels`（`POST /{id}/members` で追加）、Web UI の登録・追加・並べ替え・変換・削除を実装。バーチャル小説には `vs_<ID>` タグが付き、hidden tag で非表示にできる。メンバー行は一覧から自動除外。`convert vs_<ID>` はメンバーを登録順に結合した EPUB を出力する。本文・章見出し・画像参照の結合は Native／Worker 共通で、同名の挿絵を作品ごとに区別し、バーチャル小説自身の変換設定を適用する。Web の結合 EPUB はメンバー変更を反映するため毎回生成する。`append` は共通の集計処理でタグ・話数・最新話掲載日を再計算し、既に別のバーチャル小説に属する作品とバーチャル小説自身は拒否する。登録・追加・削除は作品と所属情報を同じ保存境界で更新し、競合で別の変更を消さず、保存失敗時も片方だけ変更しない（YAML のプロセス強制終了時の制約は設計資料を参照）。破損した所属情報はエラーにする。属性タグ (小説 / 漫画) はメンバーの属性から自動分類し、混在時だけ `add --attribute` / `attribute <vs_ID> <小説|漫画>` で利用者が選べる。Worker は登録・一覧・並べ替え・メンバー追加・削除 API と結合 EPUB ダウンロードに対応 |
| `export` | — (Rust 拡張) | ✅ 完了 | 選択した作品を ZIP に書き出す (`narou export <target>... -o file.zip`)。`toc.yaml`・本文・`setting.ini`・`replace.txt`・`converter.yaml`・挿絵・EPUB を含み、`manifest.json` にメタデータと SHA-256 を記録。挿絵は内容 SHA-256 ごとの共有ブロブ `blobs/<sha256>` に 1 回だけ格納し、複数作品の重複分を省く。DB-only の作品も一時的に実体化して書き出す |
| `import` | — (Rust 拡張) | ✅ 完了 | `narou export` の ZIP を取り込む (`narou import file.zip [--overwrite|--skip]`)。`toc_url` が一致する既存作品は上書き/スキップ、無い作品は新しい ID で追加。書込みは YAML / SQLite / S3 挿絵の各バックエンドの ObjectStore 経由で行い、古いアーカイブで既存本文を削らない。Web UI は `/api/transfer/v2`（Dedicated Worker + WASM チャンク転送）を使用 |
| `login` | — (Rust 拡張) | ✅ 完了 | ブラウザ端末で `narou_rs_login` が取得したログイン Cookie の受け入れ側。`list`/`import`/`export`/`rename`/`order`/`clear` を実装。**サイトごとに複数の「名前つきログイン」を試行順つきで保持**し、1 ログインが複数ホストの Cookie を持つ (ブラウザのセッションがホストをまたぐため)。保存値は `.narou/login.key` (または `NAROU_RS_LOGIN_KEY`) の鍵で `enc:v1:` 暗号化され、書き出しファイルは `--passphrase` で Argon2id→XChaCha20-Poly1305 暗号化。Web UI の「環境設定」→「ログイン」タブと `GET /api/login`、`POST /api/login/import\|cookie\|rename\|order`、`DELETE /api/login/{site}`、`DELETE /api/login/{site}/{index}` も対応 |
| `api` | — (Rust 拡張) | ✅ 完了 | 外部公開 API (`/api/v1`・`/api/v2`) の Bearer トークン管理。`create`/`list`/`delete`/`info`。設定ページの「外部API」タブからも同じ操作ができる。v2 は v1 の読み取りを維持して取得・更新ジョブと状態確認を追加する。詳細は [`docs/external-api.md`](docs/external-api.md) |
| `db` | — (Rust 拡張) | ✅ 完了 | SQLite 管理 DB と本文データの保守。`verify` / `export-yaml [--out\|--in-place]` / `vacuum` / `repair-freeze [--dry-run]` / `repair-sections [target...] [--dry-run]` / `migrate-d1 <input> [--dry-run] [--report FILE]`。既定は YAML 管理で、SQLite は Web UI 初回ツアーまたは `.narou/storage-backend` マーカーによる opt-in。`repair-freeze` は旧ビルドが残した `freeze.yaml.imported-*` から失われた凍結状態を復旧し、`repair-sections` は本文と TOC の世代不整合を残存本文から修復する。`migrate-d1` は Cloudflare D1 の SQLite / SQL ダンプを ID・S3 参照を維持したまま Native SQLite へ移行する |
| `help` | ✅ | ✅ 完了 | トップレベル help（全 34 コマンド）、初回未初期化 help、全 34 コマンドの `-h` 詳細文・Examples・`convert` Configuration・`setting` Variable List まで同期 |
| `version` | ✅ | ✅ 完了 | `-v`/`--version` と `--more` を実装。出力順序、help 文言、AozoraEpub3 探索、失敗時メッセージを Ruby 版に揃えた |
| `log` | ✅ | ✅ 完了 | `--num`, `--tail`, `--source-convert`, `<path>` を実装。最新ログ選択、`.narou/local_setting.yaml` の `log.*` 既定値、`*_convert` フィルタも対応 |
| `folder` | ✅ | ✅ 完了 | `--no-open`、引数省略時 help、alias/tag 解決を実装 |
| `browser` | ✅ | ✅ 完了 | `--vote` で最新話感想ページ生成、引数省略時 help、alias/tag 解決を実装 |
| `alias` | ✅ | ✅ 完了 | `alias.yaml` 読み書き、`--list`、`name=` 解除、`hotentry` 禁止語、共通ターゲット解決への統合を実装 |
| `inspect` | ✅ | ✅ 完了 | `調査ログ.txt` 表示、変換時ログ生成、`convert.inspect`、summary/full display、括弧/kana/前後書き系、挿絵保存成功/失敗、textfile の `enable_enchant_midashi` 推奨 INFO まで実装 |
| `csv` | ✅ | ✅ 完了 | CSV export/import、`-o` / `-i`、`url` ヘッダー必須、download 経由 import を実装 |
| `trace` | ✅ | ✅ 完了 | `trace_dump.txt` を表示。panic 時に保存されたバックトレースを読む |
| `epub-order` | — (Rust 拡張) | ✅ 完了 | EPUB の話順を表示・保存・解除する |

---

## 各コマンドの詳細仕様

### 1. `init` — ✅ 完了

> 現在のフォルダを小説用に初期化します

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--path` | `-p` | string | — | AozoraEpub3 フォルダ指定。`:keep` で既存再利用 |
| `--line-height` | `-l` | float | 1.8 | 行の高さ (em) |

**Rust 実装**: `src/commands/init.rs`。Ruby版同様、初期化時は `.narou/`・`小説データ/`・ユーザー編集用 `webnovel/` を作成し、`webnovel/*.yaml` を初回コピーする。`.narou/local_setting.yaml` や `queue.yaml` などの inventory ファイルは init 時に eager 生成せず、各機能が必要になった時点で作る。AozoraEpub3 / mail 用の preset は repo 直下 `preset/` に同梱し、`init` / `mail` が `sample/narou/preset` に依存せず自己完結で動くようにした。AozoraEpub3 が電書協レイアウト (`template/item/style/`) か元祖レイアウト (`template/OPS/css/`) かを判定し、カスタム CSS をそれぞれ `template/item/style_custom/font.css` / `template/OPS/css_custom/vertical_font.css` へ書く (2026-10 修正、issue #42)。2026-04 の FS hardening で `--path` は `./AozoraEpub3` のような相対パスも一度 absolute/canonicalize へ展開してから検証・保存しつつ、UNC・drive-relative・`\\?\` 形式は引き続き拒否する。`:keep` は既存挙動のまま有効な保存済みパスだけを再利用する。

---

### 2. `download` — 🟡 部分

> 指定した小説をダウンロードします

| オプション | 短縮 | 型 | デフォルト | 説明 | Rust |
|-----------|------|-----|-----------|------|:----:|
| `--force` | `-f` | flag | false | 全話強制再DL | ✅ |
| `--no-convert` | `-n` | flag | false | DLのみ、変換スキップ | ✅ |
| `--freeze` | `-z` | flag | false | DL後に凍結 | ✅ |
| `--remove` | `-r` | flag | false | DL・変換・送信後にDBのインデックスから削除（変換済みファイルは残る） | ✅ |
| `--mail` | `-m` | flag | false | DL後にメール送信 | ✅ |
| targets | | Vec\<String\> | — | URL/Nコード/ID/タイトル | ✅ |

**実装済み動作**:
- `-f`/`--force`: 全話強制再ダウンロード (`Downloader::download_novel_with_force`)
- `-n`/`--no-convert`: 変換スキップ
- `-z`/`--freeze`: DL完了後に自動凍結 (`--freeze` は `--remove` より優先)
- `-r`/`--remove`: DL+変換後にDBから削除（ファイルは残る）
- `-m`/`--mail`: 変換後に `mail` コマンドと同じ helper で送信。設定未作成時は `mail_setting.yaml` を生成し、注意メッセージも Ruby版に寄せた
- DL後の自動変換は `update` と同じ共通変換経路を使い、`convert.multi-device` / `convert.copy-to` / `convert.copy-to-grouping` を反映する
- 引数なしでインタラクティブモード (stdin から URL 入力、TTY時のみ)
- 凍結チェック: Ruby版と同じ `.narou/freeze.yaml` を優先し、移行互換として `frozen` タグも補助的に認識して凍結済み小説をスキップ
- ダウンロード済みチェック: 既存小説はスキップ（`--force`で上書き）
- 目次の `subtitle` / `chapter` / `subchapter` は narou.rb / narou-mod の `Helper.restore_entity` と同じ文字参照復号をキャプチャ値へ適用する。各話ファイル名・新規小説フォルダ名は `Helper#replace_filename_special_chars` と同じ全角写像 (`<`→`〈`, `>`→`〉`, `/`→`／` 等) を通すため、`&lt;C201&gt;` の章題は `〈C201〉` を含むファイル名になる (`normalize-filename` 有効時は NFC も適用)。本文側の前処理は実体を残すので、YAML の本文パターンが `&nbsp;` を要求するサイト定義もそのまま動く。既存ライブラリの実体入りファイル名は次回更新時に新しい正規の名前へ作り直され、旧ファイルは orphan として残る (`narou clean` 等で回収可能)。`file_subtitle` だけが変わるケースでも日付や表示名が同じなら本文を再取得して新しい本文キーを書き込むため、目次だけが更新されて本文が欠けることはない
- DB に記録があって保存フォルダが無い場合も、ObjectStore の `toc.yaml` があれば登録済みとして扱う（SQLite のミラー無効運用）。保存済み TOC も無い場合だけ Ruby版同様に DB インデックスを削除し、再ダウンロード確認へ進む
- 新規 DL の 404・取得エラー・年齢制限キャンセル等で作品が未登録なら、その ID の予約を解放して次の取得へ再利用する。同じ一括 DL 内でも失敗だけで ID を進めない。使用中・登録済みの ID は再利用せず、既存作品や過去の欠番の番号は変更しない。Native YAML / SQLite と Worker D1 で同じ予約・確定・解放の契約を使う
- Native の取得中止は終了コード 0 のキャンセルとして通知し、自動変換しない。未公開名前空間が元の所有者による回収待ちでもキャンセルを取得エラーへ変えず、起動時の回収処理へ引き継ぐ。実際の解放失敗は従来どおりエラーとする。
- タグ展開: `tag:NAME` → 該当IDに展開、`^tag:NAME` → 補集合
- `tagname_to_ids`: ID優先、未登録はタグ名として展開
- `mistook_count` 追跡 → 終了コード反映
- 複数ターゲット間の水平線セパレータ
- 有効ターゲット検証: Nコード or URL（サイト設定の小説 URL / シリーズ URL / 作者・ユーザー URL に一致）
- Nコード指定時は `https://ncode.syosetu.com/<ncode>/` からURLキャプチャを作り、サイト定義の `\k<ncode>` を展開してDLする
- `webnovel/*.yaml` の `series_url` / `series_item_url` に一致するシリーズ URL は、共通の `application::download_targets::DownloadTargetExpander` で個別小説 URL に展開してから通常の download 処理に渡す。小説家になろう、R18 なろう、カクヨムのシリーズ/コレクション URL に対応。CLI の対話入力もシリーズ URL を受理する
- Worker の `/api/download`（`/api/download_force` を含む）と `/api/jobs` は、全対象のシリーズ・作者 URL 展開が成功してから作品ごとのジョブを登録し、元の `--force` 等を各作品へ引き継ぐ。取得失敗・空シリーズ一覧はエラー。正常に読めた空の作者一覧は追加なし。保存済みジョブ・旧 envelope の実行境界も同じ展開器を使う
- 作者・ユーザー URL の単発登録と CLI `author` の継続追跡は別機能。`Downloader::author_works` / `AuthorListing` が作品列挙・複数ログインの試行・ページ送り・シリーズ所属作品の除外を共有し、サイト固有の規則は YAML / preprocess DSL に置く。小説・シリーズの URL 判定を優先するため、Pixiv のシリーズを作者一覧として展開しない
- R18 なろうの作者はプロフィールの最新作だけでなく、`/mypage/novellist/xid/<作者ID>/` の全作品一覧を `author_api_url` から取得し、DSL / `author_next_pattern` で次ページを辿る。単発の一括取得と継続追跡で同じ列挙経路を使う
- ノベルアップ＋ (`webnovel/novelup.plus.yaml`, version 1.4) は作品・各話 URL と作者プロフィール／作品一覧 URL に対応する。章・目次のページ送り・本文の改行・作品情報・作者一覧のリンク抽出とページ送りは YAML / preprocess DSL で処理する。初期の最低取得間隔は 20 秒で、ブラウザ確認や CAPTCHA の回避を保証する値ではない。公開短編の取得・再更新・EPUB 出力と作者一覧は実サイト確認済み。Native の `NAROU_RS_BROWSER_TOKEN=1` とブラウザに合わせた UA で、連載 `759726165` の 67 話取得・再更新（更新なし）・Kobo EPUB 出力を確認した。途中の確認要求では正規 SDK のトークンを 1 回取り直して継続し、出力の全話目次・先頭／末尾の本文・ZIP/ XML も確認した。CAPTCHA やサイト側の別ルールまで通過を保証するものではない。
- 作者 DSL の実サイト確認では、作者 `813181327` の 13 作品の URL を列挙し（新規 12・既知 1）、dry-run で作品が増えないことを確認した。ユーザー定義の DSL で `903067203` だけを選ぶと、作者 URL の通常 download からその 1 作品・1 話と空でない本文要素が保存された。全 13 作品の本文一括取得を実施したという意味ではない。
- 認証による部分一覧の補完に失敗しても、先に取得できた一覧とその資格情報を維持する。任意のログイン候補の 404・後続目次のログイン壁・通信エラーを理由に既存作品を削除・非公開扱いへ変えない。利用可能な一覧を一度も得られない場合の従来のエラー処理は維持する
- 新規取得したセクションは解析済みの本文・前書き・後書きに加え、既定では raw HTML も `illust_grep_pattern` の検索対象にする。同梱定義ではハーメルンがこの経路を使い、専用の「挿絵表示」リンクだけを取得する。ほかの同梱サイトは `illust_from_raw: false` で本文・前書き・後書きだけを対象にし、サイト共通のロゴ・広告・コメント欄の画像を除外する。Pixiv は DSL が組み立てた小説の本文・漫画のページ画像・うごイラなどを同じ本文側の経路で処理する。既存の画像ファイルは自動削除しない (issue #62)。未更新セクションは従来どおり保存済み section のみを検索する。
- サイト定義に `illust_grep_pattern` が無いサイト (なろう / R18なろう / カクヨム / Arcadia) は narou.rb `HTML#initialize` の既定 `<img>` パターン (`downloader::DEFAULT_ILLUST_GREP_PATTERN`) で挿絵を先取り保存する。既定パターンでは URL でない注記 (相対パス) は対象外にし、挿絵 URL の protocol-relative (`//host/...`) は本文のスキームで解決し、mitemin は取得用 URL (`viewimagebig` → `viewimage`) へ寄せる。挿絵が 1 枚も無い小説には空の `.illustration_cache.yaml` を作らない (2026-10-08 修正)
- 索引 (`.illustration_cache.yaml`) が知っている挿絵でも、`<prefix>/挿絵` の一覧に実体が無ければ取り直す (自己修復)。索引が空でないときだけ 1 小説 1 回一覧するので、通常の更新に余分な往復は付かない (2026-10-08 修正)
- 保存に成功した挿絵は、その取得処理が保持する実体一覧にも直ちに反映する。同じ画像が抽出本文と取得直後の HTML に重複して現れても取り直さず、保存に失敗した画像を「実体あり」とは扱わない。Native / Worker の共通処理で、欠落画像の自己修復は維持する
- ハーメルンのタグ抽出は `webnovel/syosetu.org.yaml` の詳細表・目次ページ両方のパターンで行い、短編ページのあらすじ・本文をタグとして取り込まない
- ハーメルンのサイト定義 2.0 は目次の色分けと本文の追加属性に対応。`require_body: true` のサイトでは本文を抽出できなかった話をエラーにし、保存済みの本文を空で上書きしない。未指定の場合は従来どおり前書き・後書きだけの話も許可する。
- ハーメルンのサイト定義 2.1 は、目次でマーク・日付・改稿欄がない話も取得する。題名が空の行は飛ばし、次の話の題名や日時を混ぜない。
- Pixiv (`webnovel/www.pixiv.net.yaml`) は小説 / 小説シリーズ / イラスト・漫画 (`/artworks/A`) / 漫画シリーズ (`/user/U/series/S`) の 4 種を扱い、ncode は `n`/`s`/`a`/`c` + ID。イラストは 1 話・本文がページ画像のみ、漫画シリーズは各作品を 1 話とする連載。取得先 API は `toc_url` の `by_target` (ターゲット URL ごとのテンプレート) で切り替える
- 作者追跡で追加する Pixiv 漫画シリーズのリンクは `/user/U/series/S` の作品ページを使う。旧版の Ajax リンクや表示用 URL が未記録の作品も、次の更新成功時にサイト定義の `display_url` から同じ作品のページを特定できればリンクを直す。作品 ID・取得先 URL は変わらない。
- Pixiv 漫画シリーズの更新では、ログイン後の作品情報で閲覧できることが分かる通常の画像について、変更のない話の画像一覧を取り直さない。新着・変更のあった話、マイピク限定や閲覧制限のあるうごイラの画像確認は従来どおり行う。
- Pixiv 漫画シリーズに属する作品も、個別の `/artworks/A` を直接指定したときはその作品だけを登録できる。
- Pixiv (`webnovel/www.pixiv.net.yaml`) は `/ajax/*` の JSON を `preprocess:` DSL で中間テキスト化して取得する。単体作品 URL (`/novel/show.php?id=N`) は短編 (novel_type 2) として 1 話、シリーズ URL (`/novel/series/S`) は目次 30 話ずつの複数ページ取得で全話を登録する。シリーズの 1 話 URL はその話だけを単体作品として登録する
- Pixiv 小説シリーズのタグは、シリーズ自身と全話の目次メタデータから収集する。後続ページや後半の話だけに付いたタグも初出順に重複除去し、`auto-add-tags=true` なら本文を再取得しない更新でも追加する。既存の手動タグは保持する。サイト固有の抽出は YAML (`version: 1.6`)、ページ間の収集・統合は共通 downloader が担う。漫画シリーズはシリーズ情報にタグが無く各話の作品 API (`/ajax/illust/{workId}`) にだけタグがあるため、同じ仕組みで各話のタグを統合する (2026-10-21 修正)。
- Pixiv の ncode はサイト定義の `ncode:` キーで `n` + 数値 (小説) / `s` + 数値 (小説シリーズ) / `a` + 数値 (イラスト・漫画) / `c` + 数値 (漫画シリーズ) を組み立てる。URL の数値だけでは作品種別をまたいで衝突するため
- なろう式の ncode 判定 (`n\d+[a-z]+`) に当たらない ncode は、タイトル一致が無いときに ncode 一致で解決する (`n29204764` / `s16299140` などを `update` / `convert` の対象に指定できる)
- Pixiv の挿絵 (`[pixivimage:]` / `[uploadedimage:]`) は DSL の `fetch_json` で画像 URL を解決し (`[uploadedimage:]` は同じ応答から解決)、`illust_grep_pattern` が `挿絵/` へローカライズする。解決できなかった参照は `<!--...-->` の目印だけ残す
- Pixiv 小説の本文挿絵はタグ単位で画像に変換する。連続する挿絵や直後の本文が画像 URL に混ざらない。旧版で保存した対象作品は次に更新したとき一度だけ本文を再取得して修復する。PC 版の Web UI 起動時と Workers の定期処理では、凍結・停止中を除いた対象を、既存の更新キューに少しずつ自動登録する。作品の削除は不要。画像取得に失敗した作品は完了とせず、次回の作品更新で再試行する。同じキューで、漫画シリーズに残った API 形式の表示リンクも更新する。作品データの取得先は変えない。
- Pixiv のアニメーション挿絵（うごイラ）はフレーム ZIP として取得され、`illustration-animation` feature（native と Worker の両方で有効）で APNG に組み立てて `挿絵/` へ保存する。`zip` は wasm でも動くよう純 Rust の deflate バックエンドに絞ってある
- Pixiv の小説・漫画シリーズは、目次の `isMasked` / `viewableType`、明示的な閲覧制限応答、作品単位の 404 を YAML / DSL で判定し、保存ログインでも読めない話を除いて閲覧可能分を取得する。漫画の `page.total` とシリーズ総数の差も部分一覧とし、中間の話だけが落ちる場合もログインを試す。小説のページ送りは可視サムネイル数ではなく `seriesContents` の話順を使い、隠れた 30 話目の後にある 31 話目も辿る。HTTP 403 はマイピク・非公開とは決めつけず取得エラーとして扱い、公開うごイラの `original: null` だけでも除外しない。
- アルファポリス (`webnovel/www.alphapolis.co.jp.yaml`, version 1.5) は小説トップ・各話 URL を作品トップへ正規化し、埋め込み JSON の配列順で無料公開・レンタル済みの話を取得する。未レンタル話は部分一覧として検出し、保存 Cookie で閲覧可能な話が増えれば採用、制限が残れば取得範囲を警告する。章名は最初に閲覧できる話へ付け、全話が閲覧不可の章は出力しない。本文はセッション Cookie と CSRF 付きフォーム POST で取得する。Native の確認トークン更新は、通常のブラウザ遷移でサイト自身が発行した Cookie を使う方式に対応する（既定オフ、発行されなければ取得は再開しない）。R18 は `over18` の同意に従い、電子書籍特典や CAPTCHA は本文として保存しない。サイト固有の処理はすべて YAML / DSL に置く。
- カクヨムネクスト (`webnovel/kakuyomu.jp.yaml`, version 2.7) は目次の `EmptyEpisode` を `login_partial_pattern` で検出し、保存済みログインを順に試す。制限が残れば取得範囲を警告して無料分だけを取得し、後から閲覧権のある Cookie を保存して更新すると残りも取得できる。採用したセッションは本文取得と次回更新でも使い、通常の公開作品には Cookie を送らない。本文 URL が作品トップ等へ戻され、本文枠が無い場合も DSL で失敗させ、空本文をキャッシュ・保存しない。サイト固有の判定は YAML / DSL に置く
- 暁 (`webnovel/www.akatsuki-novels.com.yaml`, version 3.1) はリニューアル後の新基盤に対応する。目次は大見出し (`font-bold`) と小見出し (`font-medium`) を別キャプチャで取り、「全N話・完結」行から `nt`/`ga` を取る。`/stories/index`・`/novels/view/N` の両 URL を受理する。本文は CSS の `whitespace-pre-line` で生改行が段落を表すため、`preprocess:` DSL で `<br>` へ変換してから拾う (生改行のまま拾うと段落が 1 行に潰れる)。作者追跡は `/users/aknXXXX` の「投稿作品」リンク (`font-semibold` クラスで区別) だけを拾い、お気に入り作品を取り込まない。R-18 作品は全ページが `/novels/adult_check` へリダイレクトする年齢ゲートで、保存ログイン (`akatsuki_adult_allowed`) を作品 URL へ送って抜ける。旧 `CakeCookie[ALLOWED_ADULT_NOVEL]` は新基盤で無効なため定義から外した
- 部分一覧に保存済みの話が欠ける場合は、既定では話の削除やダイジェスト化とは判定せず `Canceled` で更新を見送り、目次・本文を保持する（force 時も同じ）。サイト定義の `preserve_missing_sections: true`（Pixiv・カクヨムで有効）は、話番号と URL の同一性を確認できる保存済み本文を保持しながら、閲覧できる話を更新・追加する。対応が曖昧な場合は従来どおり見送る。閲覧できる話が 0 件なら部分一覧の目印の有無によらず保存ログインを試し、それでも 0 件なら登録・本文更新・自動変換をせず、既存データと未使用 ID を保持する。
- サイト定義の `min_interval:` でサイトごとの最低リクエスト間隔 (秒) の下限を宣言でき、該当サイトのレートリミットスコープにだけ適用される
- HTTP の待機は Native / Worker とも、本文の受信完了または通信失敗から次の取得開始まで確保する。`download.interval`・`min_interval`・`download.wait-steps` の長待機に通信時間を含めず、リダイレクト・通信手段の切替にも適用する。Worker は完了時刻を Durable Object に保存し、ジョブ再開・別作品の取得でも待機状態を引き継ぐ。作品間の `update.interval` は従来の開始基準を維持する。
- 挿絵の取得が 403 / 404 や通信障害などで失敗した場合は警告を出し、その作品の取得実行中は同じサイトヘッダ・ログイン設定で同じ URL を再取得しない（最大 1,024 件を記憶）。本文や別の画像の取得は継続する。失敗は保存せず、次回の取得実行（Worker の継続起動を含む）でその URL を再度処理する際は再試行する (issue #61)。
- 全作品を `小説` / `漫画` のいずれかに分類し、通常タグとは別の `attribute_tag` に保存する。サイト定義の `work_type_rules:` に `field`・正規表現 `match`・`type: novel|manga` を指定し、最初に一致した規則を採用する。定義なし・未一致は小説。判定対象は `ncode` / `title` / `author` / `url` (取得用 `toc_url`) / `novel_type` (連載 `1`・短編 `2`) / `episode_count` / `source` (前処理済み最初の目次ページ) から明示する。Pixiv だけは ncode が `a` / `c` なら漫画に分類する（`a` にはイラストとうごイラも含む）。サイト固有の分類処理は `preprocess:` DSL で記述できる。

  ```yaml
  work_type_rules:
    - field: source
      match: '^category::comic$'
      type: manga
  preprocess: |-
    let kind = extract(/<meta name="kind" content="([^"]+)">/)
    if kind == "comic"
      emit "\ncategory::comic\n"
      insert_at_match
    end
  ```

  この例ではサイトの目次から種別を抽出し、DSL の出力を `source` で照合する。既存作品の初期分類は保存済みの作品情報を使用するため、過去の取得ページが保存されていない `source` 条件は評価できない。既存の属性があれば保持し、無ければいったん小説となり、次回更新で前処理を実行して再分類する。ページ内容が不要な条件は保存済み情報から判定する。
  分類は手動で追加・削除できず、更新時にルールが変われば以前の分類を置き換える。属性タグ機能は既定 OFF で、`narou setting tag.attributes-enabled=true` または Web UI の「タグ」→「属性タグ機能を使う」で ON にすると検索・表示に使える。OFF 中も分類は保存され、検索・表示には使わない。ON 時の個別表示は `tag.show-novel` / `tag.show-manga` で切り替える（既定は小説非表示・漫画表示）。個別表示の設定は検索や保存データを変更しない。
  既存の通常タグに `小説` / `漫画` があった場合も、この 2 名は属性用に予約されるため、保存済み情報から判定できる条件ではサイト定義に従う属性へ置き換わる。他の通常タグは保持する。


- サイト定義の `headers:` キーで任意のリクエストヘッダを宣言できる (Pixiv は画像ホスト用に `Referer`、ハーメルン R18 は Cloudflare challenge 回避用に `Sec-Fetch-*` を指定)。値は `\k<...>` 補間され、危険な名前・値は無視される
- サイト定義の `cookie_hosts:` は、サイトの `domain` とは別に Cookie を送ってよい信頼済みホスト名の配列（各ホストのサブドメインも含む）。R18 なろうは作者用 `xmypage.syosetu.com` を指定する。未指定の第三者ホストには Cookie を送らない
- サイト定義の `cookie_session: true` は取得ポリシー内だけの匿名 Cookie セッションを有効にする。応答の Cookie を同一 origin・Path・Secure・有効期限の範囲で次の送信に使い、保存済みログインへ書き込まない。既定は無効
- 初回 GET の応答を前処理に再利用するときは、同じ取得ポリシーを `post_form`・追加取得にも渡す。初回応答の匿名セッション Cookie を落とさず、別 origin や対象外の Path へは送らない。
- リダイレクトを自前で辿るモード (`resolve_final_url`) も curl ティアを先に試す。CDN challenge 下のホストでは reqwest が 403 でも libcurl が 200 を返すことがあるため
- `preprocess:` DSL は `request(url)` / `fetch_json(url)` で追加取得を要求できる。実行側がサイトの取得ポリシー経由で取得し、定義を再実行する（最大 4 ラウンド）。結果は `fetched["<url>"]`、任意取得の失敗は null。結果は同一小説・同一資格情報とヘッダの範囲だけで最大 256 URL の FIFO に保持し、退避された URL は再取得できる。同じ文脈で成功済みの JSON を本文入力に使うときは、キー順や空白を再シリアライズで変えず元の JSON テキストを再利用する。アカウント変更時は解析済み本文を含めて再利用しない。
- `fetch_json_required(url)` は必須の JSON 取得で、HTTP エラー・不正 JSON・JSON の null を前処理の失敗として返す。`fetch_json_required(url, [404])` のように指定した HTTP 状態だけは未閲覧の null として扱える。同じ URL の任意取得と競合しても必須条件を優先し、キャッシュ済み失敗の状態・元のエラー分類も保持する。依存 API の 404 は小説全体の削除・凍結とは扱わず、必須取得に失敗した途中の目次を書き出さない。Native の transport も数値の HTTP 状態を保持する。
- DSL の `has_cookie` は、入力 URL に送れる設定済み Cookie ヘッダの有無を表す。同意 Cookie も含み、ログイン成功や閲覧権限の証明ではない。
- `preprocess:` DSL の `extract(/.../)` は最初の capture を文字列として返す。`post_form(url, [[name, value], ...], [[header, value], ...])` は同一 origin へのフォーム POST を要求し、再実行時に本文文字列を返す（未取得は null）。第3引数は省略可能で、Cookie / Authorization 等の注入は拒否する。フォーム結果は1回の前処理だけ保持し、同じ URL でも本文・ヘッダが違う要求を区別する。取得失敗はエラーとなり、`fail "理由"` でも前処理を失敗させられる。失敗時に途中の書き換えを公開しない
- 保存済みログイン Cookie は、最初の目次だけでなく後続の目次ページ・本文（強い更新の事前取得を含む）の認証要求でも試す。通常の公開作品には送らず、認証回復時にだけ候補を読み込む。各候補はサイト設定の Cookie を起点にし、前のアカウントの Cookie を混ぜない。目次は候補ごとに最初から再評価し、途中のログイン壁を正常な短い一覧として保存しない。採用したログインは残りの本文にも使い、`requires_login` / `login_session` を次回へ保存する。部分一覧では従来どおり欠けの解消・話数増加を確認してから採用する。`update` も同じ経路を通る。
- `202 + x-amzn-waf-action: challenge` と `405 + x-amzn-waf-action: captcha` は `Login` として報告する。Native の通信手段切替で別の応答に上書きせず、Worker の socket / relay 経路でも判定情報を保持する。HTML のログイン壁はサイト定義の `login_wall_error: login` で凍結しない認証エラーにできる（未指定の `not_found` は従来互換）。通常の 202 / 403 / 405 はこの特例に含めない。CAPTCHA はブラウザで利用者が解く必要がある。
- リダイレクトでサイト定義が変わった場合は、転送先の定義にある同意 Cookie と転送先の保存ログインだけを使い、元サイトの Cookie・セッション ID・ログイン要否を引き継がない。同一サイト内の転送では選択済みログインを維持する。
- サイト定義が応答 Cookie の利用を有効にしている場合、新規取得の URL 確認で受け取った Cookie を、同じ取得文脈の前処理フォームへ引き継ぐ。元の応答本文だけを再利用して CSRF Cookie を失わない。別サイトへのリダイレクト時の資格情報制限は変更しない。
- 転送と同時に取得・更新する場合は、最初に取得した作品 ID・保存先・writer epochを途中で差し替えない。未解決のURLは最初のadmission前だけcanonical URLの既存作品を選べる。取得中に別作品が登録された場合や、予約済みの新規取得が別作品へredirectした場合は競合として停止し、既存本文を上書きしない。通常の更新・強更新では新規作品のID予約を作らない。
- Workers は年齢認証を対話で確認できない。成人向け作品の取得を許可する場合は Web UI の「環境設定 → Global」で `over18=true` を保存する。`false` は明示的な拒否であり、設定変更で既に `blocked` になったジョブを自動再開はしない
- 話ごとの進捗行・章/節の見出し・ログイン再試行・「小説が削除されているか非公開な可能性があります」などのレポート行は、コンソールと同時に `logging` のログファイルへも出力する。narou.rb は `$stdout` への write をすべて `append_log` するため、ログに残らない行があってはならない。並列ドメインワーカー間の行混線は sink 内の排他 (`STDOUT_LOCK`) で防ぐ。原因は `src/logger.rs` が bin と lib の両方にコンパイルされて `LoggerState` が 2 つ存在し、`logger::init()` が bin 側しか初期化していなかったこと。`MessageSink` (`progress::console_sink`) 経由の行は未初期化の lib 側ロガーへ書かれていた。bin は lib のロガーを共有する (2026-10 修正、issue #36)
- 大きな挿絵・アニメーション ZIP は有界チャンクで非公開 stage へ保存し、APNG を 1 フレームずつ生成する。完成 APNG を全量保持せず、保存・長さ・ハッシュの検証後に挿絵索引へ公開する。画素・透過・フレーム・表示時間を省略せず、失敗した途中出力を取得済みとして残さない。

---

### 3. `update` — 🟡 部分

> 小説を更新します

| オプション | 短縮 | 型 | デフォルト | 説明 | Rust |
|-----------|------|-----|-----------|------|:----:|
| `--no-convert` | `-n` | flag | false | 変換スキップ | ✅ |
| `--convert-only-new-arrival` | `-a` | flag | false | 新着がある場合のみ変換 | ✅ |
| `--gl [OPT]` | — | string | — | general_lastup 更新。OPT: なし=全, `narou`, `other` | ✅ |
| `--force` | `-f` | flag | false | 凍結小説も更新 | ✅ |
| `--sort-by KEY` | `-s` | string | — | 更新順ソート | ✅ |
| `--ignore-all` | `-i` | flag | false | 引数なし時の全更新を無効化 | ✅ |
| ids | | Vec\<String\> | — | ID/URL/Nコード/タイトル/別名/tag:NAME/タグ名 | ✅ |

**実装済み動作**:
- `-n`/`--no-convert`: 変換スキップ
- `-a`/`--convert-only-new-arrival`: 新着がある場合のみ変換（設定 `update.convert-only-new-arrival` にも対応）
- `--gl [OPT]`: なろう API バッチで `general_lastup` を更新し、API が title を返さない/返せない小説は Ruby版同様 individual TOC 取得へフォールバックする。`modified` タグは Ruby版に合わせて `novelupdated_at` が手元の `last_check_date` / `last_update` より新しい時だけ付与し、修正が無い時は外す。`novelupdated_at` 未取得サイトは従来どおり `general_lastup` 差分ベースを維持する。OPT省略=全、`narou`=なろうAPI対応のみ、`other`=非なろうのみ
- `-f`/`--force`: 凍結小説も更新
- `-s`/`--sort-by KEY`: 更新順ソート（設定 `update.sort-by` にも対応）。有効キーは `db::sort_keys` (`src/db/sort.rs`) の `id`, `last_update`, `general_lastup`, `last_check_date`, `title`, `author`, `sitename`, `novel_type`, `tags`, `general_all_no`, `length`, `status`, `toc_url`, `new_arrivals_date`
- `-i`/`--ignore-all`: 引数なし時の全更新を無効化
- ハーメルンなど `require_body: true` のサイトは、移行後の初回更新で旧版の保存本文を確認し、掲載日に変更がなくても空の話・目次から抜けていた話を再取得する。強制再ダウンロードは不要。
- 標準入力からのターゲット読み取りに対応。Ruby版同様 `narou tag ... | narou u` や `narou l -t "foo bar" | narou u` のようなパイプ入力を解決
- ターゲット解決: Ruby版 `tagname_to_ids`/`Downloader.get_data_by_target` 相当に合わせ、ID、URL、Nコード、タイトル、`.narou/alias.yaml` 別名、通常タグ名、`tag:NAME`、`^tag:NAME` を解決
- 既存小説更新時は Ruby版同様に DB の `toc_url` から `ncode` などのURLキャプチャを復元し、登録済みの `sitename` / `file_title` を保存先として維持する。サイト定義の `append_title_to_folder_name` やサイト名が変わっても既存フォルダへ保存し、旧目次を使って話数減少を判定する。通常更新による旧フォルダの自動削除は行わず、個別設定・置換規則・EPUB を保持する（明示的な更新で本文・目次を変更する挙動は維持）
- サイト/API由来のタイムゾーン表記なし日時は `webnovel/*.yaml` の `timezone`、未指定時は local `time-zone`（既定 `Asia/Tokyo`）で解釈する。DB の YAML には narou.rb 互換の `YYYY-MM-DD HH:MM:SS.nnnnnnnnn +09:00` 形式で保存し、既存 Rust 版の epoch 秒も読み込める。なろう API の `YYYY-MM-DD HH:MM:SS` は JST 扱い
- あらすじ比較は `<br>`/`<br/>`/`<br />` と改行・行末空白を正規化し、実質同一なら更新扱いにしない
- 既存小説で実変更が無い場合は `last_update` を保持し、更新確認だけで Web UI の `new-update` 表示が再点灯しないようにする
- 凍結チェック: Ruby版と同じ `.narou/freeze.yaml` を参照（既存Rustデータ移行用に `frozen` タグも補助的に認識）
- `modified` タグ管理: 更新成功時に自動削除、`--gl` で変更検出時に自動付与
- `end` タグ管理: 更新・`--gl other` で完結状態に合わせて `end` タグを同期
- `_convert_failure` フラグ: 変換失敗時に記録、次回更新で再変換を試行
- `update.interval` 設定対応（最低2.5秒、YAMLの数値/文字列を許容）。直近の更新開始時刻を全作品で共有し、サイトドメインや直列／並列の実行経路をまたいでも各作品の開始間隔として待機する。`--gl other` の他サイト確認も同じ設定値を使う
- `update.strong` 設定対応。同日更新時は保存済み `本文/*.yaml` の本文要素と取得本文をハッシュ比較し、実質同一なら更新扱いにしない
- Ruby版同様 `.narou/section_hash_cache.yaml` を永続化し、strong update 時の既存 section digest を再利用する
- カクヨムは各話の `publishedAt` を初回掲載日時、`editedAt`（無い場合は `publishedAt`）を `subupdate` として扱い、本文改稿のみの通常 Update でも対象話を更新する
- `update.convert-only-new-arrival` 設定対応（YAMLの真偽値/文字列/数値を許容）
- `last_check_date` 追跡
- `download.choices-of-digest-options` 設定対応。Ruby版と同じ 1-8 のダイジェスト化選択肢をカンマ区切りで順に処理する。設定画面に各番号の内容と安全上の注意を表示。空欄・非対話環境の未設定・選択肢を使い切った場合は Ruby版同様 `2`（キャンセル）とし、4-8 の閲覧・バックアップ・保存済み本文の変換だけでは更新を承認しない。`7` はフォルダ表示後にキャンセル、`7,1` は表示後に明示的に更新する（`1` は話数減少を受け入れるため要注意）。CLI の対話入力・進捗一時停止は維持
- ダイジェスト化キャンセル時は `UpdateStatus::Canceled` を返し、`update` / `download` コマンド側でキャンセル表示を行う。キャンセルは正常な見送りとして自動変換・後処理をせず、エラー数・終了コードに加算しない（issue #41 の要望に基づき Ruby版の非0終了から意図的に変更）。取得・変換等の実際の失敗は引き続きエラー扱い
- 差分更新時は Ruby版同様 `本文/cache/<timestamp>/` に旧sectionを退避し、差分が無い場合は空cacheディレクトリを削除
- download/update 共通の差分退避は旧目次のファイル名を参照する。各話の題名変更でも SQLite の旧本文を `本文/cache/` へ保存し、新題名で更新した後の差分なし再更新・章題変更も処理できる（issue #32）。保存先を `diff` が参照する Ruby版互換の `cache/` に統一
- `SuspendDownload` 発生時は通常失敗ではなくバッチ全体の中断として扱うように修正
- `auto-add-tags` 設定対応。site YAML の `tags` パターンから取得したタグをDBタグへ自動追加
- `hotentry` / `hotentry.auto-mail` 設定のうち、hotentry の新着話収集・統合テキスト生成・device に応じた変換・`copy-to`・端末送信・mail までは実装済み
- `confirm_over18?` 相当として、R18 サイトで承諾した場合は global `over18: true` を保存し、以後は再確認しない。`over18: false` を明示設定した場合は Ruby版同様に再確認せず中止し、ハーメルンは site YAML の R18 マーカー検出でも同じ分岐を通す
- ソートキーバリデーション（不正キーでエラー+終了コード127）
- `setting update.sort-by` の select 値を Ruby版 `Narou::UPDATE_SORT_KEYS` と同期済み
- 通常更新・作者からの新規取得・Workers の定期更新も download と同じ取得経路を使い、閲覧制限・0 件見送り・Cookie 選択・サイトごとの取得間隔を共有する。
- バーチャル小説の親 (`ncode=vs_<数字>`) は更新しない。識別は Native／Worker 共通で、同名タグを持つ実作品は除外しない。Web の一括・タグ更新と Worker の選択・定期更新では投入前に除外し、Native CLI および投入済みの Worker 更新では取得せず正常終了する。`--force` でも親は取得しない。Worker の `/api/jobs` の対象なし Update は実作品全件へ展開するが、親だけを明示選択した要求を一括更新に変えない。
- 小説間インターバル（Ruby版 `Interval` クラス互換）
- Native の `update.max-parallel-domains` 設定対応（既定4）。対象小説をサイト系列別にグルーピングし、系列ごとにワーカーを割り当てて並列にダウンロードする。同一系列内は常に直列のまま処理される。Native Web UI も同じ更新経路を使い、1指定・フォース指定・系列が1種類の場合は逐次処理にフォールバックする。
- Workers の取得・手動更新・全件更新・タグ更新・定期更新・作者確認は、D1 が空き枠へ動的に割り当てる4つの取得専用 Worker / Queue で実行する。同じ系列は直列、異なる系列は最大4系列まで並列で、固定ハッシュによる系列の衝突は作らない。各 isolate の重い処理は1件のまま維持し、EPUB 配信と取得の実行枠を分離する。待機前に実効 YAML から系列・対象を保存し、枠とメモリを解放してから再配信する。旧 Queue は既存メッセージの取り込み専用として残す。配備前に migration `0020_acquisition_lanes.sql` と取得専用 Worker の配備が必要で、`update.max-parallel-domains` は Native 専用のまま。
- Workers の定期処理は計画・滞留回収中に変換を再配信せず、メモリ枠の解放後に待機変換を起こす。計画失敗時もこの再配信を行い、容量待ちへ戻された変換が定期処理ごとに再び待機し続ける状態を防ぐ。
- SQLite 管理時の自動変換（並列ドメイン更新 → 変換）が `conflicting live SQL authority for novels` で失敗しない。FS 側ゲートが共有 SQLite 接続を `try_lock` できない場合は、専用の読み取り接続でコミット済み authority を読む（ロック競合を `Conflict` と誤判定しない）。変換の private snapshot（`.narou-snapshot-*`）はライブラリ本体の `db.sqlite` を参照しない（issue #50）。
- `update.disabled-author-tracking` で、一括更新後の追跡作者からの新作品追加を停止できる。Native／Worker 共通の設定で、自動確認だけを止め、利用者が明示した作者確認は維持する。
- 全件更新時の凍結スキップ、個別指定時の凍結メッセージ
- 終了コード: エラー数（最大127）、中断時126
- Ctrl+C 割り込み時はフラグを検知して `アップデートを中断しました` を表示し、終了コード126で終了
- `--all` は Ruby版に存在しないRust独自オプションだったため削除
- ログイン Cookie のフォールバックは `download` と共通の downloader 経路を通るため、保存済みの `login` 資格情報によるログイン壁/部分一覧の再取得は update でも動く
- Worker の手動取得・手動更新・自動更新・中断後の再開は同じ Downloader / CookieStore / FetchPolicy を使う。公開作品には不要な Cookie を送らず、ログイン壁・部分一覧で保存ログインを試し、成功セッションを再利用する。年齢同意 `over18` と `download.interval` / `download.wait-steps` / サイトの `min_interval` も共通に適用し、自動更新だけで同意を許可したり間隔を短縮したりしない。`update.interval` は更新対象の作品開始間隔として追加適用する
- Worker はジョブ失敗時と滞留回収時に、保存済みの再試行設定を D1 primary から読み直す。設定を 0 回に変えた直後の失敗も再キューせず、失敗を記録して終端化する。
- 失敗した小説は downloader 側が「小説が削除されているか非公開な可能性があります」を出し、コマンド側は行を出さない (Ruby版と同じ)。この行がログに残るので、`n 件のエラーが発生しました` の内訳をログから追える (2026-10 修正、issue #36)
- YAML 管理時の `update` 終了処理では、保持済みの `database.yaml` ロックを再取得せずに保存する。再入ロックによって更新が停止する不具合を修正した。
- Native の一括更新は、並べ替えとサイト系列の判定をまとめて取得した作品情報で行う。YAML 管理では `database.yaml` のバイト列が同じ間だけプロセス内で解析済みスナップショットを再利用する。mtime が同じでも別の操作や narou.rb による書き換えは取り込み、ロックの順序・`last_check_date` の保存・Workers のメモリ制限は変更しない (issue #58)。
- Native の既存ファイル確認は、ローカル作品のオブジェクト一覧をページごとに走査し直さず、一巡で集める。SQLite で未取り込みの実ファイルも引き続き対象とする (issue #58)。
- Native の1作品の更新確認では、通常の SQLite 管理は対象行だけを書き込む。YAML 管理は Ruby 互換の全件保存を維持し、正常に保存した自分のスナップショットを解析し直さない。
- Native の YAML 管理では、通常作品の最終確認日時と管理タグ (`modified` / `end`) の保存に全作品フォルダの再照合を行わない。対象作品の排他・世代・保存先の照合と YAML の原子的な保存は維持する (issue #58)。

**サイト定義による自動更新対象の制御 (Rust 拡張)**:

`webnovel/*.yaml` の `update_rules` は、Native の自動アップデートと Worker の定期更新の対象を制御する。保存済みの作品情報だけで判定し、除外作品の更新確認・本文取得は行わない。Native の API 更新確認と `modified` タグ経路にも適用する。

```yaml
update_rules:
  - match:
      ncode: '^a'
    automatic: skip
```

- `match` は `ncode` / `title` / `author` / `url` をキー、正規表現を値にする。複数条件は AND。`url` は HTTP(S) の `original_url` を優先し、無ければ取得用の `toc_url`。未保存の `ncode` はその条件に一致しない。
- 上から最初に一致した規則の `automatic: skip` / `allow` を採用する。未定義・未一致・`update_rules: []` は許可。不正な正規表現、空の `match`、未知の条件名・動作はサイト定義の読み込み／保存時に拒否する。
- 同梱 Pixiv 定義 (version 1.8) は `a<ID>` の単体イラスト・漫画・うごイラを除外する。`c<ID>` の漫画シリーズ、`n<ID>` の小説、`s<ID>` の小説シリーズは対象のまま。
- 手動の `narou update`、個別更新、強制更新、Web UI の一括／個別更新、手動の `--gl` は除外しない。初回取得と作者追跡による未登録作品の追加にも適用しない。凍結等の既存条件は別途有効。
- ユーザー定義は従来の version gate に従う。同梱版以上の `version` で `update_rules` を差し替えられ、`[]` で同梱の除外を解除できる。実効定義の再読み込み後の対象選択に適用し、既に投入済みの Worker ジョブを取り消す機能ではない。
- Worker は除外前の走査位置でチェックポイントを進める。100 件すべてが除外されたページでも、後続ページの作品と作者確認を飛ばさずに処理する。

**完了扱いにしない理由 / 不足動作**:
- Ruby版の詳細表示・hotentry後処理など、周辺出力/イベント処理の細部は追加突合が必要

---

### 4. `convert` — 🟡 部分

> 小説を変換します。管理小説以外にテキストファイルも変換可能

| オプション | 短縮 | 型 | デフォルト | 説明 | Rust |
|-----------|------|-----|-----------|------|:----:|
| `--output FILE` | `-o` | string | — | 出力ファイル名指定 | ✅ |
| `--make-zip` | — | flag | false | i文庫 ZIP 作成 | ✅ |
| `--enc ENCODING` | `-e` | string | UTF-8 | テキストファイル文字コード | ✅ |
| `--no-epub` | — | flag | false | EPUB 生成スキップ | ✅ |
| `--no-mobi` | — | flag | false | MOBI 生成スキップ | ✅ |
| `--no-strip` | — | flag | false | MOBI ストリップスキップ | ✅ |
| `--no-zip` | — | flag | false | ZIP 作成スキップ | ✅ |
| `--no-open` | — | flag | false | 出力フォルダを開かない | ✅ |
| `--inspect` | `-i` | flag | false | 小説状態調査ログ表示 | ✅ |
| `--verbose` | `-v` | flag | false | AozoraEpub3/kindlegen 標準出力表示 | ✅ |
| `--ignore-default` | — | flag | false | default.* 設定を無視 | ✅ |
| `--ignore-force` | — | flag | false | force.* 設定を無視 | ✅ |
| targets | | Vec\<String\> | — | ID/タイトル/ファイルパス/標準入力 | ✅ |

**不足動作**:
- 変換後の端末送信の実機最終検証

**Rust 実装メモ**:
- HTML の `&nbsp;` は narou.rb と同じ通常スペースへ復元する（本文・前書き・後書き・あらすじの合成入力で回帰確認）。
- 作品レコードを Native／Worker 共通の変換入口へ渡し、完結タグ・掲載日・サイト名を使う題名展開をオンデマンド変換でも反映する。
- `sqlite.mirror-files=false` の変換用取り出しは全ページを走査するが、目次・本文・設定・挿絵索引・表紙だけを対象にする。4,096 件を超えても取りこぼさず、生成物・履歴を一時ファイルとして所有しない。既存の実ファイルは変更しない。
- Native CLI は、元の操作の読み書きガードを保持した専用 private snapshot で `setting.ini` / `replace.txt`・本文・挿絵を読み、生成物の公開だけを元のガードへ戻す。読み出しのために canonical のミラーを復元・削除せず、実効 ObjectStore の保存値を使う。同期 I/O は既存 Tokio 文脈でも二重 runtime にしない。
- Native の変換入力は、ローカル保存先の一覧を1回の走査で取得する。リースと内容世代の照合は残し、リモート挿絵は従来どおりページ単位で取得する (issue #58)。
- SQLite 変換履歴は、話番号・見出し・本文のハッシュが一致すれば、本文の整合性を照合して空の差分を保存する。変換ごとの履歴行と既存の復元機能は維持する。
- 変換の private snapshot（`.narou-snapshot-*`）と private capability store は、ライブラリ本体の `.narou/db.sqlite` を gate authority として参照しない。共有 SQLite 接続が他スレッドでロック中でも変換は `conflicting live SQL authority` で失敗しない（issue #50）。
- Native のファイル変換は、個別 INI・ローカル設定・ライブラリ探索の I/O エラーを既定値として握り潰さず、呼び出し元へ返す。純粋なテキスト描画と Native I/O の構築を分離している。
- 個別 `setting.ini` は Native CLI / Web の変換子プロセスでも実効 ObjectStore から読み、SQLite 移行前の実ファイルが残っていても正準保存値を優先する。`novel_title` / `novel_author` を含む再編集・設定解除を反映し、読み出しのために既存ファイルを上書き・削除しない。YAML 管理とライブラリ外の読み出しは従来どおり（issue #37）。
- 挿絵の一時取り出しが途中で失敗した場合も、新規作成した完全／不完全ファイルを片付け、再試行時に不完全な画像を再利用しない。
- 挿絵の公開は既存ファイルを上書きしない方法で行い、取得中に別処理が作った画像は削除対象にしない。Native Web の保存済みテキストも要求専用の一時ファイルへ読み、名前付きテキストの SQLite オブジェクトだけが残る構成に対応する。
- 半角カナは Ruby版 NKF 相当の対応表と濁点・半濁点合成で全角化し、ルビの読みも `ﾛｰﾙﾌﾟﾚｲﾝｸﾞｹﾞｰﾑ` → `ロールプレイングゲーム` と変換する。半角句読点にも対応し、全角英数字や互換文字は変更しない（issue #31）
- `-o/--output` を direct convert に接続し、フォルダ部分を無視して保存先小説フォルダ配下へ出力する。複数 target 時は Ruby版同様 `basename (n).ext` を付ける
- `-i/--inspect` を clap / `main.rs` / `commands::convert` に接続し、`local_setting.yaml` の `convert.inspect=true` も Ruby版同様に direct convert の既定値として注入する
- `--no-open` と `convert.no-open=true` を direct convert に反映し、既定では最初に生成した出力ファイルの保存フォルダを開く
- `device` 設定が `text` 以外なら direct convert でも `OutputManager` 経由で ebook を生成し、`--no-epub` と `convert.no-epub=true` があれば Ruby版同様 txt のみに戻す
- `device=kindle` かつ `--no-mobi` / `convert.no-mobi=true` の場合は kindlegen を呼ばず EPUB 出力へ切り替える。`sample/novel` で `device: kindle` を一時設定して `convert --no-mobi 3` の `.epub` 出力を確認済み
- kindlegen の探索は AozoraEpub3 同梱 / PATH / Windows の Kindle Previewer 3 同梱版を順に見るようにし、Ruby版同様 exit code 2 のみをエラー扱いに寄せた。`sample/novel` で `device: kindle` の通常変換から `.mobi` 出力まで確認済み
- `--no-strip` を `OutputManager` まで通し、通常の Kindle 変換では kindlegen 後に SRCS セクションを除去するようにした。`sample/novel` で stripped `.mobi` が 1,676,009 bytes、`--no-strip` 時は 4,176,001 bytes となりサイズ差を確認済み
- `--make-zip` / `convert.make-zip=true` と `device=ibunko` を direct convert に接続し、i文庫 ZIP を生成できるようにした。ZIP には本文 `.txt`・`挿絵/*`・`cover.*` を同梱し、`sample/novel` で ZIP/EPUB 併産を確認済み
- `--no-zip` / `convert.no-zip=true` も direct convert に反映し、`sample/novel` で `--make-zip --no-zip 3` 実行時は EPUB のみ残ることを確認済み
- `--verbose` 未指定時は AozoraEpub3 / kindlegen の標準出力を抑止し、指定時のみ透過表示する。`sample/novel` で `device: epub` の通常変換では AozoraEpub3 行が出ず、`--verbose` 付きでは `Detected encoding = UTF-8` / `変換開始` が表示されることを確認済み
- `convert.add-dc-subject-to-epub=true` 時は DB タグから `convert.dc-subject-exclude-tags` を除いた値を EPUB 内 `standard.opf` の `<dc:subject>` へ埋め込む。DB lookup のみで判定するため小説 ID `0` でも Ruby版同様に tags を拾える。除外設定未作成時は Ruby版同様 `404,end` を自動保存し、`sample/novel` で `alpha` タグだけが埋め込まれ `end` は除外されることを確認済み
- direct `convert` 後の端末送信は従来の compat 経路と同じ `send_file_to_device` helper へ揃えた。`sample/novel` の `device: epub` 経路では副作用なく通ることを確認したが、Kindle/Kobo/Reader 実機での最終検証までは未了
- `convert.copy-to` / `convert.copy_to` と `convert.copy-to-grouping` の device/site グルーピングも direct convert へ接続し、`sample/novel` で `device=epub` + `copy-to-grouping=device,site` のコピー先生成を確認済み
- `convert.copy-zip-to` も direct convert へ接続し、`sample/novel` で `--make-zip 3` 実行時に ZIP のコピー出力を確認済み
- `convert.multi-device` があれば `device` より優先して複数端末へ順に変換する。Ruby版同様 `kindle` を先頭へ寄せ、無効な端末名は警告し、`sample/novel` で `convert.multi-device: epub,ibunko` により EPUB + ZIP 出力を確認済み
- 端末由来の設定 (`default.enable_half_indent_bracket`) は `narou setting device=` の変更時に保存し、変換時は Ruby版同様 `force.*` > `setting.ini` > `default.*` > オリジナル設定の順で解決する。変換時に端末関連設定を強制するのは `convert.multi-device` / Web UI の端末指定 / `--make-zip` のように端末を明示した変換だけで、`device` 設定から読んだ通常の変換では利用者の設定を上書きしない (2026-10 修正、issue #42)
- カスタム CSS (行高・二分アキ `.half_em_space`・前書き/後書きの装飾) は AozoraEpub3 のテンプレート配置に合わせて配置する。1.1.1 以降の改造版 (電書協レイアウト、`template/item/style/` がある) は `template/item/style_custom/font.css`、元祖レイアウト (`template/OPS/css/` がある) は `template/OPS/css_custom/vertical_font.css` に書く。古いバージョンで初期化済みのライブラリでも、カスタム CSS が無ければ初回変換時に補完する。`lite` feature の組み込みエンジンは同じ CSS を常に EPUB に同梱するため、`enable_half_indent_bracket` が実際に描画される (2026-10 修正、issue #42)
- `--ignore-default` / `--ignore-force` を `NovelSettings::load_for_novel_with_options` に渡し、`default.*` / `force.*` の適用を個別に無効化できるようにした
- DB 管理小説だけでなくファイルパス指定の textfile 変換も `commands::convert` に接続し、`--enc` による UTF-8 / Shift_JIS / EUC-JP 系のデコードと `enable_enchant_midashi` 推奨 INFO を追加した
- `report.txt` の互換監査で出た変換差分のうち、ローマ数字変換、分数/日付変換、明示設定時の漢数字+単位変換、`disable_alphabet_word_to_zenkaku`、root `replace.txt` の追加適用、Kindle 向け矢印/ZWS、iBooks 章見出し前 6 改行を実装済み。既存のカクヨム byte-for-byte fixture は維持している
- `narou list ... | narou convert` のようなパイプ入力に対応し、非TTYの標準入力から空白区切りの target を読み取って CLI 指定 target の末尾へ追加する
- 変換後に `調査ログ.txt` を常に保存し、`enable_inspect` が有効なときは行末読点状況とカギ括弧内改行状況を記録する
- `--inspect` 指定時は full display、未指定時は Ruby版同様に summary だけを出す
- `enable_erase_introduction` / `enable_erase_postscript` を section 変換に反映し、`enable_auto_indent` は Ruby版 `Inspector#inspect_indent` 相当の比率判定でのみ有効化する
- 表紙タイトル生成で Ruby版 `decorate_title` 相当を実装し、`enable_add_date_to_title` / `title_date_format` / `title_date_align` / `title_date_target` / `enable_add_end_to_title` を反映する。`$t` / `$s` / `$ns` / `$nt` / `$ntag` の拡張書式、`general_lastup` / `last_update` / `new_arrivals_date` / `convert` の日付対象、完結タグによる ` (完結)` 付与も対応
- Rust 拡張設定 `enable_strip_title_prefix` で、タイトル先頭に連続する `【…】` / `《…》` / `〈…〉` / `［…］` / `[...]` を除去可能（既定 `false`）。除去後の値を `database.yaml` / `toc.yaml` の `title` として一覧表示、作品内タイトル、出力ファイル名に統一し、取得元の値は `database.yaml` の追加フィールド `raw_title` に内部保持する。旧 Rust 版でも未知フィールドとして round-trip 保存される。小説フォルダ名は設定後に新規取得した作品だけ除去後タイトルで作成し、既存作品の `file_title` とフォルダ名は維持する。raw の告知だけが変化して除去後タイトルが同じ場合はタイトル更新として扱わない
- HTML `<img>` の挿絵は `.illustration_cache.yaml` に `source URL` / `mitemin ID` / `SHA-256 hash` の対応表を保存して再利用する。mitemin は Ruby版互換のため `挿絵/i618380.<ext>` のような ID 名を本文に出し、ID と hash の対応を保持する。mitemin 以外は同一バイト列なら `挿絵/<sha256>.<ext>` の hash 名で重複排除する。作品の挿絵 store 起動時は cache と `raw/*.html` の `<img src>` を使い、既存の hash 名や `section-index-count` 名の mitemin 画像を `iNNNN.<ext>` へ移行する。`n3352gq` で発生した `section-index-count` 名による重複保存・EPUB肥大化を修正し、古い section 変換 cache は `illustration-localization:v4` で無効化する。downloader の `illust_grep_pattern` 先取り保存も同じ store を使う。挿絵の実体はダウンロード時に取得するため、サイト定義に `illust_grep_pattern` が無いサイトは既定の `<img>` パターンで取得する (2026-10-08 修正)
- 前書き・後書き中の挿絵注記は Ruby版 `Helper.extract_illust_chuki` / `novel.txt.erb` と同様に作者コメント装飾の外へ分離する。AozoraEpub3 が単ページ画像として回転・再圧縮できるようになり、`n1980en`（592話・挿絵注記115件）の同一画像入力では Rust 版 EPUB 55,656,277 bytes、Ruby版 55,655,378 bytes までサイズ差が縮小した
- HTML 由来の story / section では Ruby版同様に `()` の暗黙ルビ推測を行わず、HTML `<ruby>` は `to_aozora` 経由の明示ルビとして保持する。`text` / `text/plain` / textfile では従来どおり `()` 暗黙ルビを処理する
- Windows の `\\?\\C:\\...\\AozoraEpub3.jar` 形式パスは Java classpath にそのまま渡すと失敗するため、Ruby版同様に jar の basename を current_dir 基準で渡すよう修正した。`sample/novel` で `device=epub` 実変換と `--no-epub` 抑止を確認済み
- Windows で `〜` / `～` / `−` / `‼` / `⁇` / `⁈` / `⁉` / variation selector や CP932/Windows-31J 未定義文字 (`♠` / `♡` / `♢` / `♣` / `𠮷` など) を含み、Java/AozoraEpub3 側で出力名がずれやすい小説パスは、AozoraEpub3 に本文・表紙・`挿絵/` を安全な一時ファイル名で渡し、生成後に本来の Unicode ファイル名へ戻す。検証用ライブラリの n5853lh で EPUB 生成を確認済み
- AozoraEpub3-JDK21 (1.6.x) は出力ファイルが `-dst` の **実パス** 配下かを検査するため、`-dst` が junction / シンボリックリンク / 8.3 短縮名 を含む形だと、実際には同じ場所でも `java.io.IOException: 出力パスが許可されたディレクトリ外です` で失敗する (検査は出力ファイルが未生成の時点で字句的に正規化したパスと比較されるため)。narou は `-dst` と入力パスを実パスへ解決してから渡す (一時ワークスペース使用時・通常出力時とも)。一時ワークスペースが `%TEMP%` 配下にある場合も同じ理由で失敗していた
- `lite` feature 有効時は、外部 AozoraEpub3 が見つからない場合に組み込み `epub_lite` エンジンへフォールバックする (設定 `convert.epub-engine` = `auto`/`lite`/`external` で選ぶ。設定ページの「一般」タブからも切替可。1 回だけなら環境変数 `NAROU_RS_EPUB_ENGINE=lite`/`=external` で上書き)（外部ツール (jar / `AozoraEpub3_Lite.exe`) が見つかればそちらを優先する。narou.rb と同じ挙動）。`device=epub` / `kobo` / `reader` / `ibooks` / `mobi` の中間 EPUB 生成を外部ツールなしで行える。**Java 版と同じ資産と組み立て**: `aozoraepub3dir` があれば `chuki_*.txt` (narou カスタム注記込み)・`gaiji/*.ttf`・`AozoraEpub3.ini` を読み、無ければ同梱の `preset/AozoraEpub3.ini.default` と `preset/custom_chuki_tag.txt.default` で同じフラグを再現する（利用者が `preset/AozoraEpub3.ini` / `preset/custom_chuki_tag.txt` を作っている場合はそちらが優先される。利用者設定は配布物に含まれないためセルフアップデートで消えない）（外字フォントだけは同梱できないので入らない）。Lite の公開パイプライン (`collect_assets` / `decorate_image_tags` / `reflow_image_sections` / `build_title_page_markup` / `append_gaiji_assets` / `build_metadata`) を CLI と同じ順で使う。挿絵は書き出し時に 1 枚ずつ読み、Java と同じ前処理 (余白除去・リサイズ・回転) をかける。実データ検証: 検証用ライブラリの n0421du (401セクション) で Java 版 `AozoraEpub3.jar` の出力と **422/423 ファイルがバイト完全一致**（`aozoraepub3dir` 未設定でも **419/423**）、挿絵入りでも **425/426 がバイト完全一致**。残差は `dcterms:modified` のみ (Java はローカル時刻に `Z`、Lite は UTC) 濁点フォント (`vertical_font_with_dakuten.css` + `DMincho.ttf`) は外部ツールと同じ内容を組み込みエンジンにも渡す。設定 `convert.epub-font` = `auto`(濁点注記のある小説だけ)/`always`(本文全体を DMincho、`U+3000` を描けない Reader 向け) で選ぶ。組み込みエンジンは narou カスタム CSS (`denshokyo_font.css` = 電書協レイアウトの `font.css` 相当) を **常に** EPUB へ同梱する。これが無いと `.half_em_space` (二分アキ)・行高・前書き/後書きの装飾が効かず、`enable_half_indent_bracket` を有効にしても見た目が変わらない (2026-10 修正、issue #42)。通常版 (非 GPL / `VARIANT=standard`、`lite` feature なし) には組み込みエンジンが含まれないため、Web UI は `convert.epub-engine` の「組み込み」を利用不可として表示し、新たな `lite` 選択を `self-update.variant=gpl` の案内つきで拒否する。既存設定や `NAROU_RS_EPUB_ENGINE=lite` で通常版から変換した場合も同じ案内を含むエラーを返す (issue #81)。
- 挿絵の自動回転は `convert.rotate-image` (`auto`/`0`/`1`/`2`) で制御する。`auto` (既定) は AozoraEpub3.ini の `RotateImage` に従い、`0` は回転しない、`1`/`2` は横長挿絵を +90°/−90°。組み込みエンジン・外部 `AozoraEpub3_Lite.exe` (`-i` で差し替えた一時 INI を渡す。インストール先の INI は書き換えない)・Worker の `download.epub` に効く。Java 版 `AozoraEpub3.jar` は INI パス指定を持たず、インストール先 INI を書き換える方針ではないため本設定は効かない (jar で同じ挙動にするには AozoraEpub3.ini 側を変更する)
- 挿絵の圧縮は `convert.image-compress` (`true`/`false`、既定 false) で制御する。有効時は透過の無い PNG / BMP / WebP を JPEG に変換し、JPEG は再圧縮して元より小さい場合だけ採用する (AozoraEpub3_Lite v0.1.7 の ImageCompress 相当)。`convert.image-jpeg-quality` (1〜100、既定 80)、`convert.image-max-width` / `convert.image-max-height` (ピクセル、0 で制限なし) が連動する。組み込みエンジン・外部 `AozoraEpub3_Lite.exe`・Worker の `download.epub` に効き、Java 版 `AozoraEpub3.jar` には効かない。無効時の EPUB 出力は従来とバイト一致する
- Worker のストリーミング EPUB も共通設定から横書き・挿絵の有無・濁点フォント・行高を反映し、CSS / フォント資産を実際に埋め込む。本文・XHTML・画像は immutable stage から順に供給し、完成 EPUB・全話本文・全画像を保持しない。表紙画像も処理結果を stage に固定して書き出しで再利用する。変換 API の端末指定は EPUB のみ受理し、非対応端末と個別 `enable_inspect` は明示的に拒否する。
- 表紙候補は作品ルートの `cover.jpg` → `cover.png` → `cover.jpeg` の順で探す。Worker は明示的な表紙だけを選び、本文の先頭の挿絵を表紙へ昇格させない。バーチャル小説も自身の表紙を使い、先頭メンバーの挿絵を本文から取り除かない。保存済みの元データは変更せず、EPUB を再ダウンロードすると反映する。

**注**: EPUB/MOBI 生成は AozoraEpub3 (Java 版 `AozoraEpub3.jar`、または Rust 製代替 [AozoraEpub3_Lite](https://github.com/Rumia-Channel/AozoraEpub3_Lite)) と kindlegen への依存がある。`aozoraepub3dir` 設定は jar を優先し、無ければ `AozoraEpub3_Lite.exe` / `AozoraEpub3.exe` バイナリを受理する (`canonicalize_aozoraepub3_tool_path`)。詳細は `docs/aozora_lite_evaluation_2026-08-23.md`。

---

### 5. `list` — ✅ 完了

> 現在管理している小説の一覧を表示します

| オプション | 短縮 | 型 | デフォルト | 説明 | Rust |
|-----------|------|-----|-----------|------|:----:|
| `--latest` | `-l` | flag | false | 最終更新日の新しい順（降順）でソート | ✅ |
| `--gl` | — | flag | false | 更新日ではなく最新話掲載日を使用 | ✅ |
| `--reverse` | `-r` | flag | false | 表示順を反転（`--latest` と併用すると昇順） | ✅ |
| `--url` | `-u` | flag | false | URL 表示 | ✅ |
| `--kind` | `-k` | flag | false | 小説種別表示 (短編/連載) | ✅ |
| `--site` | `-s` | flag | false | サイト名表示 | ✅ |
| `--author` | `-a` | flag | false | 作者名表示 | ✅ |
| `--filter VAL` | `-f` | string | — | フィルタ: `series`/`ss`/`frozen`/`nonfrozen` | ✅ |
| `--grep VAL` | `-g` | string | — | テキスト検索。`-` prefix で NOT | ✅ |
| `--tag [TAGS]` | `-t` | string | — | タグ表示/フィルタ | ✅ |
| `--echo` | `-e` | flag | false | パイプ時も人間可読出力 | ✅ |
| limit | | int | — | 表示数上限 | ✅ |

**Rust 実装**:
- `limit` positional、`--latest` / `--gl` / `--reverse`、列追加オプション (`--url` / `--kind` / `--site` / `--author`) を実装
- `--latest` は `last_update` 降順（`--gl` 併用時は `general_lastup` 降順）、`--reverse` 併用時は昇順。Ruby版 `Database#sort_by` の既定動作に合わせる（Issue #21）。
- `--filter` は `series` / `ss` / `frozen` / `nonfrozen` の複数指定と Ruby版相当の不正値エラー (終了コード127) に対応
- hidden 互換オプション `--frozen` も受理し、`--filter frozen` 相当として扱う
- `--grep` は AND / `-word` の NOT 検索に対応
- `--tag` は無引数でタグ列表示、引数付きで全指定タグを含む小説に絞り込む
- TTY では人間可読一覧、pipe / redirect 時は ID のみ、`--echo` 時はヘッダ付き一覧を出力する
- `.narou/freeze.yaml` に基づく凍結表示、6時間以内更新の色分け、`tag_colors.yaml` によるタグ色付けを実装

---

### 6. `setting` — ✅ 完了

> 各コマンドの設定を変更します

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--list` | `-l` | flag | false | 現在の設定一覧表示 |
| `--all` | `-a` | flag | false | 全設定可能変数を表示 |
| `--burn` | — | flag | false | 共通設定を小説別 setting.ini に焼き込み |

**使用形式**:
```
narou setting name=value   # 設定
narou setting name=        # 削除
narou setting name         # 読み取り
```

**設定スコープ**:
- `local_setting.yaml` (プロジェクトローカル)
- `~/.narousetting/global_setting.yaml` (グローバル)
- `default.*` = 未設定小説のデフォルト値
- `force.*` = 全小説の強制上書き値
- `default.*` / `force.*` は `convert` の小説・テキスト入力の両経路で共通設定ストアから取得し、`--ignore-default` / `--ignore-force` で個別に無効化できる（Issue #22）。
- `global_setting` は SQLite 管理の対象外とし、storage-backend が `sqlite` でも `~/.narousetting/global_setting.yaml` を維持する (narou.rb 互換・ライブラリ間で共有するため)。旧ビルドが DB へ取り込んで退避した分は、ファイルが無ければ初回読み出しで復旧する
- local / global 設定の入出力は `src/db/settings.rs` → `Inventory` に統一する。SQLite 利用時は `app_state`、legacy YAML 利用時は従来の設定ファイルに保存し、双方で同じキー・型を扱う。
- Web の設定フォームは未設定・明示 false・明示 true を区別し、変更項目と表示時の期待値だけを送る。保存先ごとに CAS で更新し、競合は HTTP 409。未送信項目・未知キーは保持し、未変更保存は書き込まない。
- native の `s3.*` / `sqlite.mirror-files` 変更は長命な Web ストアとの差を避けるため再起動が必要。保存 API と外部変更 watcher が再起動へ接続し、失敗時は保存済み／手動再起動が必要という状態を返す。

**主要 local_setting 項目**:

| 設定名 | 型 | 説明 |
|-------|-----|------|
| `device` | select | 対象端末 (kindle/kobo/epub/ibunko/reader/ibooks) |
| `hotentry` | boolean | hotentry 自動生成 |
| `concurrency` | boolean | 並列DL+変換 |
| `logging` | boolean | ログ保存 (コンソール出力を `log/` にも追記) |
| `update.interval` | float | 更新時の作品開始間隔 (秒、全ドメイン共通、最小2.5) |
| `update.strong` | boolean | 同日更新時の内容チェック |
| `update.disabled-author-tracking` | boolean | 一括更新・定期更新後の追跡作者からの新作品追加を停止（Native / Worker 共通） |
| `update.convert-only-new-arrival` | boolean | 新着時のみ変換 |
| `update.sort-by` | select | 更新順ソートキー |
| `update.max-parallel-domains` | integer | ドメイン別並列DLのワーカー数 (既定4、1で逐次) |
| `update.auto-schedule.enable` | boolean | 自動更新スケジューラ有効 |
| `update.auto-schedule` | string | スケジュール時刻 (HHMM, カンマ区切り) |
| `update.auto-schedule.timezone` | string | 自動アップデートの HHMM を評価する IANA タイムゾーン (Worker 既定 `Asia/Tokyo`) |
| `convert.copy-to` | directory | 変換ファイルのコピー先 |
| `convert.copy-zip-to` | directory | ZIP ファイルのコピー先 |
| `convert.copy-to-grouping` | multiple | コピー先のグルーピング |
| `convert.no-open` | boolean | 変換後にフォルダを開かない |
| `convert.inspect` | boolean | 常に調査ログ表示 |
| `convert.multi-device` | multiple | 複数端末同時変換 |
| `convert.filename-to-ncode` | boolean | 出力ファイル名にNコード使用 |
| `convert.make-zip` | boolean | i文庫 ZIP 作成 |
| `download.interval` | float | 話間DL ウェイト (秒) |
| `download.wait-steps` | integer | N話ごとに長待機 |
| `download.use-subdirectory` | boolean | サブディレクトリ使用 |
| `send.without-freeze` | boolean | 送信時に凍結除外 |
| `economy` | multiple | 省容量設定 (cleanup_temp/send_delete/nosave_diff/nosave_raw) |
| `guard-spoiler` | boolean | DL時の話名非表示 |
| `auto-add-tags` | boolean | サイトタグ自動追加 |
| `tag.attributes-enabled` | boolean | 属性タグ機能を有効にする。既定 false。OFF 中も分類は保存し、表示・検索には使わない |
| `tag.show-novel` | boolean | CLI と Web UI で小説属性を表示する。既定 false |
| `tag.show-manga` | boolean | CLI と Web UI で漫画属性を表示する。既定 true |
| `time-zone` | string | YAML に timezone がないサイト日時の既定タイムゾーン |
| `user-agent` | string | カスタム User-Agent |
| `webui.theme` | select | WebUI テーマ |
| `webui.new-tag-color` | select | 新規タグの既定色。`default`/未設定時は自動色ローテーション |
| `queue.max-retries` | integer | 失敗 job を `available_at` 付きで自動再投入する最大回数。`0` でリトライ無効。既定 `3` |
| `queue.retry-backoff` | string | リトライ時の待機秒数をカンマ区切りで指定（`s`/`m`/`h` 単位可、例: `1m,5m,15m`）。要素数を超えて失敗したときは最後の値を再利用。既定 `1m,5m,15m` |
| `narou-compat` | boolean | (Rust 拡張) SQLite 管理時も `.narou/*.yaml` をファイルとして維持し narou.rb との前方互換を保つ。OFF (既定) で完全 SQLite 移行 |

**主要 global_setting 項目**:

| 設定名 | 型 | 説明 |
|-------|-----|------|
| `aozoraepub3dir` | directory | AozoraEpub3 の場所 |
| `line-height` | float | 行の高さ |
| `difftool` | string | 外部 diff ツールパス |
| `difftool.arg` | string | diff ツール引数 (%OLD, %NEW) |
| `no-color` | boolean | カラー表示無効 |
| `server-port` | integer | Web サーバーポート (+1 は WebSocket) |
| `server-bind` | string | Web サーバーバインドアドレス |
| `server-basic-auth.*` | bool/str | Basic 認証設定 |
| `over18` | boolean | 18+ フラグ（未設定時は初回のみ確認、`false` 明示時はR18取得を中止） |
| `self-update.variant` | select | セルフアップデートで取得するリリース variant（`gpl` = GPL版（AozoraEpub3_Lite 組み込み・GPL-3.0） / `standard` = 通常版（外部 AozoraEpub3・BSD））。未設定なら実行中のビルドと同じ variant |

**実装済み (Rust)**:
- `local_setting.yaml` / `global_setting.yaml` の読み書き (`Inventory`)
- 設定値のバリデーション (型チェック、選択肢チェック、boolean の true/false 厳密化)
- `default.*` / `force.*` / `default_args.*` は既知の original setting / command 名だけ受理し、未知名を拒否
- `default_args.trace` / `default_args.console` を含む Ruby 由来の command 名を受理
- `webui.table.reload-timing` / `webui.theme` / `webui.new-tag-color` など hidden select 項目でも選択肢チェックを実施
- Windows の Web UI で directory 設定を保存する際、`fs::canonicalize` が返す `\\?\UNC\` を通常の `\\server\share` 形式へ戻し、`convert.copy-to` などの UNC パスを保持
- `--list` 現在値一覧表示
- `--all` 全変数表示
- `setting -a` では hidden 項目に加え、`default.*` / `force.*` / `default_args.*` を型・説明付きで Local Variable List に列挙
- `--burn` は個別 `setting.ini` を ObjectStore 経由で読み書きし、SQLite とファイルの設定を分岐させない
- `--burn` の確認プロンプトと tag ターゲット展開
- `name` 読み取り、`name=value` 設定、`name=` 削除
- 不明変数名のエラー、古い変数の掃除削除
- エラー数を終了コードとして返す
- `apply_force_and_default_settings` で変換時の `force.*/default.*` をフラットキーから正しく解決
- `device` 変更時の関連設定の自動反映（Ruby の `RELATED_VARIABLES` に合わせて `default.enable_half_indent_bracket` を変更）
- `time-zone` をローカル設定として追加。`webnovel/*.yaml` の `timezone` がないサイトで、タイムゾーン表記なしの日時を内部時刻へ変換する際の既定値として使う。DB YAML への日時保存は narou.rb 互換の JST timestamp 形式を維持する

---

### 7. `freeze` — ✅ 完了

> 小説の凍結設定を行います

| オプション | 短縮 | 型 | デフォルト | 説明 | Rust |
|-----------|------|-----|-----------|------|:----:|
| `--list` | `-l` | flag | false | 凍結小説一覧 | ✅ |
| `--on` | — | flag | false | 強制凍結 | ✅ |
| `--off` | — | flag | false | 強制解除 | ✅ |
| targets | | Vec\<String\> | — | 対象小説 | ✅ |

**実装済み動作**:
- デフォルトはトグル動作 (凍結→解除、未凍結→凍結)
- `--on` で強制凍結
- `--off` で強制解除
- `--list` / `-l` で凍結済み一覧表示 (`list --frozen` に委譲)
- 解除時は `frozen` タグだけを取り除き、`404` や利用者のタグは保持する
- 引数なし時はヘルプ表示
- タイトル付きメッセージ: `タイトル を凍結しました` / `タイトル の凍結を解除しました`
- 凍結集合は YAML 管理では `.narou/freeze.yaml`、SQLite 管理では Inventory 経由の `app_state('inv','freeze')` に保存する。Rust 拡張として凍結・解除時に `frozen` タグも同期する（Ruby 版は凍結集合だけを更新する）。古いタグだけの凍結もトグル・解除できる。ダウンロード後の `--freeze`、404・ダイジェスト変更時の自動凍結も同じ保存先とタグ同期を使う
- `tagname_to_ids` と `Downloader.get_data_by_target` 相当で ID/Nコード/URL/タイトル/別名/タグ名を解決

---

### 8. `tag` — ✅ 完了

> 各小説にタグを設定及び閲覧が出来ます

| オプション | 短縮 | 型 | デフォルト | 説明 | Rust |
|-----------|------|-----|-----------|------|:----:|
| `--add TAGS` | `-a` | string | — | タグ追加 (スペース区切り) | ✅ |
| `--delete TAGS` | `-d` | string | — | タグ削除 | ✅ |
| `--color COL` | `-c` | string | auto | タグ色設定 | ✅ |
| `--clear` | — | flag | false | 通常タグをクリア (属性タグは保持) | ✅ |
| targets | | Vec\<String\> | — | 対象小説 | ✅ |

**Rust 実装**:
- 引数なしでタグ一覧表示、タグ名のみ指定時は Ruby版同様 `list --tag` 相当の検索へ委譲
- `--add` / `--delete` はスペース区切り複数タグを処理する。属性タグの追加・削除は拒否し、`--clear` でも属性を保持する
- `--color` は `green/yellow/blue/magenta/cyan/red/white` を受け付け、無効色は Ruby版同様に警告して無視する
- `tag_colors.yaml` の保存順を保持しつつ、`webui.new-tag-color` 未設定または `default` 時は自動色ローテーション (green→yellow→blue→magenta→cyan→red→white)、色名指定時は新規タグへ固定色を割り当てる
- 追加タグの禁止文字 `:;"'><$@&^\\\|%/\`` と禁止語 `hotentry` を Ruby版相当に検証する
- 編集後は `現在のタグは ... です` を表示し、タグ名/`tag:NAME`/ID/URL/Nコード/タイトル/alias のターゲット解決に対応

**お気に入りタグ (issue #46 の要望、2026-10 追加)**:
- Web UI の「タグの編集」画面でお気に入りタグを登録し、検索なしで選べるようにする
- 保存先は在庫の `favorite_tags` キー (Native は `.narou/favorite_tags.yaml` / SQLite `app_state('inv','favorite_tags')`、Worker は D1 の同じキー)。登録順は保持する
- 共有モデルは `src/application/favorite_tags.rs`、native のストアは `src/native/favorite_tags.rs`、Worker の D1 ストアは `worker_entry/src/favorite_tags.rs`
- API: `GET /api/favorite_tags` (現在の登録一覧)、`POST /api/favorite_tags` (`action`: `add` / `remove` / `clear` / `reorder`、native は `src/web/favorite_tags.rs`、Worker は `worker_entry/src/favorite_tags.rs`)。`reorder` は指定された既知タグの位置同士だけを入れ替え、未指定タグの位置を保持する
- タグ色とは独立した設定。お気に入りに登録しても色は変わらず、色を変えてもお気に入りは外れない
- 保存形式・要求の検証・操作の適用は共有モデルに集約する。旧形式のタグ配列と `{tags: [...]}` を読み、数字だけのタグ名も文字列として保持する。未知の `action` は 400、壊れた在庫は 503 とし、空の一覧で上書きしない
- Worker の同時更新は読み取った raw snapshot に対して CAS を行い、競合時は最新状態へ同じ操作を再適用する。Native の Inventory 更新も含め、別操作で登録されたタグを失わない
- 変更時は `favorite_tags.reload` で各画面へ通知する。ブラウザ内の保存は操作順に直列化し、保存中に届いた別画面の変更通知も最後に再取得する。お気に入り優先表示はこの登録リストの順であり、小説の ID 順ではない
- CLI には対応コマンドが無い (Web UI 専用の設定)

**タグの登録順 (issue #46 の要望、2026-10 追加)**:
- Web UI のタグ一覧の並び順「登録順」は、各タグが付いた小説のうち ID が最小のものを登録順としていたため、古い小説へ後からタグを付けたときや ID の小さいほうへ後からタグを追加したときには「タグがライブラリへ入った順」と食い違っていた
- タグごとにグローバルな連番を振り、在庫の `tag_sequence` キー (Native は `.narou/tag_sequence.yaml` / SQLite・Worker は `app_state('inv','tag_sequence')`) へ保存する
- 既存ライブラリには連番が無いので、最初の書き込みで最小小説 ID → タグ名の順にバックフィルし、以後の新しいタグは登録順の末尾に足す
- 共有モデルは `src/application/tag_sequence.rs`、native のストアは `src/native/tag_sequence.rs`、Worker の D1 ストアは `worker_entry/src/tag_sequence.rs`。native の書き込み時の更新は `src/db/database.rs`、Worker は `worker_entry/src/d1_repository.rs` で行う
- 連番表の更新は作品と同じ直列化境界の中で行う (Native は同じトランザクション / ファイルロック、Worker は同じ D1 batch)。別の境界で更新すると「作品を保存した順」と「連番を振った順」がずれるため、分けては行わない

---

### 9. `remove` — ✅ 完了

> 小説を削除します

| オプション | 短縮 | 型 | デフォルト | 説明 | Rust |
|-----------|------|-----|-----------|------|:----:|
| `--yes` | `-y` | flag | false | 確認スキップ | ✅ |
| `--with-file` | `-w` | flag | false | ファイルも削除 | ✅ |
| `--all-ss` | — | flag | false | 全短編小説を対象 | ✅ |
| targets | | Vec\<String\> | — | 対象小説 | ✅ |

**Rust 実装**:
- デフォルトは Ruby版同様 DB index のみ削除し、保存フォルダは残したまま `toc.yaml` だけ削除する
- `--with-file` で小説保存フォルダを完全削除する
- CLI / Native Web UI とも、保存ファイルが多い作品の削除時の長い待ち時間を短縮する。削除範囲、他作品の保護、使用中の読み取りが終わるまで削除しない挙動は維持する。
- SQLite 管理時は小説データが `objects` テーブルにも入っているため、削除時はストレージ側のオブジェクトも同時に消す（`--with-file` は小説プレフィックス配下を全削除、オプションなしは `toc.yaml` のみ）。残すと次回の DL が「本文は取得済み」と判断してファイルを書き戻さず、変換が `section file not found` で失敗する
- `--yes` 未指定時は Ruby版 `Input.confirm` 相当で削除確認を出す
- `--all-ss` で `novel_type == 2` の短編を全選択する。短編が存在しない場合は `短編小説がひとつもありません` を表示する
- tag 展開、alias/タイトル/URL/Nコード解決、freeze.yaml ベースの凍結判定、`.narou/lock.yaml` が存在する場合の変換中チェックを実装

---

### 10. `diff` — ✅ 完了

> 更新された小説の差分を表示します

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--number NUM` | `-n` | int | 1 | 差分番号 (1=最新) |
| `--list` | `-l` | flag | false | 差分一覧表示 |
| `--clean` | `-c` | flag | false | 指定小説の差分全削除 |
| `--all-clean` | — | flag | false | 凍結以外の全差分削除 |
| `--no-tool` | — | flag | false | 外部 diff ツールを使わない |
| `-N` (数値) | — | int | — | `-n N` の短縮形 |
| `--history` | — | flag | false | (P4b) SQLite版バージョン履歴一覧 |
| `--show ID` | — | int | — | (P4b) 指定バージョンの保存済み差分表示 |
| `--restore ID` | — | int | — | (P4b) 指定バージョンへ復元 (copy-forward・新ヘッド記録) |
| `--merge-from ID` | — | int | — | (P4b) 指定バージョンを作業セットへマージ |
| `--merge-sections LIST` | — | str | — | (P4b) `--merge-from` の対象話制限 (カンマ区切り) |

> P4b オプションは SQLite バックエンド有効時のみ動作する。履歴は convert 実行時に自動スナップショットされ、保持数は将来 `diff.history-limit` で制御予定。`--restore` / `--merge-from` はリレーショナル作業セットに加えて ObjectStore の TOC・本文を更新し、古い話のキーを削除する。ファイル出力はミラー設定に従う。`--clean` は差分キャッシュに加えて SQLite バージョン履歴も全削除する。実ファイル側に残る旧形式の空の履歴ディレクトリも、同じ作品の書き込み排他内で除去する。通常ファイルや別作品へ抜けるパスは消さない。
| target | | string | — | 小説指定 (省略時=最終更新) |

**実装状況**:
- `-n/--number` と `-N` 短縮形、`-l/--list`、`-c/--clean`、`--all-clean`、`--no-tool` を実装済み
- 差分バージョン指定 `YYYY.MM.DD@HH.MM.SS` / `;` 区切りに対応
- セクション YAML からの一時テキスト生成、外部 diff ツール統合、内蔵差分ビューアを実装済み
- 既定対象は最新更新の小説で、差分キャッシュは `本文/cache/<version>/` に配置する
- `--clean` / `--all-clean` は SQLite のミラー無効時も DB 内の差分と実フォルダの空の旧バージョンディレクトリを片付ける。物理削除も元の作品の書込み権限内で行い、別作品へのリンクを辿らない。
- Web API: `GET /api/diff_history?id=N`（バージョン一覧）、`GET /api/diff_show?id=N&version=V`（保存済み差分）、`POST /api/diff_restore` / `POST /api/diff_merge`（`{target, version, sections?}`）を追加。`api_diff` 応答に `history` フィールドを追加（既存キー不変）

---

### 11. `send` — ✅ 完了

> 変換したEPUB/MOBIを電子書籍端末に送信します

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--without-freeze` | `-w` | flag | false | 凍結小説を除外 |
| `--force` | `-f` | flag | false | タイムスタンプ無視で強制送信 |
| `--backup-bookmark` | `-b` | flag | false | ブックマークバックアップ (KindlePW) |
| `--restore-bookmark` | `-r` | flag | false | ブックマーク復元 |
| device | | string | — | 端末名 (kindle/kobo/等)。省略時=設定値 |
| targets | | Vec\<string\> | — | 対象。省略時=全小説 |

**Rust 実装**:
- `src/commands/send.rs` で Ruby版 `send.rb` の外部挙動を実装
- 先頭引数の device 指定、`narou setting device=<device>` からの既定端末選択、device 未指定時の Ruby準拠エラー文を実装
- `--without-freeze` / `--force` / `--backup-bookmark` / `--restore-bookmark` を実装
- `send.without-freeze` / `send.backup-bookmark` 設定を反映
- target 省略時は全小説を対象にし、`hotentry=true` なら `hotentry` も自動送信対象に追加
- tag 展開、alias/タイトル/URL/Nコード解決、hotentry 送信、先頭ファイルのタイムスタンプ比較によるスキップを実装
- Kindle/Kobo/Reader の USB documents 転送に対応
- Kindle の `.sdr/*.azw3{f,r}` 栞ファイルのバックアップ/復元を Ruby の `misc/bookmark/<device>/...` 配置に合わせて実装

---

### 12. `mail` — ✅ 完了

> 変換したEPUB/MOBIをメールで送信します

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--force` | `-f` | flag | false | 全ての小説を強制送信 |
| targets | | Vec\<string\> | — | 対象。`hotentry` 指定可 |

**Rust 実装**:
- `mail_setting.yaml` の読み込み、未作成時の preset コピー、初回作成時の `last_mail_date` 初期化を実装
- 設定不完全時は Ruby版同様に設定ファイルのフルパス付きでエラーを表示
- target 省略時は `.narou/freeze.yaml` を優先しつつ `frozen` タグも補助的に認識して凍結以外の全小説を対象にし、`last_mail_date` と `new_arrivals_date` を比較して未送信分だけ送る
- `hotentry` 特別扱い、tag 展開、alias / タイトル / URL / Nコード解決に対応
- 送信中は `メールを送信しています...` の進捗表示を行い、成功時に `last_mail_date` を更新する
- `smtp` 経路では preset に含まれる `via_options.domain` を EHLO 名へ反映し（TLS の SNI・証明書検証は `via_options.address` のホスト名を使う）、`authentication` は `:plain` / `:login` / `:xoauth2` を受理する
- `smtp` の TLS 解釈は Ruby/Pony 寄りに拡張しつつ、narou.rs では既定で TLS 必須にした。`ssl` / `tls` / `enable_starttls` / `enable_starttls_auto` は継続受理し、`allow_insecure: true` / `mail.smtp.allow_insecure` と `tls_skip_verify: true` / `mail.smtp.tls_skip_verify` を明示した場合だけ平文SMTP・opportunistic STARTTLS・証明書検証無効化を許可する
- message 生成では `reply_to` / `cc` / `bcc` を受理し、複数宛先は YAML sequence またはカンマ区切り文字列で解釈する
- 添付ファイル名は `mail_setting.yaml` の `attachment_filename_pattern` / `attachment_filename_replacement`、または local setting の `mail.attachment-filename-pattern` / `mail.attachment-filename-replacement` で正規表現置換できる。`mail_setting.yaml` 側を優先し、未設定時は従来どおり変換済みファイル名をそのまま使う
- `tests/mail_e2e.rs` でローカル SMTP listener を使った end-to-end 検証を行う
  - `smtp` 経路で送受信双方が期待どおり動くことを確認 (From / To / Subject / body / Content-Type / 添付ファイル名)
  - `Content-Disposition` の `filename*0*=` / `filename*1*=` 分割を含む RFC 2231 / RFC 5987 エンコード下でも元ファイル名が保持されること、および添付ファイル名の正規表現置換が反映されることを検証
  - CC / 複数宛先の分割、`last_mail_date` 差分送信、既定の安全既定 (平文 SMTP は `allow_insecure: true` 明示 opt-in が必須) も網羅

**補注 (完了一覧の「不足動作」ではなく実装上の事実)**:
- narou.rs の `mail` 実装は `via: smtp` のみ対応で、Ruby版 Mailer/Pony が持つ sendmail 等の代替経路は未対応。`mail_setting.yaml` の `via` に smtp 以外を指定すると明示的にエラーを返す
- 実 SMTP end-to-end は `tests/mail_e2e.rs` で自動検証済み。TLS ハンドシェイク全体 (STARTTLS / Wrapper / 証明書検証) は再現に自己署名証明書が必要なため平文経路のみ自動テストでカバーしているが、TLS ClientHello の SNI が `domain` ではなく `address` を使うことは `src/mail.rs` の単体テストで検証している

---

### 13. `web` — 🟡 部分

> WEBアプリケーション用サーバを起動します

| オプション | 短縮 | 型 | デフォルト | 説明 | Rust |
|-----------|------|-----|-----------|------|:----:|
| `--port PORT` | `-p` | int | 未指定時は global `server-port` / 初回はランダム保存 | サーバーポート | ✅ |
| `--no-browser` | `-n` | flag | false | ブラウザ自動起動抑制 | ✅ |
| `--hide-console` |  | flag | false | Windows でコンソールを出さずタスクトレイ常駐 | ✅ |

**実装済み動作**:
- `--port` 未指定時は Ruby版同様 global `server-port` を使い、未設定ならランダムポートを採番して保存する
- Native の起動時の話数補完は作品情報をまとめて読み、作品ごとに同じ YAML 全体を再解析しない。補完の書込みは従来どおり作品単位の元の書込み権限を検証する。
- Native の一覧・バックアップ等の reader は共有 namespace ロックと gate 更新の直列化を使い、読み取り同士の一時的な競合を423として返さない。公開・削除との排他、閉鎖済み gate と失効 epoch の拒否は維持する。Windows のロックはハンドル破棄前に明示解放する。
- Native の転送・削除回復は atomic write 用の内部一時ファイルを確定 gate として列挙しない。作品内の同じ接頭辞の利用者ファイルは保持し、壊れた確定 gate の拒否は維持する。
- Workers の EPUB 配信は元の要求の切断通知を準備処理・上流ヘッダ待ち・本文ストリームへ伝え、上流 fetch の中止後にメモリ枠を解放する。reader は通常終了時に解放し、中断で後片付けできない場合は元の30秒リースで自然失効する。ローカル契約は実service bindingの取消で検証し、dev TCP bridgeの切断を通知受信の証拠としない。
- Workers の小説一覧・作品情報・タグ件数は D1 の読み取りだけで応答し、作品ごとにリースを作らない。転送・削除で閉鎖された対象は D1 の同じ読み取り単位で拒否する。本文と EPUB のリースは維持する。
- global `server-bind` を読み、未設定時は `127.0.0.1` に bind する（`localhost` は `127.0.0.1` 扱い）
- WebSocket サーバーは HTTP と別に `server-port + 1` で起動する
- 初回起動時は Ruby版同様にファイアウォール許可と停止方法の案内を表示し、`server_setting.yaml` に起動済みフラグを保存する
- global `server-basic-auth.*` が有効な場合は HTTP/WS の両ルータで Basic 認証を要求する
- hidden global `server-basic-auth.require-for-external-bind` は narou.rs 独自の外部公開ガード。既定値 `true` の間は `0.0.0.0` / 公開bindで Basic 認証未設定の起動を拒否し、`false` にするとこのガードだけ解除する（Web UI には表示しない）
- hidden global `server-reverse-proxy.enable` は narou.rs 独自の reverse proxy モード。既定値 `false` で、`true` にすると nginx 等の前段 proxy が付ける外側の Host / Origin を受け入れ、same-origin の `/ws` 接続を使う（Web UI には表示しない）
- global `server-add-accepted-hosts` は HTTP の `Host` ヘッダに追加で許可するホストのリスト（カンマ区切り）。`*.example.com` 形式の安全なワイルドカードに対応し、unsafe なパターン（`*` 単独、`*.com`、末尾ワイルドなど）は警告ログを出して無視。既定の許可集合（bind host + loopback + 自ホスト名）はそのまま残り、追加ホストだけを opt-in で広げる
- hidden global `server-max-targets-per-request` は Web UI が 1 リクエストで送れる小説 ID の最大数。既定値 `100000`、未設定または 0 以下は既定にフォールバック（Web UI には表示しない）。蔵書数が極端に多い環境で `narou setting server-max-targets-per-request=200000` のように上書きできる（`server-*` は変数名から自動で global スコープに振り分けられる）
- API の単体・一括凍結/解除は凍結集合と `frozen` タグを同期し、一覧とタグメニューを再読込する。選択中の行を右クリックした「凍結 or 解凍」は選択全件を個別にトグルし、選択外の行ではその1件だけを対象にする。上部メニューの「凍結」「凍結を解除」は選択全件を指定状態へ揃える。選択外の凍結や `404`・利用者タグは保持する
- queue worker が `.narou/queue.yaml` 永続キューを読み書きし、download / update / auto_update / convert / send / backup / mail の queued job を別プロセスまたは worker 内処理で実行する。Ruby版同様 `pending` / `running` を分けて保持し、legacy `cmd` / `args` / `meta` / `status` / `created_at` / `started_at` を維持したまま復元できる。`concurrency` 有効時は外部通信あり(download/update/auto_update)とその他(convert/send/backup/mail)を別 lane で並列実行し、無効時は全 job を投入順に逐次実行する
- 外部 API v2 は通常の取得・更新キューを利用する。`POST /api/v2/jobs` は `kind: download|update`・対象の配列（1〜100 件）・任意の `force` を受け付け、対象ごとの投入結果とジョブ ID を返す。`GET /api/v2/jobs/{id}` は共通状態・進捗・失敗理由・作品 ID と新着話を返す。v1 の読み取りと `/api/read/v1` は変更しない。
- Workers の更新は上記 `update` 節の取得専用4レーンを使う。`GET /api/jobs/{id}` の任意の診断項目 `site_key`・`normalized_target`・`waiting_reason`・`acquisition_lane` で、同系列待ち・空き枠待ち・配信待ち・容量待ちを区別できる。配信トークンは返さない。
- Workers では時間のかかる目次の取得をページ単位で再開する。先頭ページは再確認し、同じジョブ・ログイン・サイト定義の解析済みページだけを再利用する。再開しても目次・本文・挿絵が進まない場合は、無制限に同じ作品を実行せず、通常の再試行設定に従う。容量待ちは再試行回数に含めない。変換の順番待ちは先行する変換の実行中に配信消失として数えない。
- Workers で新規取得が中止されたとき、後片付けは削除待ちの作品だけを対象にする。通常作品の件数によって同じ作品の再取得が長時間待たされることはない。保存先に所有者不明のデータが残っている場合は上書きしない。
- Workers の `convert.keep-txt=false`（既定）では、変換済みテキストを残さないため、取得後の不要な自動変換を省略する。手動の変換は実行でき、EPUB は従来どおりダウンロード時に生成する。
- Workers の未実行の取得予約は、待機ジョブの取消・キュークリアと同じ D1 batch で解放する。旧配信が失われていても後続の同系列を止めず、実行中・中止処理中の所有権は物理処理が戻るまで保持する。
- 一時的なネットワーク失敗で夜間更新全体が止まらないよう、queue worker は失敗した job を `JobOutcome::Failed` 時に判定し、`retry_count < max_retries` かつ恒久失敗 (detail に "not found" / "invalid argument" / "no such file" / "permanent failure" / "永久失敗" / "恒久失敗" を含む) でなければ `available_at` 付きで `active_pending` へ自動再投入する。`available_at` 経過後の job だけが `pop` 系で取り出されるためスリープを挟まない。Web UI には `queue_retry` イベントを、追加試行なしで `failed` へ落ちた場合は従来どおり `queue_failed` イベントを通知する
- Web UI は初期表示でキューの件数と復元案内だけを取得する。キュー詳細はモーダルを開いたときに取得し、開いている間だけキューイベント・定期更新で再取得する
- リトライ挙動は `narou setting` の `queue.max-retries`（既定 3、`0` で無効）と `queue.retry-backoff`（既定 `1m,5m,15m`、カンマ区切り、`s`/`m`/`h` 単位可、要素数を超えて失敗したときは最後の値を再利用）で調整できる。`QueueJob` の `available_at` フィールドは `#[serde(default, skip_serializing_if = "Option::is_none")]` 付きで読み書きされ、リトライ機能導入前の旧 `queue.yaml` もそのまま再ロード可能
- `queue.yaml` 保存時は Ruby版に寄せ、先頭 `---` を出さず、job id は UUIDv4 形式、`created_at` / `started_at` / `updated_at` は秒精度の ISO8601 で出力する
- idle 中の queue worker は同一プロセス内の queue 更新通知で起床し、外部プロセスが `queue.yaml` を更新した場合だけ低頻度フォールバックで検出する。空キュー時に `.narou/queue.yaml` を 500ms ごとに読み続けない
- Web 経由の convert job は `--no-open` で非対話化し、API 指定 device は worker 専用 override で child process に渡す
- Native Web の `concurrency` 有効時は、新規取得・更新後の自動変換を別レーンへ投入し、取得結果を保存するときもその変換ジョブを保持する（issue #67）。
- 一覧の作品リンクは URL を HTML 属性としてエスケープし、引用符が `href` / `title` の外へ出ないようにする。
- 個別メニューの「変換」は、その作品 ID だけを `/api/convert` に送る。一覧で未選択でも動作し、要求送信の失敗は通知する（issue #33）。SQLite + Lite の本文のみ／端末出力の両経路は `convert.keep-txt` を接続ロック取得前に読み、CLI の Tokio 文脈からの挿絵取り出しは別スレッドで実行して EPUB 生成まで完了する。
- 実行中ジョブの中止 API が HTTP 200 の `error` 応答を返した場合も、Web UI は失敗として通知する。
- キュー管理の「待機中をクリア」は実行中を残し、「すべてクリア」は警告ダイアログの「はい」で既存の `/api/queue/cancel` を呼び、実行中を中断して待機中・再試行待ちを消去する。「いいえ」・閉じる・Escape では API を呼ばない。小説データ・取得済み本文は削除せず、Native / Worker とも待機中の消去を先に行って次のジョブの開始を防ぐ。
- 一覧更新が重なった場合は最新の要求だけを反映し、古い応答で削除済み作品・凍結状態・選択状態が巻き戻らないようにする。
- 並列取得の進捗は操作 ID と更新番号で分離し、完了・再試行・再接続でも他の進行中操作を上書き／消去しない。Worker の出力・詳細ログもジョブごとの文脈で配信する。
- 目次の総ページ数が不明な場合は、探索上限を分母にせず不定進捗と確認済みページ数を表示する。総数のないページ送りは次ページが無くなるか既訪問 URL に戻るまで辿り、50 ページで打ち切らない。本文などの確定した進捗は完了件数を作品名より先に表示し、取得中の話番号と区別する。
- native は毎回の実行開始を通知する。再試行や Worker の lease 回収で開始通知を受けたときは、同じジョブの旧操作だけを破棄して新しい進捗を受理する。Worker の継続実行は前回の終了通知を送ってから再投入し、中断 API 自身も進捗を消去するため、終了通知を送れない orphan のバーを再接続で復活させない。
- `download.interval` / `download.wait-steps` は実際の HTTP 送信ごとに、サイト定義の `min_interval` とともに適用する。本文受信完了・通信失敗から次の送信まで待機を確保し、リダイレクトと通信手段の切替も待機を省略しない。Worker は完了後の状態を Durable Object に保存し、待機中も設定スナップショットの有効期限までに再確認する。
- グローバル設定は変更項目だけを初期値照合付きで保存する。整数表記になる浮動小数値も設定メタデータで照合し、実際に競合した変更は拒否する。個別 INI の更新はファイル・SQLite・D1 の原子的更新を通し、同時変更された別項目と未知項目を保持する。同一プロセス内の同一作品の設定保存は直列化し、別プロセスを排除する OS ロックは維持する。
- `webui.tag-sort-order` は設定保存時の `webui.config.reload` と Native の 30 秒 watcher の監視対象に含める。開いているメイン画面は並び順の変更を検知してタグ一覧を再取得し、メインメニューの「タグ」と各作品行の「タグ」列に同じ順序を適用する。作品に保存されたタグの順序は変えない（issue #46）。
- タグの並び順・お気に入りの連続操作は操作順に保存し、古い取得応答を破棄する。通信・保存状態の異常では最後に表示できた一覧を保持し、保存失敗を成功として通知しない。再接続と WebSocket 不通時のフォーカス復帰で設定・お気に入り・タグを再同期する（新しい定期ポーリングは追加しない）
- Web UI 設定とタグ一覧用設定の解釈は `application::webui::config` を共有し、Native／Worker 固有の capability・並列コンソール・テキスト保存の既定値は維持する。新しいタグの色は表示用の並び替え前の共通順序で割り当てるため、お気に入りや表示順の変更で色を変えない
- Native の Web UI (`GET /api/global_setting`) は実行構成から設定項目ごとの有効性を判定し、変更しても効かない項目を `ineffective` / `ineffective_note` / `ineffective_label` 付きで無効表示する。判定は `src/web/settings_restrictions.rs` に集約し、コンテナ / サーバープロファイル、S3 / ローカルバックエンド、SQLite / YAML、組込み EPUB エンジン (lite)・ブラウザ EPUB WASM の有無、外部 AozoraEpub3 の有無、環境変数による固定、`download.parallel` による `update.max-parallel-domains` の遮蔽を入力にする。設定は `SettingFamily` で系統分けされ、系統の代表環境変数が指定されると兄弟設定 (`S3_ENDPOINT` → `s3.timeout-seconds` / `s3.max-retries` / `s3.max-connections`、`NAROU_RS_CACHE_DIR` → `cache.max-bytes` / `tmp.dir` 等) も巻き込んで無効化する。無効な設定は `POST /api/global_setting` でも保存を拒否する。コンテナ / サーバープロファイルでは S3 接続設定の環境変数が保存済み `s3.*` より優先され、保存済みの `device` / `convert.multi-device` / `convert.copy-to` 系は変換・自動変換で無視される
- コンソール履歴の取得応答は表示世代で照合し、履歴削除や新しい行より古い応答で表示を巻き戻さない。コンソール操作と真偽値設定はキーボード操作に対応する。狭い画面の操作バーは折り返し、メニューを操作ボタンの下へ表示する。
- コンソールのライブ出力と「History」ボタンでの再描画は同じ描画経路を使う（許可要素は `<span>` の色・太字と `<ruby>` の基底テキストだけで、履歴側に生の HTML タグを出さない）。
- WebSocket が繋がらない環境（前段 proxy が upgrade を中継しない、`server-ws-add-accepted-domains` に現在のホストが無い、握手が保留のまま返らない）では、履歴 API の差分取得（`GET /api/history?format=json&after=<id>`）を 3 秒間隔で行ってコンソールを追い続ける。接続の待ち時間には 5 秒の上限を設け、確立できなければ履歴取得へ切り替え、確立した時点で履歴取得を止める。差分のカーソルはストリーム（`stdout` / `stdout2`）ごとに持ち、取得できたストリームだけを進める。取得は 1 つずつ行い、前の取得が終わる前に重ねない。停止後に届いた結果は描画しない。差分取得に対応しない Worker は全量の置き換えで同じ表示を保つ。
- WebSocket が繋がらないことを知らせる通知は、履歴取得が 8 秒続いた場合だけ表示する。一時的な切断で再接続できた場合は通知を出さない。
- Web UI のログコンソールは下端のハンドルをドラッグ、またはフォーカスして上下キーで高さを調整できる。左右のペインは同じ高さを保ち、調整値はブラウザ単位で保存する。「表示 → コンソールサイズをリセット」で初期の高さへ戻し、「表示設定を全てリセット」にも含める。サイズ変更・リセットではログ、進捗表示、過去の行を読んでいる位置を消さない。
- FHD を超える画面ではブラウザの既定文字サイズを尊重しつつ UI を段階的に拡大し、メイン領域・ヘッダー幅とコンソールの初期高さをビューポートへ追従させる。幅広表示時にコンソールと操作バーだけを旧上限へ制限しない。狭い画面の初期高さ・スクロールと、読み物・ダイアログの可読幅は維持する。
- 非対応操作は共通 capability で制限し、Worker の一覧内「保存先を開く」ボタンも無効にする。SQLite のオンデマンド EPUB は変換済みテキストの保存 codec を復号して読み、保存異常をキャッシュ欠落として隠さない。
- Worker の EPUB 挿絵欠落警告は、挿絵が有効で本文に参照があり、実体を 1 枚も解決できない場合だけ表示する。参照のない作品や挿絵無効時には警告しない。
- `queue_clear` は deadlock しないように永続キュー保存順を修正済み
- local `update.auto-schedule.enable` / `update.auto-schedule` が有効なら、Ruby版同様に時刻指定で自動アップデートを Web queue に投入する。設定保存時は Ruby版同様に scheduler を stop/start し、サーバー再起動なしで変更を反映する
- 自動アップデートは `--gl narou` → `modified` タグ対象 → その他小説の順に child `update` を実行し、child stdout/stderr と Web 用構造化進捗を Web UI コンソールへ中継する。実行中 phase の child PID は通常 job と同じ中止処理へ登録する。各 phase 後に Web サーバー側 DB を再読み込みして `modified` タグ検出漏れを防ぐ。`server_setting.current_sort` は Ruby互換に `column` 数値/数値文字列の両方を受理し、対応する `--sort-by` へ引き継ぐ。`last_check_date` も Ruby版同様に自動アップデート/modified 更新の sort key として使える。Web UI からの「全更新」も Ruby版同様に明示的な update-all 扱いとなり、開始メッセージと実際の update 対象順の両方で現在の一覧ソート順を使う。手動の `最新話掲載日確認 + modified 更新` も Ruby版同様に 1 つの `update_general_lastup` job 内で `--gl` と `tag:modified` を直列実行し、queue 詳細ラベルは `update_general_lastup` / `update_by_tag` の legacy cmd をそのまま表示する。Web UI の選択更新/convert/削除は current sort の snapshot を request に添えて server 側でも並べ直し、選択順ではなく現在の一覧ソート順で処理する。Web UI の modified / update_by_tag 系更新は、CLI `update --sort-by` が対応している列 (`id` / `last_update` / `title` / `author` / `general_lastup` / `last_check_date`) では現在の一覧ソート順を引き継ぐ
- Web queue の restore/clear API は Ruby互換に、running 中の仕事を消さずに pending/復元待ちだけを消去し、復元フラグは restore 成功後にだけ下ろす。`reorder_pending_tasks` は失敗時に success=false を返し、`taginfo.json` は選択 ID ごとのタグ出現数 (`count`) と全体件数 (`total_count`) を返す selection-aware backend になっている
- Web UI の一覧検索は既存のタイトル・作者・サイト・タグ・状態に加え、URL、Nコード、小説 ID（整数）にも対応する。貼り付けた `https://` / `http://` URL は `https:` のフィールド指定として誤認せず全文を検索する。一覧は `/api/list?all=true` を取得してクライアント側で絞り込むため、判定 (`src/web/assets/js/ui/render.js`) はサーバー側 `search[value]` と同一規則（`toc_url` の部分一致（末尾 `/` は無視）、`ncode` の部分一致または `toc_url` 最終セグメントとの一致、レコード ID の一致）を持たせ、`/api/list` は `ncode` を返す。バーチャル小説の行は自身の各列に加え、所属メンバーの `ncode` 部分一致でも一致する（`/api/list` はバーチャル小説の行に `virtual_member_ncodes` を返し、Native / Workers のサーバー側検索も同じ規則で絞り込む）。コンソール拡大時は右側にまだ出力がなくても左右両ペインの高さを揃える。
- 一覧の「リンク」は HTTP(S) の `original_url` だけを優先し、ID・Nコード・別名などが旧データに保存されていても `toc_url` へフォールバックする。ID 指定の更新では正しいページ URL を上書きしない（issue #33、再ダウンロード不要）。
- Web UI からのサーバー再起動では replacement process に `--no-browser` を付与し、hidden 起動中は `--hide-console` も維持したまま再起動待機ページから同じタブで元ページへ戻る
- systemd の `.service` 配下で Web UI から本体更新するときは、通常の `setsid` 子プロセスではなく `systemd-run` の別 transient service に既存 updater を起動させる。本体の終了後に旧 updater が zip を適用したら、元の systemd service を `systemctl restart`（user service は `--user`）で再起動する。`Restart=always` / `KillMode=control-group` による updater 強制終了を回避する。引き渡し失敗時は API も success=false とし、本体を終了しない。
- ソース checkout の `target/<profile>/narou_rs` は local-build 版として識別し、自動更新を開始せず `git pull` + `cargo build --release` または別ディレクトリへの GitHub Release 版展開を案内する。Release 版 updater は適用失敗時もダウンロード済み `.tmp` と展開用 `update_extract.tmp` の削除を試み、失敗理由は `update.log` に残す
- Windows の `narou web --hide-console` は GUI subsystem で起動し、通常 CLI 実行時は親コンソールへ再接続、hidden 実行時はタスクトレイの右クリックメニューから `終了` / `再起動` を呼べる。Web worker / auto-update / 即時 API 実行が起動する child process も hidden 状態を引き継ぎ、空のコンソールを開かない
- 即時実行の `diff` / `folder` / `reboot` API は child command の失敗や replacement process 起動失敗を success=false として返し、false success を出さない
- Web 設定画面は Ruby版同様、`tab` がある設定を `invisible` 指定でも表示する。`webui.theme` / `webui.table.reload-timing` / `webui.new-tag-color` / `webui.debug-mode` / `server-bind` / `server-basic-auth.*` / `server-ws-add-accepted-domains` / `server-add-accepted-hosts` / `self-update.variant` / `over18` も設定画面に出る
- セルフアップデートで取得する variant（GPL 版（AozoraEpub3_Lite 組み込み） / 通常版（外部 AozoraEpub3））は Web UI の「環境設定」→「Global」タブの `self-update.variant` セレクト、または `narou setting self-update.variant=gpl|standard` で設定する。`narou setting` の一覧にも表示され、`narou setting self-update.variant=`（Web UI では「未設定」）で実行中のビルドと同じ variant に戻る。0.4.0 以下からの更新時に出る variant 選択モーダルは、この設定が既にあれば表示せず保存値で更新する
- `webui.theme` / `webui.table.reload-timing` / `webui.performance-mode` / `webui.new-tag-color` / `webui.debug-mode` 保存時は、開いている Web UI に設定再読み込みイベントを送り、テーマメニューの変更も `webui.theme` へ保存する
- `webui.debug-mode` が ON のときは、Web worker が失敗 child process の直近 stdout/stderr を要約して `queue_failed` イベントに載せ、Web UI 通知とコンソールに詳細エラーを出す。OFF のときは従来どおり簡潔な失敗通知だけにする
- `/novels/{id}/download` は生成済み ebook を全量メモリへ読み込まず、`tokio::fs::File` から 64KiB チャンクでストリーミングする。大きい EPUB でも `Content-Length` / `Content-Disposition` を付けたまま返す
- 一覧の検索文字列・現在ページ・ソート初期値はブラウザ `localStorage` に 6 時間の有効期限付きで保存し、リロード後に検索欄とページ位置を復元する
- Web UI のタグ編集は既存タグ一覧から入力中タグ名に一致する候補を表示し、タグ名クリック検索は `tag:`、作者名クリック検索は `author:`、掲載サイトクリック検索は `sitename:` を生成する。通常クリックは AND、Ctrl クリックは同一フィールド内 OR、Shift クリックは除外 AND、Shift+Ctrl クリックは除外 OR として検索文字列を更新する
- Web UI のタグ編集モーダルでは各タグの「色」ボタンまたは右クリックから既存の色選択メニューを開ける。変更成功後はタグ一覧・小説一覧・開いている編集モーダルを再取得し、色を即時反映する
- Web UI の update 系は、ID 選択・タグ条件・modified followup など入口の違いに関わらず、最終的に通常の `update ID...` 実行経路へ合流する。タグ条件は受付時に ID snapshot を確定し、条件自体は queue meta に残す
- Web UI の `tag` / `freeze` / `remove` 相当操作は、単体・一括とも共通 use-case と native の操作 port を経由し、target 解決、`tag_colors`、凍結状態、lock チェック等を CLI と同じ規則で扱う。global settings API も設定名スコープ判定・値キャスト・`device` の派生設定補正を CLI と同じ `setting_core` へ合流し、`SettingsService` が保存・競合・ACK を管理する。
- Web UI の単体/一括削除 API は削除成功時に console history へ削除ログを出力する。`concurrency` 有効時は非外部通信として `#console-stdout2`、無効時は `#console` を使う
- Web UI の CSV ダウンロードは CLI `csv` の stdout を返し、export 項目を CLI と一致させる
- Web サーバー起動時は Ruby版 `fill_general_all_no_in_database` 相当に、`general_all_no` 未設定レコードの `toc.yaml` を読んで話数をDBへ補完する
- `/` では pure JS / pure CSS の分割 asset frontend を配信し、navbar / console / control panel / list + sidebar の構成で一覧操作できる
- UI は日本語既定で、JP/EN トグルによる切替と `localStorage` 永続化に対応する
- `webui.theme` / `webui.performance-mode` / `webui.table.reload-timing` / `webui.new-tag-color` を設定画面と worker 側設定参照経由で反映し、theme 初期値、performance auto/on/off 判定、table reload の every/queue 挙動、新規タグ既定色へ接続する
- レスポンシブ CSS を分離し、スマートフォン幅でも一覧・キュー・メモ帳を同じ asset 構成で表示できる
- 一覧 API の `frozen` 取得は DB 再入ロックによる deadlock を避けるよう修正済み
- Workers の一覧 API は、作品行・件数・転送ゲートを primary D1 の同じ読み取りトランザクションで取得する。全件表示でも作品ごとのリース作成・更新・削除は行わず、選択結果に閉じたゲートが含まれる場合は `503 novel_recovering` を返す。本文・EPUB のリースと Native の一覧は変更しない。
- 一覧 API の `new_arrivals` 判定は `webnovel/*.yaml` の `timezone` に合わせたサイト現地時刻で行い、`domain` 未保存の既存データは `toc_url` のドメインからサイト定義を解決する
- favicon は data URL で埋め込み、追加 route なしでブラウザ 404 を出さない
- バージョン別の機能ツアーを `GET /api/feature_tour/pending` / `GET /api/feature_tour/all` / `POST /api/feature_tour/seen` / `POST /api/feature_tour/config` で提供し、アップデート後に新機能を Web UI で告知する。SQLite 管理への移行はツアー経由の opt-in で、`GET/POST /api/storage/mode` がモードの読み書きを担う（CLI 側の保守コマンドは `narou db`）
- 0.4.13 の機能ツアーはアルファポリスの小説・作者一覧対応とカクヨムネクスト対応を告知する。無料分の取得とレンタル・契約に応じたログイン Cookie の利用、閲覧制限による既存本文の保護を案内し、既読後は自動再表示しない。ツアー定義は Native / Worker 共通
- 設定画面のデータ管理方式は描画後・保存後の再描画時に取得し、固定環境では切替ボタンを隠す。Workers の保存前読み取りは primary を使い、replica／isolate キャッシュの古い値を書き戻さない。メモ帳は `object_id` 検査に加えて条件付き UPSERT で同時保存を排他し、負けた要求に最新本文を含む競合応答を返す。
- Worker の環境設定 API (`GET /api/global_setting`) は、編集時の `expected_settings` に使う値を primary からキャッシュなしで取得する。別 isolate の保存後に古い値を表示して初回保存から偽の 409 になることを防ぐ。保存側の CAS と本物の同時編集に対する 409 は維持し、通常の一覧・表示設定の読み取りキャッシュは変更しない
- native / Worker が共通 capability payload を返し、Worker で実行できない CSV・送信・mail・端末操作・調査ログ・キュー並べ替え等は UI から実行できないようにする。直接 API の拒否も通知し、成功として扱わない。
- Worker の `concurrency` はコンソール分離（既定 true）、`convert.keep-txt` は既定 false、`queue.max-retries` は配備上限 3 と表示・保存検証を一致させる。native 専用の `s3.*` は表示せず、ミラー・話キャッシュ・外部 EPUB エンジン等は無効化し、API からも変更を拒否する。
- Worker の取得は `NAROU_JOBS`（最大 4）、変換は `CONVERT_QUEUE`（最大 1）に実行枠を分ける。取得枠が埋まっても別作品の変換を開始でき、同じ作品の取得・変換は共通 D1 台帳で排他する。実効 YAML のサイト単位では取得を 1 件に制限し、別ホスト表記・作者確認も同じサイトへ揃える。
- Worker の排他待ちは待機として永続化して ACK し、失敗回数や provider retry を消費しない。完了・毎分 cron で同じ job ID を再投入し、旧レーンの envelope も正しい Queue へ転送する。作品の別 URL と ID は YAML 解決後の TOC URL で照合し、元の target と再開用 checkpoint は変更しない。
- 同じ isolate 内ではダウンロード・変換・EPUB・転送等の重い処理を 1 件に制限する。HTTP の容量待ちは `503 memory_capacity` と `Retry-After: 5`、Queue は実行 lease と試行回数を消費する前の延期とする。応答 stream の完了・失敗・キャンセルまで枠を保持する。別 isolate の実行と D1 のサイト・作品排他は維持する。
- Workers の配備は管理・更新用と配信用 (`-reader`) に分ける。外部 API (`/api/v1`)・ブラウザ連携 API (`/api/read/v1`)・Web UI の EPUB 取得を配信用へ直接振り分け、既存 URL と認証を維持する。作品の D1 / S3 は共有・読み取り専用とし、EPUB の非公開 stage だけ書き込みを許可する。更新・設定変更・Queue・cron は管理側に残し、重い処理のメモリ枠を共有しない。MCP (`/api/v1/mcp`・`/api/v2/mcp`) は 1 エンドポイントで読み取りとジョブ投入を扱うため分割できず、POST はツール全体ごと管理側へ転送する (reader はキュー binding を持たず `create_job` が成立しないため)。
- Worker の EPUB 終端検証は、初読で照合済みの immutable 本文の SHA-256 を D1 primary の参照と100件ずつ比較し、全話の S3 再取得を省く。差し替え・削除・初読時の破損は引き続き拒否する。同じ欠落挿絵の存在確認もリクエスト内で共用する（記録は最大512参照）。1話ずつの本文処理、非公開 stage、`convert.keep-txt` の設定・既定値は変更しない。
- Workers の外部 API による EPUB 配信は、認証に使った `ReadServices` を共用して重複初期化を省く。EPUB の HEAD は本文取得・変換・一時 stage・heavy permit を使わずメタデータを返し、続く GET の実行枠を塞がない。外部 API の末尾 `/`・連続 `/` もルータと同じ空要素除去で判定する。生成後のサイズを知らない HEAD では Content-Length / Accept-Ranges を付けない。通常 GET は UI と同じ生成器・整合性検証を通る（`docs/external-api.md`）。
- 容量待ちの再投入では期限切れ lease を取り除き、再配信直後に同じ cron が配送喪失として回収することを防ぐ。未到来の backoff と並行実行が取得済みの lease は維持する。
- Worker の待機ジョブ選択は、実行中または中断後の lease を保持する所有者を SQL 内で一度だけ取り出し、待機ジョブごとに過去の終了履歴を走査しない。同一サイト・同一作品の競合判定と 1 サイトにつき 1 件の再開規則は維持する。
- 待機選択と atomic claim の URL / Nコード照合は migration `0018_novel_target_aliases.sql` の永続索引 `novel_target_aliases` を使い、再開のたびに全作品の対応表を作り直さない。索引は作品と同じトランザクションで更新し、複数一致時の最小 ID・従来の URL suffix・数値 ID の解釈と未登録 URL の排他は維持する。
- Worker の手動中断は、話・未取得画像の開始前に台帳の status と execution token を確認して後続の取得を止める。通信中の本文・画像は保存が終わる場合があるが、挿絵索引も保持し、取得後の自動変換や作者・シリーズの追加ジョブ投入前にも状態を再確認する。実際の処理が戻るまで token / lease は保持する。手動中断は `cancelled`、消去・削除した待機ジョブは集計対象外とし、`failed` を増やさない。通常の失敗は引き続き `failed` に含める。
- Worker のキュー件数・レーン件数・待機一覧の総件数は `worker_job_counts` から読み、表示のたびに終了履歴を走査しない。集計は migration `0017_worker_job_counts.sql` のトリガーで台帳と同じトランザクションに保ち、キャンセル・消去・ロールバック・重複投入でもずれない。履歴の削除や件数の近似は行わない。
- Worker のバーチャル小説の属性整合は、メンバーの JSON 配列を起点に作品 ID を主キー検索する。属性索引から無関係な漫画作品を走査せず、混在時の選択・欠けたメンバーの既存値・別実行で変更されたメンバー属性の即時反映は維持する。
- Worker の wall-clock / subrequest budget は話の開始前と未取得画像の直前で安全に区切る継続処理で、Web コンソールに自動再開を案内する。中断前に挿絵索引を保存し、画像が残る話はその話の位置で同じ job ID を続行する。取得済み画像は再取得せず、失敗回数は増やさない。実 workerd・D1・S3 fixture の 500 枚入り 1 話で、中断・再開・各画像 1 回の取得・EPUB への全画像埋め込みを確認する。
- 予算終了後の継続再投入は既存 job ID の通知だけを再送し、台帳行を作り直さない。中断・すべてクリアがこの間に入っても別 ID で復活せず、消去済み状態と保存済み本文を保持する。
- 話数の多い作品の再開では、完了済みの話のメタデータを小説配下の `.download_resume` に保存して復元し、本文の全件読み直しで予算を使い切らない。挿絵索引の保存後にだけメタデータを公開し、未完了の話は含めない。旧版・定期チェックポイントが指す未記録部分だけ本文から復元する。目次の変更・保存済み本文の欠落は破損チェックポイントとして扱い、新規ジョブ開始時と完了時には古い再開メタデータを消す。実 workerd・D1・S3 fixture で 1,685 話・目次 17 ページの継続取得と EPUB 出力を検証する。
- 更新件数と新着一覧は再開前に保存した部分も含める。`toc.yaml` の各話と本文 YAML に省略可能な `download_revision` を持ち、同じ時刻内の改稿も区別する。省略・0 は旧形式、1 は変更のない旧本文の基準、2 以上は保存世代で、大小ではなく一致／不一致を使う。旧本文を世代追加だけのために書き直さず、判別できない旧再開状態は一度の更新扱いにして変換漏れを防ぐ。通常の未更新作品は更新なしのままで、判定用の追加 SQL 読み取りは行わない。
- 旧形式の本文に `download_time` と `download_revision` が無く、目次にだけ取得時刻がある作品も、変換と EPUB ダウンロードで読み出せる。通常作品とバーチャル小説で同じ世代判定を使い、世代の不一致や変換中の本文・目次の変更は引き続き拒否する。既存作品の取り込み直しは不要。
- HTTP 403 等の通常の一時エラーでも、100 話ごとの定期保存に届く前から最新の話境界を記憶し、失敗記録の前にチェックポイントと dirty な挿絵索引を保存する。再試行は `queue.retry-backoff` の期限まで待ち、保存済み本文・画像を取り直さず続行する。予算による区切りとは違い、通常エラーの失敗回数と再試行上限は維持する。古い定期保存が最新の位置を上書きしないよう完了を待ち、破損チェックポイントからの再開始は位置 0 に戻す。
- 滞留ジョブの回収も初回の失敗と再試行回数を区別する。`attempts` が `queue.max-retries` と同数のときは最後の再試行を許可し、それを超えたときだけ失敗確定する。通常の再試行判定と同じ境界を使う。
- OOM / trap 等で通常の失敗保存に到達しなかった実行は、独立した `recovery_attempts` を回収時に増やす。永続チェックポイントは到達済みの最大位置を保持し、それを超えた進展か処理完了でだけ回復予算をリセットする。途中までの再実行・同じ位置の再保存・メタデータ変更だけでは予算を戻さない。上限到達時は終了してサイト枠を後続へ渡す。migration `0019_bounded_runtime.sql` を Worker 更新前に適用する。
- Worker の履歴取得・消去は PushHub の永続化履歴に接続し、再接続でも消去済みの行を復活させない。`webui.table.reload-timing` は実際の台帳の待機・実行数でテーブル更新を制御し、進捗・通知は抑止しない。
- Worker の進捗保存は、終端イベントが届かなかったジョブ（実行中の異常終了など）を再接続時に検出して片付ける。保存済み進捗のスコープだけを D1 台帳の主キーで引き、終端済み（`succeeded` / `permanent` / `blocked`）の進捗を削除する。台帳全体や話ごとの走査は行わない。実行中のジョブの進捗・コンソール履歴・保存済み本文は保持する。Web UI はキューが空になった時点で残存バッチを即時に消し、周期更新（既定600秒）までの待ちを残さない。
- 設定保存は `webui.config.reload` を配信する。UI のテーブル・タグ更新は debounce / single-flight で合流し、古い応答を反映しない。Worker のキュー詳細は cursor で全ページを取得してから表示を交換する（既定 200 件／最大 1000 件、全体の待機・実行数を別に返す）。
- 保存方式の読み取りが失敗した場合は不明／失敗として表示し、YAML と推定しない。Worker は D1 固定と表示し、切替操作を出さない。native の実際の方式切替だけが再起動を要求する。
- Worker の本文・旧本文は、話単位の圧縮 S3 オブジェクトと D1 参照へ移行できる。`GET/POST /api/admin/content-migration` が `plan` / `copy` / `verify` / `cutover` / `purge` / `gc` / `status` を提供し、`scripts/migrate-worker-content.mjs` で CLI から再開可能な移行を実行する（既定は計画のみ、`--apply` で旧 D1 本文の削除まで実行）。本文用 `content_backend` と挿絵用 `asset_backend` は独立し、native の保存方式は変えない。
- Worker は本文ストア初期化時、`content_backend` 未設定で旧本文が無ければ `s3`、旧本文・履歴があれば `migrating` を保存し、新しい本文を S3 に置く。明示的な `d1` は S3 必須でない環境だけで維持し、`NAROU_REQUIRE_S3=true` では同じ規則で移行開始する。S3 構成に成功してから状態を原子的に保存し、既存の `migrating` / `s3` を戻さない。一括コピー・照合・旧 D1 本文削除は引き続き管理 API で実行し、`plan` / `status` は読み取りだけである。
- S3 基本化によって先に `migrating` へ進んだ既存ライブラリでも、最初のコピーで移行対象の件数・圧縮前サイズを記録し、再開・切替後も維持する。`plan` の読み取り専用の契約は変えない。
- 本文移行の保守スクリプトを再実行すると、コピー・照合・切替・旧本文削除の完了済み段階を飛ばし、未完了の段階から継続する。検証途中のカーソルを先頭へ戻さず、検証済み件数を二重計数しない。
- Worker の更新は旧本文を履歴へコピーしてから新本文を保存し、PUT 失敗でも現行本文を維持する。改題された話の旧ファイル名は新本文と目次の保存後に削除する。native の履歴移動は従来どおり。
- Worker の本文分類はサブディレクトリ内の作品フォルダ名が `本文` でも、`toc.yaml` / `converter.yaml` / `.illustration_cache.yaml` を D1 に維持する。migration 0012 が既存 DB の移行対象ビューと書き込みガードも更新し、本文削除後の EPUB 生成・再起動を実 Worker で確認している。

**不足動作**:
- narou.rb の HAML/UI と完全一致するレベルの細かな見た目・配置・文言差分の洗い込み
- Web UI の各操作・表示を Ruby 版 view/helper と突き合わせた最終 parity 確認

---

### 14. `backup` — ✅ 完了

> 小説のバックアップを作成します

オプションなし。

**Rust 実装**: `src/commands/backup.rs` で Ruby 版同様に複数 target を順に処理し、`backup/` 直下へ ZIP を保存する。バックアップ名はタイトルを Ruby 版同様に整形して 180 バイトで切り詰める。

SQLite のミラー無効時も本文・設定・挿絵・raw・履歴・生成物・利用者ファイルを専用の一時ディレクトリへ取得して ZIP に入れる。変換先の実ファイルを後片付けで消さず、フォルダが無いだけで登録を削除しない。

---

### 15. `clean` — ✅ 完了

> ゴミファイルを削除します

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--force` | `-f` | flag | false | 実際に削除 |
| `--dry-run` | `-n` | flag | false | 表示のみ |
| `--all` | `-a` | flag | false | 全小説を対象 |
| target | | string | — | 小説指定 (省略時=最終変換) |

**Rust 実装**: `src/commands/clean.rs` で Ruby版 `clean.rb` の流れを実装。`--force` / `--dry-run` / `--all` に対応し、target 省略時は `.narou/latest_convert.yaml` の `id` を使って直前変換小説を検査する。`--all` は凍結済み小説をスキップし、TOC の `subtitles` から `"<index> <file_subtitle>"` を組み立てて orphan 判定する。

**互換メモ**:
- Ruby版は `raw/*.txt` を対象にするが、Rust 側の保存形式は `raw/*.html` のため両方を orphan 対象に含めた
- SQLite のミラー無効時も TOC と保存済みキーから孤児を検出し、ObjectStore の不要な本文・raw を削除する。
- `clean` は `raw/` と `本文/` の直下だけを列挙する。SQLite ではキーの索引範囲を使い、履歴キャッシュ・挿絵の再帰走査やページごとの全件再走査を行わない。DB にだけ残る孤児と、取込後に追加された実ファイルの孤児の両方を対象にし、凍結・dry-run の扱いは維持する（issue #38）。
- target 解決は ID / URL / Nコード / タイトル / alias / tag 展開を共通パイプラインで処理
- `sample/novel` で `clean`, `clean <alias>`, `clean -f`, `clean --all`, `clean --all -f` を実行し、作為的 orphan の検出と削除を確認済み

---

### 16. `help` — ✅ 完了

> このヘルプを表示します

**実装** (`src/commands/help.rs`):
- 未初期化時: `narou init` を促すメッセージ（`.narou/` ディレクトリ存在チェック）
- 初期化済み: 全 34 コマンド一覧 + oneline_help（narou.rb の 24 コマンドは元と同じ順序・文言で掲載し、末尾に Rust 拡張の全 10 コマンド `db` / `illust` / `author` / `hidden` / `virtual` / `export` / `import` / `login` / `api` / `epub-order` を追加）
- グローバルオプション表示（`--no-color`, `--multiple`, `--time`, `--backtrace`）
- ショートカット説明（`d`, `fr` 等の例示付き）
- `NO_COLOR` 環境変数対応（ANSIエスケープコード条件付き出力）
- 引数なし（`narou`）およびショートカット（`h`, `he`）からのフォールバック対応

**Rust 実装**:
- 未初期化時 / 初期化済み時のトップレベル help を Ruby版相当に表示
- 全 34 コマンドの oneline help とグローバルオプション、ショートカット説明を表示（既存 24 コマンドは narou.rb と同じ順序）
- 全 34 コマンド（Rust 拡張 10 コマンドを含む）の `narou <command> -h` で banner・説明文・Examples・Options を表示
- `convert` の `Configuration:` 節、`setting -h` の Variable List、`update --gl` の詳細説明表も表示

---

### 17. `version` — ✅ 完了

> バージョンを表示します

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--more` | `-m` | flag | false | Java/AozoraEpub3 バージョンも表示 |

**Rust 実装**: `src/commands/version.rs` で `narou -v` / `narou version` に対応。`--more` も受け付ける。help 文言と `--more` の出力は Ruby 版に合わせた。

---

### 18. `log` — ✅ 完了

> 保存したログを表示します

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--num NUM` | `-n` | int | 20 | 表示行数 |
| `--tail` | `-t` | flag | false | ストリーミング (`tail -f` 相当) |
| `--source-convert` | `-c` | flag | false | 変換ログを表示 |
| `<path>` | | string | — | ログファイルパス直接指定可 |

**Rust 実装**: `src/commands/log.rs` で `narou log` / `-n` / `-t` / `-c` / `<path>` に対応。最新ログは `log/*.txt` を更新日時順で選択し、`.narou/local_setting.yaml` の `log.num` / `log.tail` / `log.source-convert` も既定値として反映。`-c` は Ruby版同様 `*_convert` ログだけを対象にする。

**ログに残る範囲**: コンソールへ出る行は `log/*.txt` にも追記される (narou.rb `lib/narou_logger.rb` の `append_log` 相当)。`MessageSink` (`progress::console_sink`) 経由の行も同じログへ入る。以前は `src/logger.rs` が bin と lib の両方にコンパイルされて `LoggerState` が 2 つ存在し、sink 経由の行が未初期化の lib 側ロガーへ書かれて記録されなかった (2026-10 修正、issue #36)。`list` / `diff` / `help` / `log` は `logger::without_logging` で意図的にログへ残さない。回帰テストは `tests/cli_logging.rs`。

---

### 19. `folder` — ✅ 完了

> 小説の保存フォルダを開きます

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--no-open` | `-n` | flag | false | パス表示のみ |
| target | | string | — | 小説指定 |

**Rust 実装**: `src/commands/folder.rs` で Ruby版 `folder.rb` を実装。引数省略時は help を表示し、target 指定時は小説保存ディレクトリを開く。`--no-open` 指定時は開かずにパスだけを表示する。

**互換メモ**:
- target 解決は ID / URL / Nコード / タイトル / alias / tag 展開を共通パイプラインで処理
- Windows は `explorer`、macOS は `open`、Linux は `xdg-open` を使って既定のファイルマネージャを起動
- `sample/novel` で `folder --no-open testalias` と引数省略時 help を確認済み

---

### 20. `browser` — ✅ 完了

> 小説の掲載ページをブラウザで開きます

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--vote` | `-v` | flag | false | 感想ページを開く (なろうのみ) |
| target | | string | — | 小説指定 |

**Rust 実装**: `src/commands/browser.rs` で Ruby版 `browser.rb` を実装。引数省略時は help を表示し、target 指定時は `toc_url` を既定ブラウザで開く。`--vote` 指定時は `toc.yaml` の最終 `subtitle.index` を読み、`<toc_url><index>/#my_novelpoint` を開く。

**互換メモ**:
- target 解決は ID / URL / Nコード / タイトル / alias / tag 展開を共通パイプラインで処理
- `sample/novel` で引数省略時 help を確認し、`--vote` の URL 組み立ては unit test で検証済み

---

### 21. `alias` — ✅ 完了

> 小説のIDに紐付けた別名を作成します

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--list` | `-l` | flag | false | 現在の別名一覧 |
| assignment | | string | — | `name=target` で設定、`name=` で削除 |

**Rust 実装**: `src/commands/alias.rs` で Ruby版 `alias.rb` を実装。`.narou/alias.yaml` の読み書き、`--list`、`name=target` による設定、`name=` による解除、`hotentry` 禁止語、半角英数字+`_` 制約に対応した。

**互換メモ**:
- list 表示は `alias=title` 形式
- 別名解決は `src/commands/mod.rs` / `src/commands/download.rs` の共通ターゲット解決へ統合済みで、`folder`, `browser`, `clean`, `convert`, `update`, `setting` などの既存 target 解決でも ID/タイトルに加えて Nコード・URL をそのまま受け付ける
- `sample/novel` で `alias testalias=1`, `alias --list`, `alias testalias=` を確認済み

---

### 22. `inspect` — ✅ 完了

> 小説状態の調査状況ログを表示します

オプションなし。target 省略時 = 最終変換小説。

**Rust 実装**:
- `src/commands/inspect.rs` で `調査ログ.txt` の読み取り表示を実装。target 省略時は `.narou/latest_convert.yaml` の `id` を使い、複数 target は Ruby版同様に区切り線付きで順に表示する。ログが存在しない場合は `調査ログがまだ無いようです` を表示する
- SQLite の `調査ログ.txt` は ObjectStore から読み、読み取り失敗を「ログなし」として隠さない。ミラー無効で実フォルダが無い `folder` 操作は利用不能と明示する。
- `src/converter/inspector.rs` を追加し、変換時に `調査ログ.txt` を保存するようにした
- `convert.inspect=true` と `convert --inspect` で full display、通常 convert では Ruby版同様 summary 表示にした
- `auto_join_in_brackets` の警告/エラー、`modify_kana_ni_to_kanji_ni` INFO、`enable_erase_introduction` / `enable_erase_postscript` INFO も inspection に反映した
- `illustration.rb` 相当として、HTML挿絵のローカル保存、保存成功 INFO、未対応画像形式 / 例外 ERROR も convert 中の inspection に反映した
- textfile 変換時も `enable_enchant_midashi` が false なら Ruby版同様の推奨 INFO を記録し、`sample/novel` で UTF-8 / Shift_JIS の実変換と `調査ログ.txt` 保存を確認済み

---

### 23. `csv` — ✅ 完了

> 小説リストをCSV形式で出力したりインポートしたりします

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--output FILE` | `-o` | string | stdout | CSV 保存先 |
| `--import FILE` | `-i` | string | — | CSV からインポート |

**Rust 実装**: `src/commands/csv.rs` で CSV export/import を実装。export は `id,title,author,sitename,url,novel_type,tags,frozen,last_update,general_lastup` を UTF-8 で出力し、`-o/--output` 指定時はファイル保存、未指定時は stdout へ出力する。import は `url` ヘッダー必須で、各行の URL を Ruby版同様 `download` 処理へ渡し、各 URL ごとに区切り線を出力する。

**互換メモ**:
- malformed CSV と `url` ヘッダー欠落はエラー終了
- `sample/novel` で export / file output / import / malformed を確認済み

---

### 24. `trace` — ✅ 完了

> 直前のバックトレースを表示します

オプションなし。デバッグ用。

**Rust 実装**: `src/commands/trace.rs` で `trace_dump.txt` をそのまま表示。保存先は Ruby版同様、`.narou` が見つかる場合はルート直下、なければ CWD 直下。

---

### 25. `db` — ✅ 完了 (narou.rs 独自, Ruby版対応外)

SQLite 管理データベースの保守。**0.4.0 既定は YAML 管理のまま**で、Web UI 初回ツアー(または `.narou/storage-backend` マーカーファイル=`sqlite`)で選択したときのみ有効化される。Web API は `GET/POST /api/storage/mode`。

| サブコマンド | 内容 |
|---|---|
| `verify` | `PRAGMA integrity_check` + 全 payload の CRC-32 検査。取込済み `freeze.yaml.imported-*` があれば `repair-freeze` を案内する |
| `export-yaml [--out DIR]` | 管理状態に加え、本文・個別設定・ユーザーサイト定義・挿絵をレガシー配置で書き出す。元の管理方式は変更しない |
| `export-yaml --in-place` | 同じ内容を実位置へ復元してから `storage-backend` を `yaml` に戻す。読み取り・CRC・保存・S3 取得が失敗した場合は SQLite のまま維持。共有 global_setting は通常のファイル管理を維持 |
| `vacuum` | 滞留ステージ・孤立オブジェクト・残骸を回収し、`VACUUM` と WAL トランケートで容量回収 |
| `repair-freeze [--dry-run]` | 旧ビルドが残した `freeze.yaml.imported-*` を全て合算し、保存済みの凍結状態に無い ID を凍結へ戻す（和集合のみで、解除はしない）。`--dry-run` は復旧予定の表示のみ。取り込んだファイルは削除しない |
| `repair-sections [target...] [--dry-run]` | 変換を止める `section generation changed during conversion` の原因になる本文/TOC 世代不整合を検査し、残っている本文候補から安全なものを canonical な `本文/<話数> <題名>.yaml` へそろえる。target は ID / URL / タイトル / Nコード / alias。省略時はバーチャル小説を除く全作品を検査する。世代が一致・近接する候補を優先し、本文が同じなら挿絵参照を残す候補を選ぶ。内容の異なる候補が競合する場合は推測せず保留する。外した重複本文は `本文/cache/<日時>.repair/` へ退避し、TOC の取得世代は採用した本文へ合わせる。`--dry-run` は書き込みフェンスを取らない読み取り検査のみ。`export` も対象作品に不整合を見つけたときは書き出し前にこのコマンドを案内する（書き出し自体は損傷ライブラリの救出用に継続する） |
| `migrate-d1 <input> [--dry-run] [--report FILE]` | Cloudflare Worker の D1 エクスポート（SQLite ファイルまたは `wrangler d1 export` の SQL ダンプ）を、現在のライブラリの SQLite 管理 DB へ移行する。作品 ID・タグ・凍結・履歴・設定・Virtual Novel・`objects` / `content_objects` / `transfer_object_refs` の S3 blob 参照を保持し、S3 オブジェクトのダウンロードやキー変更は行わない。Worker 専用の Queue / Durable Objects 台帳と意味の異なる設定はレポートへ明示する。`--dry-run` はゴミ箱や一時 DB 上で検証し対象を変更しない。`--report` は件数比較・欠損・未対応テーブルを含む JSON を書き出す。再実行は主キー upsert で冪等、失敗時はトランザクションをロールバックする |

**復帰失敗時のデータ保全**: インプレース書き出しの管理ファイルは、保存前に SQLite へ SHA-256 指紋を記録し、原子的に置換する。`narou-compat=false` では、失敗後に残った未編集の書き出しファイルを次回起動で再取り込みせず、その後に正常保存した SQLite の状態・作品レコードを維持する。ユーザーが編集して指紋が変わった旧形式ファイルの取り込みと、`narou-compat=true` のファイル優先は維持する。
既存の書き出しファイルと次に公開する内容の指紋を最大 2 件保持し、再試行が保存直前で停止しても前の残骸を再取り込みしない。指紋更新と公開は同じファイルロック内で行う。`--out` が実管理ディレクトリ `.narou` を指す場合も同じ保護を適用する。

**作品レコードの更新競合対策**: Native SQLite の `update_records` は書き込みトランザクションを開始してから最新レコードを読み、変更と保存を同じ境界で行う。YAML 管理でもファイルロック内で最新レコードを読み直す。どちらの `save()` もプロセス内の古い全件キャッシュを置換保存せず、読み込み以降に明示変更された行・項目だけを最新値へ反映する。別プロセスが追加した作品・別項目・未知項目を保持し、既に削除された行を古い編集で復活させない。同一項目への競合は後の保存が優先され、新規 ID が衝突した場合は保存を拒否する。新規 ID の共有予約は SQLite 管理時のみ有効。

**SQLite の保存・検索効率**: スナップショット保存でも、変更のない作品・タグ索引・本文参照は書き直さない。明示的な削除・タグ順の変更・本文の変更は反映し、作品・タグ連番・予約の確定は従来のトランザクション境界を維持する。通常タグの完全一致検索と非表示タグ照合はタグ索引を使い、属性タグの ON / OFF と大文字小文字の意味を変更しない。オブジェクトの列挙は SQL 内でカーソルと件数を適用し、実ファイルとの統合では保存済み DB 値を優先する。

**保存方式の往復**: YAML 復帰後に編集された `database.yaml` は、SQLite へ再移行する際も取り込む（タグ変更・追加・明示削除を含む）。過去の互換モード用指紋が残っていても、書き出し時の指紋との差を優先する。未編集の書き出しファイルは上記の保全規則どおり再取り込みしない。方式変更は取得・更新等を止めてから行い、変更前のライブラリをバックアップする。

**凍結状態の保存先**: YAML 管理では `.narou/freeze.yaml`、SQLite 管理では `app_state('inv','freeze')` で、どちらも Inventory の共通入口 (`Inventory::update_yaml`) を通す。SQLite 側では同じ内容が `frozen_novels` へ投影され、状態の検索 (`status` 検索式) が `narou list` と一致する。`freeze.yaml` の取込は和集合で行うため、残っていた断片ファイルが他の凍結を解除することはない (issue #35)。

**前方互換モード**: `narou setting narou-compat=true` で `.narou/*.yaml` (database.yaml, database_index.yaml, freeze.yaml, alias.yaml, author.yaml, tag_colors.yaml, login_cookie.yaml, latest_convert.yaml, local_setting.yaml, queue.yaml, notepad.txt) をファイルとして維持し、narou.rb がそのまま読める状態を保つ。ファイルが正で SQLite はミラー。OFF(既定) ではファイルを `*.imported-*` へ退避し SQLite のみで管理する。`~/.narousetting/global_setting.yaml` はライブラリ状態ではないため narou-compat/SQLite の有無にかかわらず常にファイルのまま維持され、SQLite への取込・退避は行わない (旧ビルドが `app_state` の global/global_setting に残した行は、ファイルが無いとき初回読み出しでファイルへ書き戻してその行を削除する)

#### Worker の S3 ストア確認

`GET /api/storage/mode` は管理方式 `sqlite` に加え、`metadata_backend=d1`、
`illustration_backend=d1|s3`、本文用 `content_backend=d1|migrating|s3`、`content_migration_api`、`s3_required` を返す（既存の認証を適用）。
`?probe=s3` は選択された S3 に上限 1 件の LIST を行い、`s3_list=ok|failed|not_selected`
だけを返す。失敗は HTTP 503。キー、保存先設定、プロバイダーのエラー本文は返さない。
HTTP 200 でも正しい `ListBucketResult` 外側要素を持たない本文は LIST 成功としない。
CI の S3 必須配備では旧 D1 marker・未設定より挿絵の S3 指定を優先する。旧 D1 挿絵は移行・削除・代替参照しない。本文も初期化時に旧 D1 本文の有無に応じて `migrating` / `s3` へ進め、新規本文を S3 に保存する。管理・目次・設定は D1 に維持する。設定不備や S3 要求失敗で D1 へ戻さず、配備後の実 LIST 成功も要求する。
この確認は LIST 権限・接続の確認であり、挿絵の既存データ移行や GET/PUT の検証ではない。

S3 の存在確認は `GET` + `Range: bytes=0-0` を使う。GET の署名は必須ヘッダのみで、
キャッシュが変更・除去し得る `Range` は署名対象に含めない（送信自体は維持）。
`206` の `Content-Range` と、範囲指定が外れた `200` の `Content-Length` の両方からサイズを読む。
保存キー・索引・GET/PUT 権限の要件は変わらず、403 を成功扱いしたり D1 に逃がしたりしない。
Worker の未指定のテキストエラー応答には `text/plain; charset=utf-8` を付け、
日本語のキーが文字化けしないようにする（JSON エラーの Content-Type は維持）。

---

### 26. `illust` — ✅ 完了 (narou.rs 独自, Ruby版対応外)

> 挿絵ハッシュストアの運用補助 (orphan/migrate/fix-ext/rebuild/s3-push/s3-verify/s3-dedup)

| オプション | 短縮 | 型 | デフォルト | 説明 |
|-----------|------|-----|-----------|------|
| `--force` | `-f` | flag | false | 実際に変更する (削除/改名/移行) |
| `--all` | `-a` | flag | false | 全小説を対象にする |
| `<sub>` | — | enum | — | `orphan` / `migrate` / `fix-ext` / `rebuild` / `s3-push` / `s3-verify` / `s3-dedup` |
| target | | string | — | 小説指定 (省略時=最終変換) |

**サブコマンド**:
- `orphan` — `.illustration_cache.yaml` の `sources`/`mitemin_ids`/`hashes` と `raw/*.html` の `<img src>` の双方から到達不能な `挿絵/*` を列挙。既定 dry-run、`-f` で削除。
- `migrate` — レガシー名 (`<話数>-<連番>.ext` / URL basename) をハッシュ名へ一括移行し、ソースマップも更新。非 mitemin も対象。
- `fix-ext` — マジックバイト判定 (JPEG/PNG/GIF/WEBP/BMP) で拡張子を実体に合わせて改名。
- `rebuild` — `挿絵/` + `raw/*.html` から `.illustration_cache.yaml` を再構築し永続化。SQLite のミラー無効時も専用の一時ディレクトリで保存済み raw と挿絵を読み、索引だけを元の保存先へ反映する。
- `s3-push` — 挿絵をローカルから S3 互換ストレージ (Wasabi など) へ写す。既定は件数と容量を数えるだけで、`-f` で実行。**ライブラリ全体が対象** (`<target>` は使わない) で、`s3.asset-backend=s3` と接続情報が必要。
- S3 LIST の署名エラー診断は、改行表現を正規化して canonical digest と StringToSign 全体を別々に比較する。digest 一致だけで secret の誤りと断定せず、診断改善を 403 の解消とは扱わない。 生の XML 本文は表示せず、許可したエラーコードと任意のサーバー echo の比較結果（一致・不一致・欠落・不正）、公開 AWS サンプルの実行時自己テスト、実効接続先 host/port・標準的な region・native 設定元ラベルを表示する。鍵 ID・署名・資格情報の値やハッシュは表示しない。環境変数ラベルは `.env` と起動時の既存環境を区別しない。 `StringToSignBytes` は各バイト 1〜2 桁の16進数として厳密比較し、LF / CRLF 等を正規化しない。
- `s3-verify` — ローカルの挿絵と S3 の内容をバイト単位で突き合わせる (書き込みなし)。同じくライブラリ全体が対象。
- `s3-dedup` — 旧 `挿絵/` 配置の S3 オブジェクトを dedup プール (`illustrations/<base64url(sha256)>.<ext>`) へ移し、残ったものを消す。**S3 保存なら storage-backend (YAML / SQLite) を問わず有効**。既定は件数だけ数える dry-run、`-f` で実行。hex 名でない挿絵は小説ごとの配置を保つ。Worker は同じ処理を `POST /api/admin/illustration-dedup` で実行する。
- S3 の各処理は CLI の非同期ディスパッチから直接実行する。既存ランタイム内で別の Tokio ランタイムを起動して panic する経路は使用しない。dry-run の非書き込みと、移行後のバイト照合を実バイナリで検証する。

**Rust 実装**: メンテナンスヘルパー (`find_orphan_illustrations`, `plan_legacy_illustration_migrations` / `apply_legacy_illustration_migrations`, `plan_extension_fixes` / `apply_extension_fixes`, `rebuild_illustration_cache`, `detect_image_extension`) を `src/illustration_store.rs` (crate 側) に集約。`src/commands/illust.rs` は CLI オプション解決と dry-run / `-f` の振り分けに専念し、将来 Web UI から同じ crate 関数を直接呼べる形を維持する。削除系・改名系・移行系はすべて既定 dry-run。`-f` 指定時も本文参照・cache 参照の双方から到達不能 / 移行計画を厳密判定してから実際に変更する (BUG-7/15 と整合)。対象小説の解決は clean と同じく ID / URL / Nコード / タイトル / alias / tag 展開の共通パイプラインを使い、`--all` は凍結済み小説をスキップする。

DB-only ライブラリの `orphan` / `rebuild` / `fix-ext` 等は保存先のデータを取り出して処理し、索引更新・削除・改名をストアへ反映する。壊れた挿絵索引は空として削除を進めず、失敗させる。S3 移行・検証の独立 I/O は最大 4 件、既知の小オブジェクトは見積り 8 MiB の窓で処理し、大きい／サイズ不明の対象は単独で処理する。

S3 の改名同期は HTTP 200 だけでコピー成功としない。完全な `CopyObjectResult` と必須メタデータを確認し、本文内エラー・空／破損／不完全な応答は失敗させる。コピー成功を確認できない場合は旧オブジェクトを削除せず、生の応答本文もエラーへ載せない。

**互換メモ**:
- ハッシュ名 (`<64-hex>.ext`) と mitemin ID 名 (`iNNNN.ext`) は canonical とみなし、cache の対応表に既に載っていれば自動的に "到達可能" として orphan 判定から除外する
- 移行 (`migrate`) 後の cache 更新は、同ルーチン内で `IllustrationStore::remember_hash_source` / `remember_mitemin` を直接呼んで反映する。`rebuild` は store を白紙から組み立てる
- `sample/novel` で orphan/migrate/fix-ext/rebuild の dry-run を実行し、作為的 legacy ファイルと孤児ファイルの検出を確認

---

### 27. `author` — ✅ 完了 (narou.rs 独自, Ruby版対応外)

作者ページを登録しておくと、**まだ管理していない作品**を通常のダウンロード経路で追加する。Native は対象省略の `narou update` の後段、Workers は一括更新 API (`/api/update` の update-all、対象なしの `/api/jobs` Update) と定期実行から継続して確認する（個別更新では確認しない）。小説がまだ 0 件のライブラリも対象になる。

| Native CLI | 内容 |
|---|---|
| `add <URL>` | 作者ページを登録。`author_url` に一致するサイト定義が必要 |
| `list` | 登録済みの作者（サイト / ページ URL） |
| `remove <URL\|番号>` | `list` の 1 始まりの番号か URL で追跡解除。0 は拒否し、取得済み作品は削除しない |
| `check [--dry-run]` | 全作者を確認して未管理の作品を取得する。`--dry-run` は追加予定の URL だけを表示し、取得しない。一覧取得に失敗した作者がいる場合は件数を表示して終了コード 1。暁の作者ページは `/users/<id>?page=N` のページ送りを `author_next_pattern` で辿る (相対「次へ」リンクはサイトのルートへ解決する) |

**保存形式**: 小説とは別の inventory `author`（Native は SQLite `app_state` / `.narou/author.yaml`、Workers は D1 の `app_state(scope='inv', key='author')`）に、**作者ページ URL（ユニーク）→ サイト名** だけを持つ。名前や日時などの帳簿は持たない。登録・解除は Native の Inventory 原子更新、Workers の全スナップショット CAS で保存し、別の登録操作を上書きしない。

**サイト定義**: `author_url`（作者ページを認識する正規表現）/ `author_api_url`（作品一覧の取得先の雛形。任意）/ `author_novel_pattern`（作品を抜く正規表現。`novel_url` か、`author_work_url` 用の capture）/ `author_work_url`（capture から作品 URL を作る雛形）/ `author_next_pattern`（ページ分けされた一覧の次ページ。ハーメルン・アルファポリス等で使用。終了は次ページが無いか訪問済みに戻ったとき）。匿名の一覧が「完全」に見えてもログイン限定作品が欠けるサイト（Pixiv の R-18）は `author_login_merge: yes` を指定し、匿名の一覧と保存済みログインごとの一覧を統合する。

**共通取得**: `author add/check` も現在の実効サイト定義を使う。作品一覧の取得・認証・シリーズ所属作品の除外は CLI / Worker の単発 URL 展開と共通。offset 型 API は `author_page_url` / `author_page_size` / `author_page_total_pattern` / `author_page_max_start` でページ送りする。なろう API の公式開始位置上限を越える場合や総件数に届かない場合は、途中までの一覧を成功扱いしない。

**HTML 一覧の DSL**: 作者一覧にも `preprocess:` を実行し、出力した中間行を `author_novel_pattern` / `author_next_pattern` で読む。`extract_all(/正規表現/flags)` は現在の本文から全マッチを出現順の配列にする。capture があれば最初の capture、なければマッチ全体を返し、任意 capture の未一致は null、マッチなしは空配列になる。通常の式なので `for` や `.compact` 等でも使え、既存の実行予算・配列／文字列サイズ上限を適用する。ノベルアップ＋ではユーザー側の DSL を編集するだけで作品カードの選別やページ送りを変更できる。

シリーズ所属作品の除外は数値 ID の部分一致ではなく作品 URL の完全一致で行う。`author_series_episode_work_url` / `author_comic_series_page_work_url` で capture から所属作品の URL を組み立てるか、パターンで `novel_url` / `url` を直接取得する。Pixiv の同じ数値 ID を持つ小説・イラスト・シリーズを混同せず、所属一覧を取得できなかったシリーズは単体作品を除外しない。

アルファポリスの作者一覧は作品タイトル欄からサイト内の小説だけを列挙する。漫画、外部登録、プロフィール内リンクは除外し、現在ページ直後のページリンクを辿る。単発取得と継続追跡で同じ定義を使う。

**Workers の継続追跡**: `/api/update` と Update ジョブの投入、および定期更新の最終ページから、作者ごとの `author_check` ジョブを投入する。実効サイト定義・Cookie・待機ポリシーは単発取得と共通で、登録済み作品は TOC URL の索引で除外する。`update.disabled-author-tracking=true` で自動確認を止められるが、作者タブの「今すぐ確認」は実行できる。解除済み作者の古い確認ジョブはスキップし、一覧取得後も登録を再確認する。すでに通常の Download ジョブとして投入された作品は、作者の解除だけではキャンセルしない。

作者確認の成功は作品列挙と子 Download ジョブの投入完了を表し、全作品の取得完了ではない。子ジョブは独立した失敗・チェックポイント・上限付き再試行を持つため、作者確認だけを見ず、取得ジョブの終端も確認する。次の定期確認では管理済み URL を除外し、新たに公開された作品を追加する。

**CLI の対象**: `narou author` は Native のローカルライブラリ専用。Workers の作者管理は Web UI から行い、Native CLI から Workers へ接続する機能は提供しない。

```sh
narou author add https://mypage.syosetu.com/2842627/
narou author list
narou author check --dry-run
narou author remove 1
```

**Web UI / API**: Native・Workers 共通で「環境設定 → 作者」から登録・一覧確認・追跡解除・今すぐ確認ができる。このタブは即時保存で、「設定を保存」は不要。`GET /api/authors` は `{success, authors:[{site,url}]}`、`POST /api/authors` と `DELETE /api/authors` は本文 `{url}`、`POST /api/authors/check` は `{dry_run}` を受け付ける。

**単発取得との区別**: 通常のダウンロード欄や `download` に作者 URL を入れる操作は、その時点の作品一覧の取得だけであり、追跡登録は増やさない。継続追跡には `author add` または作者タブでの登録が必要。

---

### 28. `hidden` — ✅ 完了 (narou.rs 独自, Ruby版対応外)

作品・タグ・作者・サイトを一覧から非表示にする。表示だけを制御し、更新・変換・バックアップなどの内部処理は非表示作品も対象にする。

| Native CLI | 内容 |
|---|---|
| `add <target>...` | 作品を非表示にする（ID / URL / タイトル / Nコード / alias） |
| `add --tag <TAG>` / `--author <AUTHOR>` / `--site <DOMAIN or サイト名>` | タグ・作者・サイトを非表示にする（繰り返し指定可） |
| `remove ...` | `add` と同じ指定で表示に戻す |
| `list` | 非表示の作品・タグ・作者・サイトを表示する |
| `clear` | すべて解除する |
| `list --show-hidden` | 非表示も含めて作品一覧を表示する |

- 保存は在庫 `hidden`（Native は `.narou/hidden.yaml` / SQLite `app_state('inv','hidden')`、Workers は D1 の `app_state`）。SQL 一覧は `NovelFilter` の除外条件（作品ID / タグ / 作者 fold / サイト fold）で絞り込む。
- タグ非表示はそのタグを持つ作品も隠す。作者は作品レコードの `author`、サイトは `domain` または `sitename` で照合する。
- Web UI / Workers API: `GET /api/hidden`、`POST /api/hidden`（`action: add|remove|clear` と `novels` / `tags` / `authors` / `sites`）。Web UI は一覧の「非表示も表示」、作品行の右クリック、オプション →「非表示設定...」から操作する。

---

### 29. `virtual` — 🟡 部分 (narou.rs 独自, Ruby版対応外)

> 複数の実小説を 1 つのバーチャル小説（`ncode = vs_<ID>`）として登録・管理する

| サブコマンド | 説明 |
|---|---|
| `add --title <TITLE> [--author <AUTHOR>] [--site <SITE>] [--domain <DOMAIN>] [--tag <TAG>]... [--attribute <小説\|漫画>] <members>...` | 既存の複数作品を指定順にまとめてバーチャル小説を登録する。`--author` / `--site` は既定で空文字。`--tag` は繰り返し指定可。`--attribute` はメンバー属性が混在する場合の指定用。`members` は ID / URL / タイトル / Nコード / alias（重複は先着順で除去） |
| `list` | 登録済みのバーチャル小説を一覧表示する（`ncode`、タイトル、作品数、属性・混合の有無、非表示タグ `vs_<ID>`、各メンバーの位置・ID・タイトル） |
| `order <target> <order>` | 現在の 1 始まり位置をカンマ区切りで全件指定し、結合順を変更する（例: `2,1,3`）。`<target>` は `vs_<ID>`・数値 ID・その他ターゲット解決に対応 |
| `append <target> <members>...` | 既存のバーチャル小説の末尾にメンバーを追加する（指定順、重複除去）。既に別のバーチャル小説に属する作品やバーチャル小説自身は拒否する |
| `attribute <target> <小説\|漫画>` | メンバー属性が混在するバーチャル小説の属性タグを `小説` または `漫画` に変更する |
| `remove <target>` | バーチャル小説を削除する（メンバーの実作品は削除せず保持する） |

```sh
narou virtual add --title "シリーズまとめ" --author "作者名" --site カクヨム 1 2 3
narou virtual list
narou virtual order vs_1 2,1,3
narou virtual append vs_1 4 5
narou virtual attribute vs_1 漫画
narou virtual remove vs_1
```

**実装・挙動メモ**:
- バーチャル小説自体も `novels` の 1 行として `ncode = vs_<ID>` で登録され、同名の非表示管理用タグ `vs_<ID>` が自動付与される。
- メンバーに属する個別作品は通常の一覧表示から自動除外される。
- `append` / `order` / `remove` では作品レコードと所属情報を同じ保存境界で更新し、タグ・話数（`general_all_no`）・最新話掲載日を再計算する。
- `convert vs_<ID>` でメンバーを登録順に結合した EPUB を出力する。親（`ncode = vs_<数字>`）は `update` の取得対象外（`--force` 時も同じ）。
- 属性タグ（`小説` / `漫画`）はメンバーの属性から自動分類され、混在時のみ `add --attribute` / `attribute` で変更できる。
- Web UI からも「オプション」メニューの各項目および `/api/virtual_novels` API 経由で同じ操作が行える（詳細は `WEBUI.md` §3.11）。

---

### 30. `export` / `import` — ✅ 完了 (CLI) / Web v2 現行仕様 (narou.rs 独自, Ruby版対応外)

選択した作品の小説データを ZIP で持ち出し、別のライブラリへ取り込む。

| コマンド | 内容 |
|---|---|
| `export <target>... [-o FILE]` | 作品を ZIP へ書き出す。target は ID / URL / タイトル / Nコード / alias。省略時は `narou-export-<日時>.zip` |
| `import <FILE> [--overwrite\|--skip]` | ZIP を取り込む。既定は既存作品をスキップ。`--overwrite` で置換 |

- ZIP: `manifest.json` + 通常ファイルの `novels/<index>/...` + 挿絵の共有ブロブ `blobs/<sha256>`。作品メタデータ（`toc_url` / title / author / sitename / domain / tags / novel_type / ncode）と各ファイルのサイズ・SHA-256 を manifest に記録する。
- ZIP 形式は `3`（旧形式 `1` / `2` も読み取り可）。`挿絵/*` は内容 SHA-256 ごとに `blobs/<sha256>` へ 1 回だけ書き、各作品のファイルは manifest の `blob` から参照する。複数の小説が同じ挿絵を使っていても ZIP 上の実体は 1 つで、取り込み時は作品ごとの `挿絵/<名前>` へ復元される。
- バーチャル小説だけの指定でもメンバーを重複なく先に格納し、親の `virtual_members` に作品 URL を結合順で記録する。親には自身の変換設定・置換規則・明示的な表紙だけを同梱し、本文を複製しない。
- 取り込みは通常作品を復元してから取り込み先 ID で親を登録する。既存メンバーのスキップ・親の再取り込み・構成順の上書きに対応し、メンバー失敗時は親を公開しない。親の永続識別 URL はライブラリ ID と分離し、取り込み先の `vs_<ID>` と内部タグを再生成する。Native で正規の作品 ID `0` が割り当てられたメンバーも扱う。
- CLI の Native 書き出しは専用の一時ディレクトリへ完全な保存内容を取得する。SQLite のミラー無効時も raw・履歴・生成物・利用者ファイルを含め、S3 の挿絵も同梱する。実行中の変換先へ一時復元せず、その生成物を後片付けで削除しない。
- Native は旧データのエスケープ済みフォルダ名も既存の保存先として解決する。全角の `：` / `＜` / `＞` や末尾の `．` などを含む既存データを、DB・フォルダ名の書き換えや作品の読み飛ばしなしで書き出せる。本文・設定の読み書きも同じ既存フォルダを参照し、別の正規名フォルダを作らない。両方が存在する場合は正規名を優先し、自動的に内容を統合しない。
- SQLite 管理の旧形式バーチャル小説も永続識別 URL へ補正して書き出せる。FS→SQL 移行後の識別情報は SQL 側の所有権で更新し、退役済みのファイル側ゲートを再使用しない。
- Worker は作品フォルダの一覧を挿絵索引で補完し、S3 の共有プールにだけ存在する画像も同梱する。画像の実体は共通の論理キーで確認し、旧配置への読み取り互換を維持する。
- Web v2 の ZIP 生成・検証・展開は Dedicated Worker 上の WASM が担当し、ZIP 全体をサーバーへ送る方式へフォールバックしない。パス・重複・宣言サイズ・CRC・SHA-256 を検証し、非公開 stage の保存成功後だけ作品を公開する。
- 通信要求はフレームを含め 8 MiB / 100 レコード以下に分割する。作品全体・全 ZIP の展開サイズに旧来の 512 MiB 一律上限は置かず、manifest・索引・メタデータの制御上限と有界バッファを別に管理する。
- Web の既定 `runtime` は raw・履歴・確認済みの派生物を snapshot・本文通信の前に除外し、本文・目次・設定・挿絵・未知の利用者ファイルを保持する。catalog の除外件数・用途は開始前に表示する。`complete` は保存先が対応する保守データも対象にし、Worker は raw を新規保存しない。
- Web UI は `/api/transfer/v2` の session / チャンク API（v0.6.7 以降）を使用する。session と操作の永続 ACK で再送・再開を扱い、公開済み作品をキャンセルで巻き戻さず、未公開分を回収する。既存の Web 認証ミドルウェア配下で動作する。
- 一時停止・再開・破棄は同じ操作IDで永続receiptを再送できる。確定したrevision競合だけを再照合し、423や通信断では元のfingerprintを維持する。試行上限後も未確定操作を保持し、未完了を成功表示しない。DELETEの操作IDはqueryまたは専用ヘッダで渡す。
- S3 への取り込みでは、ファイル一覧や各ファイルの受信後、保存先での確定を待ってから次へ進む。確定待ちで一時停止した場合も、同じ ZIP で再開すると受信済みの部分を再送せずに確定を続ける。
- NativeでSQLiteを選択済みなのに管理DBを開けない場合、転送capabilitiesはSQLiteのまま利用不可と理由を返し、永続変更を拒否する。転送を黙ってYAML管理へ切り替えない。
- Web v2 の終端回収は元の owner / epoch で stage を abort してから進め、24時間の lease 期限を待ち続けない。バーチャル小説のメンバーは、保存済みの投影内 URL 索引で解決し、消失・所属競合は公開前の plan 競合として扱う。
- Web v2 の計画表示は題名の先頭200文字を使い、公開時は題名全体を保持する。閉鎖後の取消・回復では公開用メタデータを読み直さず、永続化済みの公開ID・owner・epochで巻き戻す。巻き戻し完了時に `rolled_back` の receipt と失敗理由（ある場合）を `/plan` に残し、計画上の新規・上書きを成功と数えない。元の所有権・確定印の検証は維持する。
- 上書きはアーカイブに含まれるファイルだけを置換し、既存の余分なファイルや新しい話を削らない。CLI の既存取り込みでの `sqlite.mirror-files=false` の制限と、Web v2 の参照公開は別経路として確認する。詳細は `WEBUI.md` §6.1b。
- ブラウザ保存は File System Access または Service Worker の pull 型ストリームを使い、全量 `Blob` 化へフォールバックしない。FSA の picker はクリック中、SW の開始は最初の ZIP byte まで遅らせる。保存先の書き込みを待って次のチャンクを受け取り、中継の状態消失・明示的な完了通知前の切断・キャンセルを成功扱いしない。
- 共通コア `src/transfer` は wasm32 でもビルドでき、CLI / Native Web API / Worker / ブラウザ WASM が生成・検証・取り込み計画を共有する。
- **Web の完了判定**: 元ブランチの実Firefox大容量往復・Chromium FSA・隔離provider・workerd/D1の観測範囲は [`docs/client-transfer-design.md`](docs/client-transfer-design.md) §16.1、統合ツリーの確認は §16.2 を参照。対象別の成功を全suite一括成功や全providerでの受入完了とは扱わない。サマリの `export` / `import` の完了はCLIを指し、Web全体やHTTP 413の解消・公開済みを意味しない。
- **書式 (ZIP の中身) の詳細は [`docs/transfer-archive-format.md`](docs/transfer-archive-format.md)** を参照 (`manifest.json` のスキーマ・検証ルール・衝突規則・同梱するファイル・挿絵の扱い)。

---

### 31. `login` — ✅ 完了 (narou.rs 独自, Ruby版対応外)

ブラウザのある端末とダウンロード実行ホストが別であることを前提にしたログイン情報管理コマンド。取得側は別実行ファイル `narou_rs_login` が担当し、本コマンドは受け入れ・書き出し・一覧・登録・追加・並べ替え・削除を行う。

| サブコマンド | 内容 |
|---|---|
| `list` | サイトごとにログインを番号・名前・短縮 ID・ホスト数つきで表示 (Cookie 値は `name=…` に伏せる) |
| `import <file> [--passphrase P] [--replace] [--name N]` | `narou_rs_login --export` の書き出しファイル (YAML) を取り込む。`--name` でそのファイルが持ち込むログインに名前を付ける (`本垢` など)。`--replace` で取り込みに含まれないサイトを削除 |
| `export <file> [--passphrase P] [--clear-text]` | 保存済み情報を書き出しファイルへ出力。`--passphrase` 指定時は Argon2id→XChaCha20-Poly1305 で暗号化 |
| `rename <site> <番号> <名前>` | ログインに名前を付ける (`""` で名前を消す)。番号は `list` の 1 始まり |
| `order <site> 2,1,3` | 現在の位置 (1 始まり) を新しい試行順に並べ替える。件数・重複は検証 |
| `clear [site] [--index N]` | 1 サイト分 / `--index` でそのサイトの 1 件だけ / 引数なしですべて削除 |

CLI での Cookie 直接登録（`set` / `add`）は廃止した。登録経路は、`narou_rs_login` のブラウザ取得、書き出しファイルの取り込み、および Web UI の「環境設定」→「ログイン」タブでの Cookie ヘッダー直接登録（`POST /api/login/cookie`）である。CLI では名前と順序の管理・取り込み・書き出し・削除を行う。

**取得用 bin**: `narou_rs_login` は小説・作者・トップページの URL、サイト名、親ドメインも受理し、通常は YAML の `login_url` を開く。`login_wall_error: login` のサイトに作品・作者 URL を渡した場合は、そのページを開いてブラウザ確認を行えるようにする。アルファポリスは `narou_rs_login alphapolis.co.jp --name 本垢` で取得できる。対象作品の保存後確認は共通の取得・YAML 前処理と設定済み `user-agent` を使い、HTTP エラーやログイン壁を成功表示しない。Cookie の保存だけで WAF 通過や閲覧権限を保証するものではない。

`narou_rs_login <作品または作者URL> --browser-token` はサイト定義の `browser_token` に従う。`script_url` / `function` を指定したサイト（ノベルアップ＋）では隔離ブラウザ内で正規 SDK を使う。`wait_for_page: true` のサイト（アルファポリス）では SDK を注入せず、対象ページの通常のブラウザ確認を使う。両方式で `cookie_name` が必要で、SDK 設定と `wait_for_page` は併用できない。SDK 方式だけ、`--port` 未指定時は空き非 0 ポートを使う。確認・ログイン後に Enter で保存し、実際の取得で有効性を確認する。CAPTCHA は手動操作が必要。

Native の連続取得では `NAROU_RS_BROWSER_TOKEN=1` を指定すると、検出したブラウザ確認やログイン壁で同梱 `narou_rs_login` を呼ぶ（既定オフ、Chromium 系ブラウザが必要）。アルファポリスのページ方式は、ブラウザ接続後に発行を最大15秒待ち、対象 URL に適用される指定 Cookie が得られた場合だけ再試行する。常駐ブラウザにはせず、目次は1回、本文は各話、作者一覧はページ・ログイン ID の組み合わせにつき1回まで。保存済みアカウントの Cookie・ログイン ID・名前・順序を維持する。確認が完了しなければ従来の認証エラーで止まり、CAPTCHA の自動解読や通過保証は行わない。Worker ではブラウザを起動しない。
一時ブラウザプロファイルは取得後に削除する。Windows などでブラウザ終了後もファイルがロックされて削除できない場合は警告し、有効なトークンの保存・再試行は続ける。取得自体に失敗した場合は元のエラーを返す。

カクヨムは `narou_rs_login kakuyomu.jp --name NEXT`、または対象作品 URL の指定で `/auth/login` を開く。NEXT の有料部分にはアカウントの閲覧権も必要で、ログイン済みというだけで取得可能とは判定しない。未ログイン・権利なしでは警告付きで無料分を取得し、保存済みの話を欠く部分一覧では更新を見送って既存データを保持する。

**保存形式**: `login_cookie` inventory (SQLite `app_state` / `.narou/login_cookie.yaml`) に、**1 サイト = 順序つきログイン配列** (`LoginGroup { id, site, label, cookies: [{ host, cookie }], added_at }` の JSON 配列) を `enc:v1:<nonce>:<payload>` として暗号化保存。並び順がそのまま試行順になる。鍵は `.narou/login.key` (初回作成、Unix では 0600) または `NAROU_RS_LOGIN_KEY` (base64)。在庫のキー (サイト名) を AEAD の associated data に束ねるため別サイトへの流用は不可。旧形式の平文値はそのまま読め (ホスト名で束ねた旧暗号文も可)、次回保存時にサイト単位の新形式へ移行する。

**1 ログイン = 複数ホスト (取り込んだ 1 ファイル = 1 ログイン)**: ブラウザのセッションは `pixiv.net` と `www.pixiv.net` のように複数ホストにまたがるため、取得側はサイトのドメインファミリーを 1 つのログインにまとめて保存する。送信時は `merged_cookie()` が各ホストの Cookie を 1 本の `Cookie:` ヘッダに畳み、名前が衝突したときは具体的なホストを優先する。まとめ先のサイト名はサイト定義 (`webnovel/*.yaml`) のドメインで決め、定義が無ければホストを使う (親ドメインのキーは配下の定義があればそこへ寄せる)。

ドメインファミリーの収集・サイト名への畳み・親ホストの検索は Public Suffix List を使い、`co.jp` のような複数ラベルの suffix を別サイトの共有範囲と誤認しない。アルファポリスの `alphapolis.co.jp` / `www.alphapolis.co.jp` は 1 サイトへまとめ、無関係な `*.co.jp` や suffix 自体は同じログインへ入れない。

旧形式 (版 1 の host→cookie、版 2 のホストごとの一覧) は読み取り時に**ホストごとに並べ直してから 1 ログインへ畳み直す**ので、1 ファイル = 1 セッションのまま入る (版 2 の同じ位置は同じアカウント)。過去にホストごとに分解されたまま保存されたデータも、読み込み時に「ホストが重ならず Cookie 名も衝突しない」ログイン同士を 1 つに畳んで書き戻す。

**セッション ID**: 各ログインに UUID を振り（保存値に含める）、小説レコードは `requires_login` に加えて `login_session`（成功したログインの ID）を持つ。フラグ付きの小説は次回以降その ID のログインを最初のリクエストから送るため、一覧の総当たりをしない。ID の無い旧データはストア読み込み時に採番・保存される。

**試行順の使われ方**: ダウンロード時、ログイン壁 (404 / `login_pattern`) か部分一覧 (`login_partial_pattern`) のときに保存済みを**順に試す**。ログイン壁は成功した時点で、部分一覧は「欠けが消えた／取得話数が増えた」時点で打ち切る。採用したログインはその後の本文取得にも使う。`Set-Cookie` の書き戻しは、その応答で実際に送ったログインだけを更新する (別アカウントのセッションを壊さない)。

ログイン画面を返す初回 GET の再利用も同じ再試行処理へ渡す。HTTP 200 のままログイン壁が残る資格情報は採用せず、資格情報が無い／全件失敗なら題名なし・0 話の小説を作らない。アルファポリスの未レンタル話は YAML が `login_partial_pattern` で示し、保存 Cookie を試した後も制限が残れば無料公開・レンタル済みの話だけを取得する。後からのレンタルは通常の更新で追加でき、保存済みの話が欠ける部分一覧では既存データを保持する。

**データ管理方式 (YAML / SQLite)**: Web UI の「環境設定」→「WEB UI」タブに「データ管理方式」があり、現在のモード表示・SQLite 管理への移行・YAML 管理への復帰ができる。API は `GET/POST /api/storage/mode` (実装 `src/web/storage.rs`、`narou db export-yaml --in-place` と同じ書き出しを先に行う)。`NAROU_RS_LEGACY_YAML=1` のときは固定され、API は `locked_by_env: true` を返す。

**書き出し形式**: `version`/`exported_at`/`library`/`encrypted`/`kdf`/`salt`/`payload`/`sites` を持つ YAML エンベロープ (version 3)。`narou_rs_login --export <file>` が生成し、ライブラリ外ではそれが既定の出力になる。version 2 (`credentials:` にホストごとの 1 本) と version 1 (`cookies:` のホスト→Cookie マップ) も読み取り可能。

**書き出しの保護**: `--passphrase` は 8 文字以上を要求し、空文字・短すぎる値では書き出さない (取り込みは旧ファイル互換のため任意長のパスフレーズを受け付ける)。書き出しファイルは Unix では 0600 で作成し、既存のシンボリックリンクは追従しない。

**ブラウザ取得**: 既定は `--remote-debugging-port=0` で起動し、`<profile>/DevToolsActivePort` と `/json/version` の WebSocket URL が起動したブラウザの port/host/path と一致することを確認してから Cookie を取得する。`--port` の明示指定や `--browser-token` の非 0 ポートでも、起動した子プロセス自身の stderr に通知された Browser エンドポイントの port/host/path と照合し、同じポートの別プロセスへ接続しない。起動通知の読み取り・接続・ハンドシェイク・送受信にはサイズと待機上限を置く。取得後は Cookie 配列を複製せずに処理し、ブラウザの終了を待ってからプロファイルを片付ける。

**ヘルプ**: トップレベル一覧と `narou login -h` は実装と同期している。`-h` の `<sub>` 一覧は `list`/`import`/`export`/`rename`/`order`/`clear` を、Examples は `rename`・`order`・`clear --index` を含む主要形を、オプション一覧は `--passphrase`/`--replace`/`--clear-text`/`--name`/`--index` を表示する。
**Web UI**: Web UI の「環境設定」→「ログイン」タブで一覧（サイト → 名前つきログイン）・取り込み（名前欄つき。空欄ならファイル名を使用）・Cookie ヘッダー直接登録（URL / ドメイン / サイト名解決・先頭の `Cookie:` 除去・形式検証・暗号化保存・マスク表示）・名前変更・並べ替え（上下ボタン）・1 件削除・サイト削除・全削除に対応する。取り込みはファイル選択（FileReader）と貼り付けの両方に対応。API: `GET /api/login`、`POST /api/login/import`、`POST /api/login/cookie`、`POST /api/login/rename`、`POST /api/login/order`、`DELETE /api/login`、`DELETE /api/login/{site}`、`DELETE /api/login/{site}/{index}`。

---

### 32. `api` — ✅ 完了 (narou.rs 独自, Ruby版対応外)

外部公開 API (`/api/v1`・`/api/v2`) の Bearer トークンを管理する。v1 の一覧・目次・本文・EPUB・MCP は v2 でも同じパス末尾・引数・出力形式で利用でき、v2 は `POST /api/v2/jobs`（取得・更新の投入）と `GET /api/v2/jobs/{id}`（状態・話数進捗・失敗理由・管理 ID と新着話の結果）を追加する。MCP は v2 と同じ面をツールとして公開し、読み取り系のツールに加えて `create_job`（投入）と `get_job_status`（状態・結果）を備える。HTTP の `/api/v2/jobs` と MCP のツールは同じアダプタを通るため、同じ要求には同じ結果が返る。stdio 版 (`narou_rs_mcp`) でも投入でき、実行は `narou web` のキューワーカーが行う（未起動なら待機のまま残る）。同じトークンで利用し、取得結果は再試行後も保持する。仕様は [`docs/external-api.md`](docs/external-api.md) を参照。

| サブコマンド | 内容 |
|---|---|
| `create [名前]` | 新しいトークンを作る。作成したトークンを表示する (値はこの時だけ平文で出る) |
| `list` | 保存済みトークンを名前・ID・指紋・作成日時つきで表示する |
| `delete <ID>` | トークンを削除する。`-` や `--` から始まる ID も、そのまま指定できる |
| `info` | 外部 API の URL・認証モード・エンドポイント一覧を表示する |

保存先は在庫 `api_tokens` (Native は `.narou/api_tokens.yaml` / SQLite `app_state`、Worker は D1 `app_state`)。値は平文 (設定の `server-basic-auth.password` と同じ扱い) で、`external-api.require-token` (既定 true) が有効なあいだ Bearer トークンとして照合される。

一覧のページ処理と目次・本文の識別子は HTTP / stdio MCP の共通サービスで解釈する。通常作品の本文キーは話番号、バーチャル小説は `メンバーID:話番号`。HTTP の `limit=all&offset=N` は N 件目以降を返し、全話取得は本文を欠落・破損のまま成功させない。入力・欠落・競合・内部障害の応答は Native／Workers で共通化している。

Cloudflare Workers では Cloudflare Zero Trust の Service Token (`CF-Access-Client-Id` / `CF-Access-Client-Secret`) を優先し、その資格情報が secret に入っていれば narou の Bearer トークンは求めない。Access を設定していない Worker では Bearer トークンを要求する。

---

### 33. `epub-order` — ✅ 完了 (narou.rs 独自, Ruby版対応外)

話順が実際に変わると、掲載順に戻した場合も含め、対象作品の更新日 (`last_update`) だけを保存日時に更新する。最新話掲載日 (`general_lastup`) は変更しない。バーチャル小説は親作品だけを更新する。同じ並びの再保存では日時を変更しない。

`narou epub-order 12` で現在の並びと元の目次番号を確認し、`narou epub-order 12 3,1,2` のように元の番号を全話分、重複なく指定する。バーチャル小説も `narou epub-order vs_7 1,3,2,4` のようにメンバーをまたいで指定できる。

変更は次回の EPUB 生成から反映する。既存のファイルは `narou convert 12` などで再生成する。元の目次や更新順は変更しない。新着は末尾に加わる。`narou epub-order 12 --reset` で現在の目次順（バーチャル小説は現在のメンバー順）に戻す。

---

## 設定型定義参照

設定値の型は `setting.rb` で定義されている。Rust 側でも同等の型定義が必要。

| 型 | 説明 | 例 |
|-----|------|-----|
| `:boolean` | 真偽値 | `true` / `false` |
| `:integer` | 整数 | `10` |
| `:float` | 浮動小数点 | `2.5` |
| `:string` | 文字列 | `"Kindle PaperWhite"` |
| `:directory` | ディレクトリパス (存在チェック) | `"/path/to/dir"` |
| `:select` | 選択肢から一つ | `device`: `kindle`, `kobo`, 等 |
| `:multiple` | 選択肢から複数 (カンマ区切り) | `economy`: `cleanup_temp,send_delete` |
