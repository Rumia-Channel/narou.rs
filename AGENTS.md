# narou.rs — AGENTS.md

narou.rb（Ruby 製 Web 小説管理・電子書籍変換ソフト）の Rust 互換実装。Native CLI / Web UI (`narou_rs`)、Cloudflare Workers (`worker_entry`)、外部取得リレー (`relay`)、ブラウザ用 WASM (`transfer_wasm`, `epub_wasm`) を単一ワークスペースで提供する。

全 34 コマンド（narou.rb 24 + Rust 拡張 10）実装済み（✅ 完了 29 / 🟡 部分 5: `download`, `update`, `convert`, `web`, `virtual`）。仕様と残差の正本は `COMMANDS.md`。

## 1. 移植・互換ポリシー

- **外部挙動の完全互換**: 互換性の対象は外部から観測できる挙動であり、妥協しない。
  - CLI / API の引数・help・出力・エラー文・終了コード。
  - 設定位置（`.narou/local_setting.yaml`, `~/.narousetting/global_setting.yaml`）、`.narou/` 配下（`database*.yaml`, `alias`, `freeze`, `tag_colors`, `latest_convert`, `queue`, `notepad.txt` 等）、`webnovel/*.yaml`、`converter.yaml` の Ruby 版との相互読み書き互換。
  - `narou setting` での全設定キー（未実装周辺機能や動的 `default.*` / `force.*` / `default_args.*` を含む）の読み書き・削除。
  - 最終的な青空文庫テキスト・EPUB 等の変換出力ファイル。
- **内部設計の自由度**: 外部互換を守る限り、内部構造・処理順序は Ruby の逐語移植にせず、保守性・安全性・検証容易性の高い Rust 設計を選ぶ。Ruby 参照元は `sample/narou/`（gitignore 済み、upstream: `whiteleaf7/narou`）。
- **初期化・プリセット**:
  - `narou init` は `.narou/`・`小説データ/`・編集用 `webnovel/*.yaml` を作成し、`local_setting.yaml` 等へ大量の既定値を初期書き込みしない。
  - AozoraEpub3 テンプレート判定（元祖 `OPS/css_custom/vertical_font.css` vs 電書協 `item/style_custom/font.css`）は `converter::dakuten_font::AozoraTemplateKind` に一元化する。
  - `preset/` の利用者設定（`AozoraEpub3.ini`, `custom_chuki_tag.txt`）は配布物に同梱せず更新でも上書きしない。既定値は `*.default` に分離し `src/preset.rs` で「利用者設定 → 同梱 `.default` → 埋め込み既定値」の順に解決する。

## 2. サイト定義 (`webnovel/*.yaml`) と `preprocess:` DSL

- **ハードコード禁止**: サイト別の URL・前処理・抽出・`headers`・`min_interval`・`site_family`・ログイン判定 (`login_url` / `login_pattern` / `login_partial_pattern`)・作者追跡 (`author_*`)・属性分類 (`work_type_rules`) はすべて `webnovel/*.yaml` と `preprocess:` DSL (`src/downloader/preprocess.pest` + `interpreter.rs`) に記述する。Rust 本番コードにサイト名・ドメイン・サイト固有セレクタ/正規表現/JSON パスの分岐や専用関数を置かない（テスト・fixture は可）。
- **対応順序**: (1) 既存 YAML / DSL で表現 → (2) 不足ならサイト非依存の汎用機能として DSL・共通抽出を拡張 → (3) YAML から利用。暫定 Rust 処理が不可避な場合は実装前に理由と YAML へ戻す条件を明示しユーザー了承を得る。
- **DSL・マージ規約**:
  - 真偽判定は Ruby 寄りで **数値 `0`・空文字・空配列・`null` は偽**（`0` を取りうる数値で存在分岐しない）。
  - `preprocess` は TOC・本文・小説情報・作者一覧の全フェッチで走るため `${url}` や JSON 構造でページ種別を判定する。追加取得 `request(url)` / `fetch_json(url)` は要求記録後に `FetchPolicy` 経由で取得し最大 4 ラウンド再実行する（結果は `fetched["<url>"]`）。
  - ユーザー側 `webnovel/*.yaml` は `version >= 同梱版` のときキー単位で上書きマージされる (`merge_user_definition_yaml`)。**同梱 YAML の既存キーを変更したら必ず `version` を上げる**。

## 3. アーキテクチャ・I/O・ランタイム境界

- **可搬コアと Feature 分離**:
  - 可搬層（`platform`, `application`, portable `db` / `downloader` / `converter` / `transfer`）に Native 依存（`std::fs`, OS `Path`, `reqwest`, `curl`, 子プロセス）や Worker 固有型（`workers-rs`, `wasm-bindgen`）を入れない。`converter` の FS/プロセス処理は `#[cfg(feature = "native-runtime")]` で隔離する。
  - オブジェクト識別は `/` 区切り論理 `ObjectKey` を使い、挿絵キー生成は保存・読み出しとも `platform::illustration_key` に集約する。
  - 非同期変換等の future は `Send` を維持する（`Rc<RefCell<_>>` を使わず `clippy::future_not_send` を allow で隠さない）。
  - Web UI・外部 API (`/api/v1`, `/api/v2`, `/api/read/v1`)・MCP は `src/application/` の共通実装・ポート（`ExternalJobService` 等）を通し、Native・Worker・stdio MCP (`narou_rs_mcp`) で同一 JSON を返す。reader/writer 分割配備の Worker では MCP POST をすべて writer へ転送する。
- **設定・状態ストレージ**:
  - `local_setting` / `global_setting` の本番読み書きは `src/db/settings.rs` を唯一の入口とし、設定 YAML を直接 `fs::read_to_string` / `fs::write` しない。
  - `~/.narousetting/global_setting.yaml` はライブラリ外設定のため SQLite モードでも常にファイル維持（`FileOnly`、取込・退避禁止）。
  - 管理方式の既定は YAML 管理で、`.narou/storage-backend` (`sqlite`) または Web UI で `.narou/db.sqlite` に切り替える（`NAROU_RS_LEGACY_YAML=1` は強制 YAML、`narou-compat=true` は YAML 併記）。SQLite 時も `IndexStore` は全レコードから再構築する。
  - ローカル在庫（`freeze`, `author`, `favorite_tags`, `tag_sequence`, `login_cookie`, `hidden`, `site_definitions` 等）は `Inventory` / Store ポート経由で更新し、生ファイルを直書きしない。`tag_sequence` やバーチャル小説所属情報は作品レコードと同じトランザクション/ロック境界で更新する。
  - Native `.gate/` 読み取りは書き戻しのない `with_reader_gate_read` を使い、更新は `write_gate_file`（namespace ロック → revision ロック順の seqlock）に集約する。
  - S3 設定・識別子はベンダ中立の `s3.*` / `S3_*` に統一し、S3 選択時の設定不備・通信失敗はローカル/D1 へ黙って落とさず **fail-closed** にする。
- **Workers・EPUB・ログイン・リレー**:
  - Workers は有界ストリーム処理を守り、作品・ZIP・EPUB・アニメ全体のメモリ一括保持に戻さない。管理・目次は D1、本文・履歴 (`content_backend`) と挿絵 (`asset_backend`, S3 ハッシュ dedup) は S3 に置き、raw HTML・変換 txt・EPUB は保存せずオンデマンド生成する。設定・定義・secret は isolate 内 `TtlMap` で再デプロイなしに反映する。
  - 組み込み EPUB (`lite`: `aozora_epub3_lite`, git rev pin, GPL-3.0-only) は公開 API (`EpubPreparation` / `EpubBuild`) を共有し、連番・外字・UUID を二重実装しない（切替: `convert.epub-engine` / `NAROU_RS_EPUB_ENGINE`）。`transfer-runtime` (`transfer_wasm`, BSD-2-Clause) に Lite/GPL 依存を混ぜない。
  - 本体はログイン処理を持たず、失敗（404 / `login_pattern` / `login_partial_pattern`）時のみ保存済み `LoginGroup` Cookie で再試行する（取得・登録は `narou_rs_login` / `narou login import` / Web UI）。CLI `narou author` は Native 専用（Workers は Web UI / API）。
  - 外部取得リレーは `relay/` (`narou_relay`, curl/wget のみ) を VPS・自宅回線で独立運用する。ホスト固有分岐や廃止済みの SORAHOST / Cloud Run / Node リレー・本体 CI 連動を再導入しない。
- **ログ出力**:
  - `src/logger.rs` は **lib 側 (`narou_rs::logger`) のみにコンパイル**する（`main.rs` に `mod logger;` を置くと状態が二重化しログが欠落する）。
  - コンソール出力は必ず logger / `MessageSink` 経由にし、ログに残らない stdout 直書きを作らない（`list` / `diff` / `help` / `log` のみ `without_logging`）。詳細ログ (`webui.debug-mode`) は `application::debug` に集約する。

## 4. セキュリティ境界

- **Web UI・API 認証**: Native `narou web` は loopback bind かつ Basic 認証なしでも `.narou/ui_token` 由来の `narou_ui_token` Cookie（HttpOnly / SameSite=Strict）または内部制御トークンを `/api/*`・`/ws`・`/novels/{id}/download` に要求する（**reverse proxy 有効時でも loopback なら省略しない**）。Host / WS Origin 許可リストと防御ヘッダー（`X-Frame-Options: DENY`, `frame-ancestors 'none'`, `nosniff`, `no-referrer`）を維持する。`/api/read/v1` は既存認証 + `external-api.allowed-origins` 完全一致のみ許可。Zero Trust Service Token は運用者手動発行とし CI で自動発行・変更しない。
- **アップデート・署名・ZIP**: セルフアップデート取得先は GitHub Releases API の `browser_download_url` のみとしサイズと SHA-256 を照合する。Windows 梱包 (`scripts/package-release.ps1 -Platform win`) は Authenticode 署名を必須検証する。`zip::ZipFile::enclosed_name()` は Windows 予約名判定のバイト境界 panic バグがあるため**使用禁止**（`safe_entry_path` を使う）。
- **秘密情報・権限**: `.narou/login.key`・`.narou/ui_token`・SQLite (`db.sqlite*`)・login export は**作成時から Unix `0600`**（symlink 非追従）とし、鍵・トークンはバックアップから除外する。login Cookie はサイト名を AAD に束縛して AEAD 暗号化し、export は 8 文字未満のパスフレーズを拒否する。鍵・トークン・Cookie・S3 エラー XML 生本文をログに出さない。
- **外部通信・入力検証**: 外部 HTTP 応答の Brotli 展開（`reqwest` の `brotli` やリレーの `curl --compressed`）を有効にしない（gzip/deflate のみ。内部保存の brotli は継続）。`NAROU_RELAY_ENDPOINT` は HTTPS 必須（loopback のみ HTTP 可、暗黙補完なし・fail-closed）。リレーはヘッダー名の大文字小文字を保持し、curl `--header @-` には LF 終端で渡し、`NAROU_RELAY_CACERT` の侵害 CA 指紋を起動時に拒否する。うごイラ ZIP のフレーム上限（16 MiB/frame）・寸法検証と、非リモート `<img src>` の novel 内相対パス制約を守る。

## 5. コーディング・UI・依存規約

- **コード整形差分の禁止**: `git diff` には機能的意味のある変更のみを含める。改行・インデント変更、一行化、`use` / `import` 順の入れ替えなど見た目だけの差分を作らない。
- **Rust Edition 2024**: `{}` や生文字列 `r"..."` 直後に識別子・`.` 始まり式を続けるとプレフィックスエラーになるため、変数代入や空白・セミコロンで区切る。
- **依存関係**: `Cargo.toml` の依存追加・更新は原則 `cargo add` / `cargo update` を使う（手編集が不可避なら理由を明示し `cargo check` で確認）。`reqwest` は `native-tls-vendored` を使い `rustls` / `brotli` を入れない。`getrandom` の `wasm_js` は `wasm32` 限定にして native に `wasm-bindgen` を混ぜない。CI の `Swatinem/rust-cache` は `save-if: false`（復元専用、共有は sccache）を維持する。
- **Web UI (CSS / JS)**:
  - 色・サイズ・間隔等はハードコードせず `base.css` / テーマの **CSS 変数 `var(--xxx)`** を使う。
  - サイズ・余白・フォントサイズ・`@media` ブレークポイントには `px` 等の絶対単位を使わず **`em`・`rem`・`%`・`vw`・`vh` 等の相対単位のみ**を使う。
  - ブラウザ標準の `alert` / `confirm` / `prompt` は使わず `src/web/assets/js/ui/dialog.js` を使う。新規 JS モジュール追加時は `src/web/frontend.rs` の配信表にも登録する。
- **文書パス・サブエージェント**: 文書には PC 固有の絶対パスや実一時ディレクトリ名を書かず、相対パスや `<検証用ライブラリ>` 等の概念表記を使う。1〜少数ファイルの軽微修正ではサブエージェントを呼ばず直接処理する。

## 6. ビルド・テスト・ドキュメント同期

- **動作テスト必須**: 新機能・挙動修正時は軽微変更でもテストを省略せず、CLI / Web UI（ブラウザ操作）/ Native / Worker / wasm / 変換出力のうち影響する全経路を実際に動かして確認する。不具合修正には修正前に失敗し修正後に通る回帰テストを追加する。未実行の検証は理由を明示し、完了扱いにしない。
- **検証用ライブラリ**: `cargo run` は `.narou/` のあるディレクトリを CWD にする。実データ検証はホーム相対 `Documents/WebNovel`（作品の追加・削除自由）で行い、`%TEMP%` に検証用ライブラリを作らない（一時ディレクトリは必ず `tempfile::TempDir` を使う）。
- **主要コマンド**:
  ```powershell
  cargo check
  cargo test --workspace
  cargo clippy --workspace --all-targets --all-features -- -D warnings
  node worker_entry/tests/run.mjs   # Worker 契約テスト (workerd 必須; 変更後は wrangler dev 再起動)
  ```
- **ドキュメント同期**: コマンド・オプション・help・挙動の変更時は **`COMMANDS.md` をリアルタイム更新**する（Serena メモリ使用時はそちらも同期）。`✅ 完了` は `sample/narou/lib/command/*.rb` とオプション・help・Examples・設定・終了コード・エラー文・周辺動作を突き合わせて一致したときのみ付与し、差分があれば `🟡 部分` にする。転送 ZIP 仕様変更時は `docs/transfer-archive-format.md` を先に更新する。変更履歴は `VERSION.md` のみに書く（`README.md` に履歴本文を書かない）。

## 7. Git・バージョン更新・リリース・Issue 対応

- **Git 運用**:
  - `main` で直接作業しない。通常作業は `develop`（事前に状態確認・`git pull`）、大きな変更は `develop` から短い英数字ハイフンの機能ブランチを切り検証後に `develop` へ統合する。
  - 機能単位で `git diff` / `git status` を確認し、無関係な変更や整形差分を混ぜず英語の短い命令形で commit し、原則 push する（「push しないで」と明示された場合を除く）。
  - `main` 統合・タグ作成・ブランチ削除・破壊的 git 操作（`reset --hard`, 強制 push, 履歴改変 rebase）はユーザーの明示指示・合意があるときのみ行う（`develop` は削除しない）。
- **バージョン更新・ライセンス・監査**:
  - 版数基準は **GitHub の最新 tag / Release の次版**（ユーザー指定優先）。依存更新のみのコミットはリリースコミットに混ぜない。
  - **0.x.0（マイナー）**: (1) `cargo clippy --workspace --all-targets --all-features -- -D warnings` の警告解消、(2) ルートと `about-probe` の両方で `cargo update`、(3) `cargo test --workspace`・Worker wasm・ライセンス再生成の確認を必須とする。
  - **0.0.x（パッチ）**: `cargo update` は任意。clippy / `cargo test --workspace` / `cargo check` を確認し、各 `Cargo.toml`・両 `Cargo.lock`・両 `Third-Party-License*.md` の版数を同一コミットで同期する（依存変更なしなら `python scripts/sync-license-versions.py`）。
  - **ライセンスと監査**: 依存変更時は `cargo-about` 0.9.3 で `Third-Party-License.md`（`about.toml`, `--workspace --features narou_rs/lite`）と `Third-Party-License-non-GPL.md`（`about-non-gpl.toml` + `about-probe/`, 非 GPL ゲート）を再生成し、`python3 scripts/normalize-license-notices.py Third-Party-License.md Third-Party-License-non-GPL.md` で正規化する。直接依存変更時は `about.hbs` の表も更新し `python scripts/check-license-table.py` を通す。ルートと `about-probe` で `cargo audit --deny warnings` を維持する（`.cargo/audit.toml` の ignore は修正版のない unmaintained 勧告のみ）。
  - **リリース手順**: コミット前後・`main` 統合前に `bash scripts/check-release-preflight.sh --base origin/main` と修正ファイルの `rustfmt --edition 2024 --check` を確認 → `VERSION.md` 先頭追記 → `develop` push → `main` 統合・push → `main` の `Container image` CI 成功と未終了の `Release` run が無いことを確認 → `main` 上でタグ作成・push → Release と GHCR 公開を確認。
- **GitHub Issue 調査・返信**:
  - 本文と**最新の全コメント・追記**を読み、報告環境（未記載は Native 扱い。Windows Native の報告に無関係な Workers / D1 / Wasm の話を持ち込まない）に合わせて回答する。
  - 過去返信（issue #35, #36 等）の丁寧な日本語・粒度に揃え、お礼と対応状況に続き「原因（現象との因果関係）」「修正内容」「確認したこと（実測と未確認/推測の区別）」「お試しいただく際の注意（データ影響・復旧手順・対象版と公開状況）」を整理する。Cookie・鍵・認証情報は求めない。

## 8. ワークスペース構成と参照ドキュメント

- `src/`: `main.rs` / `cli.rs` / `bin/`（updater, backup, login, mcp, cargo-local-build）、`commands/`（全 34 コマンド）、`application/`（共通ユースケース・API・MCP）、`platform/`（抽象層・S3・Relay）、`native/`（HTTP・ObjectStore・SQLite 基盤）、`db/`（Database・Inventory・`settings.rs`）、`downloader/`（取得・`site_setting`・`preprocess` DSL・HTML→青空）、`converter/`（青空変換・`user_converter`・device）、`transfer/`（転送 ZIP コア）、`login/`（Cookie 暗号化）、`epub_lite*.rs`（Lite EPUB）、`web/`（Axum サーバー & 静的 UI）
- ワークスペース他: `worker_entry/`（Workers: D1 / S3 / Queue / PushHub DO）、`relay/`（`narou_relay`）、`transfer_wasm/`（BSD-2-Clause）、`epub_wasm/`（GPL-3.0-only）、`about-probe/`（非 GPL 検査）、`webnovel/`（サイト定義）、`preset/`（既定 `*.default`）、`sample/narou/`（Ruby 参照ソース）
- 主要ドキュメント:
  - `COMMANDS.md`（全 34 コマンド仕様・互換状況） / `WEBUI.md`（Web UI・loopback 認証 §8.1.1 等） / `FEATURES.md` / `VERSION.md` / `tests/README.md`
  - `docs/platform-abstraction.md`（抽象層・Workers 有界ストリーム・リレー設計）
  - `docs/cloudflare-workers-migration-plan.md`（Workers D1 + S3 分離・移行・CI 配備）
  - `docs/sqlite-storage-migration-plan.md` / `docs/native-s3-backend.md`（Native SQLite 基盤 / Native S3 挿絵・dedup）
  - `docs/v0.5.0-architecture.md` / `docs/transfer-archive-format.md`（非表示・並列 DL・バーチャル小説 / 転送 ZIP 仕様）
  - `docs/external-api.md` / `docs/zero-trust-service-token.md`（外部公開 API・MCP・Zero Trust）
  - `docs/browser-epub-conversion-design.md`（ブラウザ WASM EPUB 変換）
  - `relay.md` / `docs/vps-relay.md` / `docs/home-relay.md`（外部取得リレー運用）
