# コンテナイメージ (Podman / Docker)

日付: 2026-12-25  
対象: `Containerfile` からビルドする narou.rs の OCI イメージと、rootless Podman / Docker での実行  
関連: [Native Server 運用ガイド](native-server-operations.md) / [GHCR 配布とタグ](ghcr.md) / [S3 バックエンド](native-s3-backend.md) / [バックアップとリストア](backup-restore.md) / [設計と実装計画](native-server-vps.md)

## 1. 概要

リポジトリルートの [`Containerfile`](../Containerfile) は、narou.rs の Native Server を常駐させるための multi-stage OCI イメージを定義します。Docker (BuildKit) と rootless Podman のどちらでもビルド・実行できます。

- **配布イメージ**: `ghcr.io/rumia-channel/narou-rs` (タグは [ghcr.md](ghcr.md))。linux/amd64 と linux/arm64 のマルチアーキテクチャ対応。
- **実行環境**: `debian:stable-slim`、非 root ユーザー `narou` (UID/GID **10001**)、`ca-certificates` / `curl` / `wget` / `tzdata` 入り。
- **既定プロファイル**: `NAROU_RS_PROFILE=server` (ヘッドレス、SQLite 管理、S3 コンテンツ/挿絵バックエンドが既定、初回起動で空ライブラリを自動作成)。
- **既定ビルド**: **GPL 版** (`VARIANT=gpl`、`--features lite`)。AozoraEpub3_Lite (GPL-3.0-only) とブラウザ EPUB 変換用 WASM (`/assets/epub-wasm/*`) を同梱し、Web UI・転送用 WASM (`/assets/transfer/*`) もバイナリへ埋め込みます。
- **通常版 (非 GPL)**: `--build-arg VARIANT=standard` でビルド可能。GPL エンジンを組み込まず、ブラウザ EPUB 変換は利用できません。
- **シークレットは焼き込まない**: Basic 認証パスワード、S3 キー、`NAROU_RS_LOGIN_KEY` などは実行時に環境変数・ファイル・secret で渡します。
- **本リポジトリの範囲**: このイメージと汎用実行例を配布します。本番の Quadlet、ネットワーク、Volume 構成、監視、自動更新ポリシー、他サービスとの統合は利用者または別のインフラ管理リポジトリの責務です。以下の `/srv/narou` やポート・Volume 名は説明用の例であり、固定の配置先ではありません。

### 1.1 イメージの構成

| パス | 内容 |
|---|---|
| `/opt/narou-rs/bin/narou_rs` | 本体 (CLI + Web UI)。Web UI の HTML/CSS/JS、転送 WASM、GPL 版ではブラウザ EPUB WASM を埋め込み |
| `/opt/narou-rs/bin/narou_rs_backup` | ライブラリ全体のバックアップ用ヘルパー |
| `/opt/narou-rs/bin/narou_rs_login` | ブラウザ/Cookie 文字列からログイン情報を保存するヘルパー |
| `/opt/narou-rs/bin/narou_rs_mcp` | 外部 API 相当を stdio で提供する MCP サーバー |
| `/opt/narou-rs/bin/webnovel/*.yaml` | 同梱のサイト定義。`narou_rs` は実行ファイルと同じディレクトリの `webnovel/` を読み、初回起動時にライブラリへコピー |
| `/opt/narou-rs/bin/preset/` | 組み込み EPUB エンジン用の既定 preset (`AozoraEpub3.ini.default`、`custom_chuki_tag.txt.default`、フォント/CSS など) |
| `/opt/narou-rs/docs/` | `LICENSE`、`README.md`、ビルド変種に応じた `Third-Party-License.md` |
| `/usr/local/bin/narou_rs*` | `/opt/narou-rs/bin/*` へのシンボリックリンク (PATH から実行可能) |
| `/data`, `/config`, `/cache`, `/tmp` | 永続/作業ディレクトリ (VOLUME 宣言あり)。詳細は §4 |

- `/opt/narou-rs` は root 所有で、実行ユーザー (10001) からは書き込みできません。自己更新は無効です (`NAROU_RS_DISABLE_SELF_UPDATE=1`、`/version` の `container` が `true`)。
- `target/epub-artifacts/` と `target/transfer-artifacts/` はビルド時に `build.rs` がバイナリへ埋め込むため、実行イメージに `target/` は含まれません。GPL 版では `/assets/epub-wasm/manifest.json` 等が HTTP で配信されます。
- `sqlite3` CLI や Java / 外部 AozoraEpub3 はイメージに含みません。必要な場合は別コンテナやホストのツールを使ってください ([バックアップとリストア](backup-restore.md))。

## 2. ビルド

### 2.1 Podman (rootless)

```sh
# リポジトリルートで実行。既定 = GPL 版 (linux/amd64 などホストと同じアーキテクチャ)
podman build -t ghcr.io/rumia-channel/narou-rs:local .
```

arm64 イメージを x86_64 ホストで作る場合は `--platform` を付けます (QEMU の binfmt 登録が必要で、ネイティブより大幅に時間がかかります)。

```sh
podman build --platform linux/arm64 -t ghcr.io/rumia-channel/narou-rs:local-arm64 .
```

### 2.2 Docker (BuildKit)

```sh
docker build -f Containerfile -t ghcr.io/rumia-channel/narou-rs:local .
```

### 2.3 ビルドの流れ

1. `node:24-bookworm-slim` から `node` バイナリだけを builder にコピー。
2. `rust:1-bookworm` (bookworm = Debian 12) の builder で、`Cargo.lock` に固定されたバージョンの `wasm-bindgen-cli` をインストール。
3. `cargo fetch --locked` と `rustup target add wasm32-unknown-unknown`。
4. `scripts/build-transfer-wasm.mjs --install-bindgen --assert-lean` (ビルド + GPL 非依存グラフ検査) → `--verify`、GPL 版では続けて `scripts/build-epub-wasm.mjs --install-bindgen` → `--verify` を実行。`--install-bindgen` はロック版の `wasm-bindgen` が既に一致していれば何もしません。
5. `cargo build --locked --release --features lite` (通常版は feature なし) で `narou_rs` / `narou_rs_backup` / `narou_rs_login` / `narou_rs_mcp` をビルド。`NAROU_RS_REQUIRE_TRANSFER_ARTIFACTS=1` (GPL 版は `NAROU_RS_REQUIRE_EPUB_ARTIFACTS=1` も) を設定し、WASM 成果物が欠けたままビルドが通らないようにしています。
6. runtime stage は `debian:stable-slim`。非 root ユーザーとディレクトリを作成し、バイナリ・`webnovel/`・`preset/`・ライセンス文書だけをコピーします。

ビルドには crates.io と GitHub (git 依存) へのネットワークアクセスが必要です。初回は Rust のリリースビルド (`lto = true` / `codegen-units = 1`) と WASM ビルドのため時間がかかります。BuildKit / Podman のキャッシュマウント (`/app/target`) とレイヤーキャッシュにより、同じ環境での再ビルドは短縮されます。

### 2.4 ビルド引数

| 引数 | 既定 | 説明 |
|---|---|---|
| `VARIANT` | `gpl` | `gpl`: `--features lite`、転送 + ブラウザ EPUB WASM をビルド・埋め込み (GPL-3.0-only)。`standard`: feature なし、転送 WASM のみ埋め込み (BSD-2-Clause、ブラウザ EPUB 変換なし) |
| `FEATURES` | 空 | `VARIANT` に応じた既定 (`lite` またはなし) を上書きする Cargo feature リスト。GPL ビルドは `lite` または `worker-runtime` を含む必要があり、`VARIANT=standard` では含められません (不整合はビルド失敗) |
| `RELEASE_BUILD` | `0` | `1` で `NAROU_RS_RELEASE_BUILD=1` を付けてビルド (版表記をクリーンな `x.y.z` にし、`/version` の `release_build` を true にする)。CI は `main` とタグで `1` |
| `VERSION` | `0.0.0-dev` | OCI ラベル `org.opencontainers.image.version` の値 |
| `REVISION` | `unknown` | OCI ラベル `org.opencontainers.image.revision` の値 (コミット SHA) |
| `LICENSES` | `GPL-3.0-only` | OCI ラベル `org.opencontainers.image.licenses` の値。通常版では `BSD-2-Clause` を指定 |
| `RUST_IMAGE` | `rust:1-bookworm` | builder のベースイメージ |
| `NODE_IMAGE` | `node:24-bookworm-slim` | `node` バイナリの取得元 |
| `RUNTIME_IMAGE` | `debian:stable-slim` | runtime のベースイメージ |

ビルド例:

```sh
# GPL 版 + リリースラベル
podman build \
  --build-arg VARIANT=gpl \
  --build-arg RELEASE_BUILD=1 \
  --build-arg VERSION=0.7.8 \
  --build-arg REVISION="$(git rev-parse HEAD)" \
  --build-arg LICENSES=GPL-3.0-only \
  -t ghcr.io/rumia-channel/narou-rs:local .

# 通常版 (非 GPL・ブラウザ EPUB エンジンなし)
podman build \
  --build-arg VARIANT=standard \
  --build-arg LICENSES=BSD-2-Clause \
  -t ghcr.io/rumia-channel/narou-rs:local-standard .
```

`docker build` でも同じ `--build-arg` を使えます。

### 2.5 リポジトリ外のものをビルド文脈へ入れない

[`.dockerignore`](../.dockerignore) が `.git`、`.github`、`target/`、`sample/`、ローカルの `preset/AozoraEpub3.ini` / `custom_chuki_tag.txt`、`.env*`、`*.key` / `*.pem`、`node_modules`、ログ類などを除外します。手元の `target/` やビルド生成物がイメージへ混入せず、秘密情報も文脈に入りません。

## 3. 起動

### 3.1 ローカル検証 (S3 なし・単一ホスト)

まずは S3 を用意せず、SQLite + ローカル保存で試す例です。外部公開しないよう、ホスト側の公開ポートは `127.0.0.1` に限定します。

```sh
# Docker の場合は docker volume create / docker run / docker ps / docker logs に読み替え
podman volume create narou-data
podman volume create narou-config
podman volume create narou-cache
podman volume create narou-tmp

podman run -d --name narou-rs \
  --restart unless-stopped \
  -p 127.0.0.1:8080:8080 \
  -v narou-data:/data \
  -v narou-config:/config \
  -v narou-cache:/cache \
  -v narou-tmp:/tmp \
  -e NAROU_RS_CONTENT_BACKEND=sqlite \
  -e NAROU_RS_ASSET_BACKEND=local \
  -e NAROU_WEB_USER=admin \
  -e NAROU_WEB_PASSWORD='change-me-to-a-long-random-password' \
  ghcr.io/rumia-channel/narou-rs:stable
```

```sh
podman ps --filter name=narou-rs
podman logs -f narou-rs
curl -fsS http://127.0.0.1:8080/healthz
curl -fsS http://127.0.0.1:8080/readyz
curl -fsS http://127.0.0.1:8080/version
```

ブラウザで `http://127.0.0.1:8080/` を開き、`NAROU_WEB_USER` / `NAROU_WEB_PASSWORD` で Basic 認証します。イメージの既定 bind は `0.0.0.0` ですが、ホスト公開を `127.0.0.1` に限定しているため LAN 外からは届きません。`-p 8080:8080` で全インターフェースへ公開する場合は、必ず TLS 終端のリバースプロキシ / Cloudflare Tunnel + Access と Basic 認証を併用してください ([運用ガイド §4](native-server-operations.md#4-認証リバースプロキシcloudflare-access))。

### 3.2 S3 + Basic 認証 + read-only rootfs の構成例 (汎用)

[`deploy/examples/quadlet/narou-rs.env.example`](../deploy/examples/quadlet/narou-rs.env.example) を元に `/srv/narou/narou.env` (権限 0600) を作り、S3 接続情報と `NAROU_WEB_USER` / `NAROU_WEB_PASSWORD` (または後述のパスワードファイル / `*_FILE`) を設定します。`NAROU_RS_PROFILE=server` の既定では、S3 設定が欠けたまま起動すると fail-closed で終了します。値は利用者の環境に置き換えてください。

```sh
# rootless Podman の例。:U でバインド元をコンテナ内 UID 10001 相当へマップし、:Z で SELinux ラベルを付ける
mkdir -p /srv/narou/data /srv/narou/config /srv/narou/cache /srv/narou/tmp
podman run -d --name narou-rs \
  --restart unless-stopped \
  --read-only \
  --read-only-tmpfs=false \
  -p 127.0.0.1:8080:8080 \
  --env-file /srv/narou/narou.env \
  -v /srv/narou/data:/data:U,Z \
  -v /srv/narou/config:/config:U,Z \
  -v /srv/narou/cache:/cache:U,Z \
  -v /srv/narou/tmp:/tmp:U,Z \
  ghcr.io/rumia-channel/narou-rs:stable
```

```sh
# Docker (rootful) の例。バインド先は事前に UID/GID 10001 へ所有権を付ける
sudo install -d -o 10001 -g 10001 -m 0750 /srv/narou/data /srv/narou/config /srv/narou/cache /srv/narou/tmp
docker run -d --name narou-rs \
  --restart unless-stopped \
  --read-only \
  -p 127.0.0.1:8080:8080 \
  --env-file /srv/narou/narou.env \
  -v /srv/narou/data:/data \
  -v /srv/narou/config:/config \
  -v /srv/narou/cache:/cache \
  -v /srv/narou/tmp:/tmp \
  ghcr.io/rumia-channel/narou-rs:stable
```

- rootfs は read-only でも動作します (書き込み先は `/data` `/config` `/cache` `/tmp` の書き込み可能な Volume のみ)。`/tmp` はディスクベースの Volume を使い、256MiB 等の tmpfs は使わないでください (EPUB/ZIP、D1 移行、バックアップ等で溢れる可能性があります)。**Podman は `--read-only` 時に既定で `--read-only-tmpfs=true` として `/tmp` 等へ tmpfs を重ねる**ため、Podman では `--read-only-tmpfs=false` を明示して自動 tmpfs を止めます (Quadlet サンプルは `ReadOnlyTmpfs=false`)。systemd Quadlet の汎用サンプルは [deploy/examples/quadlet/README.md](../deploy/examples/quadlet/README.md) と [運用ガイド §5](native-server-operations.md#5-systemd-quadlet-rootless-podman) を参照してください。
- パスワードをファイルで渡す場合は `NAROU_WEB_PASSWORD_FILE=/run/secrets/narou-web-password` を指定し、そのファイルをコンテナ内 UID 10001 が読める権限で read-only マウントします (Podman secret / Docker secret も利用可)。`NAROU_WEB_USER` は既定で `admin` です。
- Cloudflare Tunnel + Access など認証済みリバースプロキシが前段にある場合のみ、`NAROU_ALLOW_NO_PASSWORD=1` で外部 bind の Basic 必須ガードを明示的に解除できます。Host 許可リストは緩みません (`server-add-accepted-hosts` / `server-reverse-proxy.enable` を設定)。
- S3 の環境変数は `S3_ENDPOINT` / `S3_REGION` / `S3_BUCKET` / `S3_PREFIX` / `S3_ACCESS_KEY_ID` / `S3_SECRET_ACCESS_KEY` で、資格情報は `S3_ACCESS_KEY_ID_FILE` / `S3_SECRET_ACCESS_KEY_FILE` でも指定できます。詳細と最小権限は [S3 バックエンド](native-s3-backend.md) / [`narou-rs.env.example`](../deploy/examples/quadlet/narou-rs.env.example) を参照してください。

### 3.3 rootless Podman のボリューム所有権

イメージ内の実行ユーザーは UID/GID 10001 です。rootless Podman ではコンテナ内 UID 10001 がホストの subuid/subgid へマップされるため、ホスト側で通常ユーザーが作ったディレクトリをそのままバインドすると、コンテナから書き込めないことがあります。

- **名前付きボリューム (推奨)**: `podman volume create` したボリュームはイメージのディレクトリ所有権を引き継ぐため、追加設定なしで `/data` `/config` `/cache` `/tmp` を利用できます。
- **バインドマウント**: `-v /srv/narou/data:/data:U,Z` のように `:U` を付けると、Podman がバインド元の所有権をコンテナ内 UID 10001 相当へ再帰的に変更します。SELinux 無効環境では `:Z` は不要です。手動で合わせる場合は `podman unshare chown -R 10001:10001 /srv/narou/data /srv/narou/config /srv/narou/cache /srv/narou/tmp` を実行します。
- Docker (rootful) ではバインド元を `chown -R 10001:10001` するか、名前付きボリューム (初回マウント時にイメージの所有権をコピー) を使ってください。
- NFS / 共有ストレージ上で UID 所有権を変更できない場合は、名前付きボリュームを使うか、`podman` の `--userns=keep-id` 等で UID マッピングを調整してください。

## 4. 永続化とボリューム

| パス | 環境変数 | 内容 | 消えてよいか |
|---|---|---|---|
| `/data` (HOME) | `HOME=/data` | ライブラリの親。`/data/library/.narou/` (SQLite DB `db.sqlite`、WAL/SHM、設定、キュー、ログイン鍵)、`小説データ/`、`webnovel/` など。`narou_rs_backup` の出力先にも使える | 不可 |
| `/config` | `NAROU_RS_CONFIG_DIR=/config` | グローバル設定 `global_setting.yaml` を直接置く | 不可 |
| `/cache` | `NAROU_RS_CACHE_DIR=/cache` | 話別変換キャッシュなど。server プロファイルの既定上限は 512 MiB (`NAROU_RS_CACHE_MAX_BYTES` で変更可) | 可 (再生成される) |
| `/tmp` | `TMPDIR=/tmp`、`NAROU_RS_TMP_DIR=/tmp` | 一時ファイル。**ディスクベースの Volume** をマウントする。256MiB 等の tmpfs は大容量 EPUB/ZIP、D1 移行、バックアップで不足し得る | 可 |

`VOLUME ["/data", "/config", "/cache", "/tmp"]` を宣言しています。名前付きボリュームで `--rm` しない限りデータは残ります。`podman run --rm` では匿名ボリュームが消えるため、永続データは必ず名前付きボリュームかバインドマウントに置いてください。

- **SQLite / S3 の役割分担**: メタデータ・設定・キュー・API トークン・ログイン情報・SQLite モードの本文は `/data/library/.narou` に残り、S3 有効時の本文・履歴・変換素材・挿絵は S3 に置かれます。S3 側の保護・リストアは [バックアップとリストア](backup-restore.md) と [S3 バックエンド](native-s3-backend.md) を参照してください。
- `.narou/login.key` と `NAROU_RS_LOGIN_KEY` は Cookie/資格情報の復号鍵です。バックアップには含まれますが、イメージや Git に焼き込まないでください。鍵を変更すると保存済み Cookie は復号できません。
- `NAROU_RS_CONFIG_DIR` を設定しない通常のローカル実行では `~/.narousetting/global_setting.yaml` を使いますが、コンテナ既定では `/config/global_setting.yaml` です。

### 4.1 バックアップ例 (コンテナ内ヘルパー)

```sh
podman exec narou-rs sh -c 'mkdir -p /data/backups && narou_rs_backup --root /data/library --output /data/backups'
# 出力例: /data/backups/narou-backup-YYYYMMDD-HHMMSS.zip
podman cp narou-rs:/data/backups/<file>.zip ./
```

`narou_rs_backup` は `.narou/` と `小説データ/` を含む整合スナップショット ZIP を作ります (S3 のオブジェクトは含みません)。SQLite の `db.sqlite` と WAL は実行中の書き込みと整合した形で取得されます。`.narou/ui_token` と `.narou/login.key` はライブラリバックアップから除外されます ([バックアップとリストア](backup-restore.md))。`--output` を省略すると実行ファイル隣 (`/opt/narou-rs/bin/backup`) へ書こうとして権限エラーになるため、必ず書き込み可能な `/data` 配下などを指定してください。

整合性確認と保守:

```sh
podman exec narou-rs narou_rs db verify
podman exec narou-rs narou_rs db vacuum
```

## 5. 環境変数

### 5.1 イメージに設定済みの既定値

| 変数 | 既定値 | 説明 |
|---|---|---|
| `NAROU_RS_PROFILE` | `server` | ヘッドレス server プロファイル |
| `NAROU_RS_BIND` | `0.0.0.0` | コンテナ内の待ち受けアドレス。Basic 認証なしの外部 bind は fail-closed |
| `NAROU_RS_PORT` | `8080` | HTTP ポート。`/ws` も同じポートで待ち受け |
| `NAROU_RS_LIBRARY` | `/data/library` | ライブラリルート。任意の cwd から有効 |
| `NAROU_RS_CONFIG_DIR` | `/config` | グローバル設定ディレクトリ |
| `NAROU_RS_CACHE_DIR` | `/cache` | キャッシュルート |
| `NAROU_RS_TMP_DIR` | `/tmp` | 一時ディレクトリ (起動時に `TMPDIR`/`TEMP`/`TMP` へ反映) |
| `TMPDIR` | `/tmp` | 一時ディレクトリ |
| `HOME` | `/data` | 実行ユーザーのホーム |
| `LANG` | `C.UTF-8` | UTF-8 ロケール |
| `NAROU_RS_DISABLE_SELF_UPDATE` | `1` | コンテナ内の自己更新を無効化 (`/version` の `container=true`) |

### 5.2 実行時に設定する主な変数

| 変数 | 説明 |
|---|---|
| `NAROU_WEB_USER` / `NAROU_WEB_PASSWORD` | Basic 認証。`0.0.0.0` bind では必須 (または `NAROU_ALLOW_NO_PASSWORD=1` を明示) |
| `NAROU_WEB_PASSWORD_FILE` | パスワードを 1 行ファイルから読む (コンテナ内 UID 10001 が読めること) |
| `NAROU_ALLOW_NO_PASSWORD` | `1` のときだけ外部 bind の Basic 必須ガードを解除。認証済みリバースプロキシ前段がある場合のみ |
| `S3_ENDPOINT` / `S3_REGION` / `S3_BUCKET` / `S3_PREFIX` / `S3_ACCESS_KEY_ID` / `S3_SECRET_ACCESS_KEY` | S3 互換ストレージ接続情報。server プロファイル既定の S3 バックエンドで必須 |
| `S3_ACCESS_KEY_ID_FILE` / `S3_SECRET_ACCESS_KEY_FILE` | S3 資格情報をファイルから読む (直接の環境変数が優先。読取失敗は fail-closed) |
| `NAROU_RS_CONTENT_BACKEND` | `sqlite` / `s3`。未設定の server プロファイルは `s3`。ローカル検証では `sqlite` |
| `NAROU_RS_ASSET_BACKEND` | `local` / `s3`。未設定の server プロファイルは `s3`。ローカル検証では `local` |
| `NAROU_RS_CACHE_MAX_BYTES` | 変換キャッシュ上限 (既定 `512MiB`) |
| `NAROU_RS_S3_TIMEOUT_SECONDS` / `NAROU_RS_S3_MAX_RETRIES` / `NAROU_RS_S3_MAX_CONNECTIONS` | S3 転送ポリシー (既定 60 / 3 / 4) |
| `NAROU_RS_DOWNLOAD_PARALLEL` / `NAROU_RS_CONVERT_PARALLEL` | 並列数 (server 既定 2 / 1) |
| `NAROU_RS_LOG_LEVEL` | `error` / `warn` / `info` / `debug` / `trace` / `off` (既定 `info`) |
| `NAROU_RS_LOGIN_KEY` | ログイン Cookie 暗号鍵 (base64)。未設定なら `.narou/login.key` を生成・使用 |
| `NAROU_RS_EPUB_ENGINE` | サーバー側 EPUB 変換エンジンの一時上書き (`auto` / `lite` / `external`)。GPL イメージは `lite` を組み込む。ブラウザ EPUB 変換の有無はイメージのビルド変種 (GPL / 標準) で決まる |
| `NAROU_RS_WS_PORT` | 併設 WebSocket リスナー。server は same-port (`/ws`)。`0` で強制無効 |
| `TZ` | 例: `Asia/Tokyo` (`tzdata` 入り) |

その他の互換/容量設定 (`NAROU_RS_KEEP_TXT`, `NAROU_RS_SECTION_CACHE`, `NAROU_RS_MIRROR_FILES`, `NAROU_RS_LEGACY_YAML` など) は [`narou-rs.env.example`](../deploy/examples/quadlet/narou-rs.env.example) と [運用ガイド §3](native-server-operations.md#3-環境変数) を参照してください。CORS (`external-api.allowed-origins`) は環境変数ではなく保存されるグローバル設定です。
コンテナ / サーバープロファイルでは、環境変数で指定した値が保存済み設定より優先されます (S3 の `s3.*` / `S3_*` も含む)。Web UI は実行構成から各設定の有効性を判定し、変更しても効かない項目を理由付きで無効表示し、`POST /api/global_setting` でも拒否します。設定は実行時の依存関係で系統に分かれており、代表的な環境変数が指定されると同じ系統の兄弟設定も巻き込んで無効化されます (例: `S3_ENDPOINT` 等があれば `s3.timeout-seconds` / `s3.max-retries` / `s3.max-connections` も固定、`NAROU_RS_CACHE_DIR` があれば `cache.max-bytes` / `tmp.dir` も固定、`NAROU_RS_PORT` があれば `server-profile` / `server-bind` / `server-ws-port` も固定)。さらにコンテナ / サーバー構成で使わないローカルコピー (`convert.copy-to` 等)・端末別変換 (`device` / `convert.multi-device` 等)・送信 / hotentry・外部差分ツール・ブラウザトークン、組み込み EPUB エンジン構成の外部 AozoraEpub3 設定、YAML 管理時の SQLite 専用設定、`download.parallel` に遮蔽された `update.max-parallel-domains`、S3 バックエンドや WASM エンジンが無い場合の `convert.browser-epub` なども無効になります。判定は `src/web/settings_restrictions.rs` の `SettingFamily` に集約しています。変更する場合は環境変数やバックエンド構成を更新し、必要に応じてコンテナを再作成してください。

### 5.3 fail-closed な起動

- **既定のまま資格情報なし** → 外部 bind (`0.0.0.0`) で Basic 認証がないため起動を拒否します。`NAROU_WEB_USER` + `NAROU_WEB_PASSWORD` (または `_FILE`)、もしくは明示的な `NAROU_ALLOW_NO_PASSWORD=1` が必要です。
- **S3 設定が欠けたまま** → server プロファイルは S3 バックエンドが既定なので fail-closed で終了します。`S3_ENDPOINT` / `S3_BUCKET` / `S3_REGION` / `S3_ACCESS_KEY_ID` / `S3_SECRET_ACCESS_KEY` を設定するか、ローカル検証では `NAROU_RS_CONTENT_BACKEND=sqlite` と `NAROU_RS_ASSET_BACKEND=local` を明示します。
- 認証情報や S3 キーを `--build-arg` や `ENV` に書かないでください。イメージの `Config.Env` に秘密情報が無いことは CI のスモークテストでも検査しています。
- ローカル検証で「Basic 認証なし・ループバックのみ」にしたい場合は `-e NAROU_RS_BIND=127.0.0.1` を指定します (コンテナ外からは直接アクセスできません)。

## 6. ヘルスチェックとシャットダウン

| エンドポイント | 用途 | 応答 |
|---|---|---|
| `GET /healthz` | liveness。DB/S3 に触れない軽量応答 | 200 `{"status":"ok","service":"narou_rs"}` |
| `GET /readyz` | readiness。起動完了と SQLite の構成エラーのみ確認 | 200 `{"status":"ready","service":"narou_rs","profile":"server"}` / 503 `{"status":"not_ready",...}` |
| `GET /version` | 版・プロファイル・ビルド情報 | 200 JSON (`name`, `version`, `version_string`, `profile`, `build_variant`, `release_build`, `local_build`, `container`, `os`, `arch`) |

- 3 つとも Basic 認証・UI トークンの対象外ですが、Host 許可リストとセキュリティヘッダは維持し、`Cache-Control: no-store` を返します。`localhost` / `127.0.0.1` は常に許可されます。監視はトンネル内の loopback または許可ホストから行ってください。
- イメージの `HEALTHCHECK` は `curl -fsS http://127.0.0.1:${NAROU_RS_PORT}/healthz` を 15 秒間隔・タイムアウト 5 秒・起動猶予 30 秒・リトライ 5 回で実行する設定です。`NAROU_RS_PORT` を変えた場合は自動で追従しますが、`NAROU_RS_BIND` を `127.0.0.1` / `0.0.0.0` 以外の特定アドレスにした場合は `--health-cmd` や Compose の `healthcheck` で上書きしてください。
- **HEALTHCHECK の対応範囲**: Docker / Docker 形式のイメージではイメージの healthcheck が利用されます。一方、**Podman の既定 OCI 形式 `podman build` は `HEALTHCHECK is not supported for OCI image format and will be ignored` と警告し、イメージに healthcheck を保存しません** (rootless Podman 6.2.1 で確認)。Podman で確認する場合はまずイメージに healthcheck が含まれるか (`podman image inspect`) を確認してください。含まれない場合に `podman inspect --format '{{.State.Health.Status}}'` は期待した状態を返しません。
- 状態確認: Docker では `docker inspect --format '{{.State.Health.Status}}' narou-rs`、healthcheck を含むイメージなら Podman でも `podman inspect --format '{{.State.Health.Status}}' narou-rs` が使えます。イメージの healthcheck はランタイムのコンテナ状態表示用で、systemd のプロセス監視とは別です。Quadlet サンプルは同じ healthcheck を重複定義しません。`Restart=on-failure` はプロセス終了を監視しますが、HTTP の健康状態で自動再起動はしません。Podman/Quadlet で監視したい場合は、Podman healthcheck の有無に依存せず、監視基盤またはタイマーから `/readyz` を低頻度で確認してください (S3 へはアクセスしません)。
- **SIGTERM / Graceful Shutdown**: `CMD ["narou_rs", "web", "--no-browser"]` の exec 形式なので `narou_rs` が PID 1 として SIGTERM を直接受け取ります。新規受付を止め、実行中のジョブを終了・保存し、HTTP の graceful shutdown を行って終了します (終了コード 0)。直接停止は `docker stop -t 60` / `podman stop -t 60` を初期値とします。Quadlet では `[Container] StopTimeout=60` (Podman がコンテナの終了を待つ時間) と `[Service] TimeoutStopSec=90` (systemd がユニット停止処理全体を待つ時間) を初期値とし、`TimeoutStopSec` は `StopTimeout` より長く取って Podman の停止処理が systemd に途中で強制終了されないようにします (サンプルでは 30 秒の余裕)。長時間処理に合わせて `StopTimeout` を増やす場合は `TimeoutStopSec` も連動して調整してください。Podman の `StopTimeout` を省略した場合の既定は 10 秒で、超えると SIGKILL されます。SIGKILL 後も次回起動時に running ジョブが同じ job ID で再キューされます (server プロファイル)。
- ログは stdout/stderr へ出ます (`podman logs` / `docker logs` / journald)。`NAROU_RS_LOG_LEVEL` で量を調整できます。

## 7. GPL 版と通常版 (非 GPL) の境界

| | GPL 版 (既定) | 通常版 (`VARIANT=standard`) |
|---|---|---|
| Cargo feature | `lite` (AozoraEpub3_Lite 組み込み) | なし (BSD-2-Clause) |
| ライセンスラベル | `GPL-3.0-only` | `BSD-2-Clause` |
| 組み込み EPUB 変換 | あり (外部 AozoraEpub3 不要) | なし (外部 AozoraEpub3 が必要) |
| ブラウザ EPUB 変換 (WASM) | `/assets/epub-wasm/*` を埋め込み・配信 | 埋め込まない (`engine_unavailable` / 404) |
| 転送用 WASM | 埋め込み・配信 (`/assets/transfer/*`) | 埋め込み・配信 (`/assets/transfer/*`)。GPL クレートは含まない |
| 同梱ライセンス表示 | `/opt/narou-rs/docs/Third-Party-License.md` (GPL 版) | 同じパスに非 GPL 版を配置 |
| ライセンス文書 | `Third-Party-License.md`、`LICENSE` | `Third-Party-License-non-GPL.md` を `Third-Party-License.md` として配置 |

- GPL 版バイナリは AozoraEpub3_Lite (GPL-3.0-only) をリンクするため、配布物全体が GPL-3.0-only として扱われます。ブラウザへ配信される `epub_wasm_bg.wasm` / `epub_wasm.js` とライセンス・ソース案内 (`/assets/epub-wasm/LICENSE.md`, `/assets/epub-wasm/SOURCE.txt`) は埋め込みから配信されます。
- 通常版は GPL クレートを依存グラフに含めず、ブラウザ EPUB 変換エンジンを埋め込みません。ビルド時に `VARIANT` と `FEATURES` の不整合 (`VARIANT=standard` で `lite` を有効化、`VARIANT=gpl` で `lite` を含めない等) は失敗します。
- 通常版で外部 AozoraEpub3 を使う場合は、別途 Java / AozoraEpub3 を用意して設定する必要があります。このイメージには含みません。
- CI の配布イメージは GPL 版のみです。通常版が必要な場合は §2.4 の手順で自前ビルドし、`LICENSES=BSD-2-Clause` を指定してください。

## 8. 更新とバックアップ

- **更新**: コンテナ内の自己更新は無効です (`NAROU_RS_DISABLE_SELF_UPDATE=1` のまま)。イメージを pull してコンテナを作り直します (`podman pull` → `podman rm -f narou-rs` → 同じボリュームで `podman run`)。`/data` `/config` `/cache` `/tmp` の名前付き Volume はイメージに含まれないため引き継がれます。ホストの `podman-auto-update.timer` を使う自動更新は任意で、サンプルでは既定無効です (`AutoUpdate=registry` はコメント付き)。`podman auto-update --dry-run` / `podman auto-update` で確認・実行し、stable 追従かバージョンタグ/digest 固定かを選びます。詳細は [Quadlet サンプル README](../deploy/examples/quadlet/README.md) を参照してください。
- **ロールバック**: 以前のイメージタグまたは digest を指定して再作成します。DB マイグレーションを伴う更新の前には必ずバックアップを取得してください。イメージを旧版へ戻しても、新しい版が変更した SQLite DB は自動的には戻りません。DB の復旧は [バックアップとリストア](backup-restore.md) の手順で別に行います。
- **バックアップ**: §4.1 の `narou_rs_backup` に加え、`/config` (`global_setting.yaml`) と S3 側のオブジェクトを保護します。手順は [バックアップとリストア](backup-restore.md) を参照してください。
- **キャッシュ**: `/cache` は失っても再生成されますが、削除中の読み取りが競合しないようコンテナ停止中に消すのが安全です。

## 9. トラブルシューティング

| 症状 | 原因と対処 |
|---|---|
| 起動直後に終了する (exit 1) | `podman logs narou-rs` を確認。Basic 認証なしの外部 bind (`NAROU_WEB_USER` / `NAROU_WEB_PASSWORD` を設定)、S3 接続情報の欠落 (`S3_*` を設定するかローカル検証では `NAROU_RS_CONTENT_BACKEND=sqlite` + `NAROU_RS_ASSET_BACKEND=local`)、`NAROU_RS_PROFILE` の不正値、`/data` の権限不足が代表例 |
| `/healthz` は 200 だが `/readyz` が 503 `storage_unavailable` | SQLite を開けていない。`/data/library/.narou/db.sqlite` と WAL の権限・空き容量・破損を確認。まずバックアップを取り、`narou_rs db verify` を実行 |
| コンテナは動くが `localhost:8080` に接続できない | `-p 127.0.0.1:8080:8080` の付け忘れ、ホスト側ポート衝突、または `NAROU_RS_BIND` をコンテナ内で別アドレスに変更していないか確認 |
| HEALTHCHECK が unhealthy / 状態が取得できない | `NAROU_RS_PORT` 変更時に `NAROU_RS_PORT` 環境変数をコンテナへ渡しているか確認 (HEALTHCHECK はこれを参照)。`NAROU_RS_BIND` を特定アドレスにした場合は healthcheck を上書き。起動直後は `start-period=30s` の猶予あり。Podman の OCI 形式ビルドではイメージに healthcheck が保存されないため、その場合はイメージを Docker 形式でビルドするか外部から `/readyz` を監視する |
| rootless Podman で書き込み権限エラー | §3.3 を参照。名前付きボリュームか `:U` 付きバインドマウントを使う。`podman logs` に `Permission denied` が出る場合は `/data` `/config` `/cache` の所有権を確認 |
| SELinux 環境で permission denied | バインドマウントに `:Z` (専用) または `:z` (共有) を付ける |
| ブラウザで 401 になる (`/healthz` は 200) | Basic 認証の user/password 不一致。`NAROU_WEB_USER` (既定 `admin`) と `NAROU_WEB_PASSWORD` / `NAROU_WEB_PASSWORD_FILE` を確認。Access 前段の場合は Host 許可リストも確認 |
| ブラウザ EPUB 変換が `engine_unavailable` | 通常版 (`VARIANT=standard`) でビルドしたイメージか確認。GPL 版の既定イメージでは `/assets/epub-wasm/manifest.json` が 200 で返る |
| ビルドが遅い / メモリ不足 | Rust リリースビルド (`lto=true`) + WASM ビルドのため初回は時間とメモリを使う。arm64 を QEMU でクロスビルドせず、ネイティブの arm64 環境か CI のネイティブランナーを使う |

## 10. 検証範囲と制約

- `Containerfile` は Dockerfile 構文 / BuildKit 対応で、rootless Podman と Docker を想定しています。CI (`.github/workflows/container.yml`) は両アーキテクチャをネイティブランナーでビルドし、イメージ内でヘルスチェック・非 root・シークレット不在・初回ブートストラップ・埋め込み WASM 配信・SIGTERM 再起動・fail-closed を検証します。
- このイメージには実 S3 サービスでの結合テスト用の資格情報を含みません。S3 接続の検証は別途、実際のバケットまたはローカル S3 互換 fixture で行ってください。
- `narou_rs_login` のブラウザ自動操作 (Chromium の DevTools) は、ブラウザの入っていないこのイメージ内では実行できません。Cookie 文字列の貼り付け/取り込みや、ブラウザのある端末で作ったエクスポートの `narou login import`、Web UI のログイン設定タブを利用してください。
- イメージはマルチアーキテクチャ (linux/amd64, linux/arm64) のみを対象とし、Windows コンテナや 32bit ARM は対象外です。

### 10.1 検証状況 (2026-12-25)

- **静的検証**: `node scripts/validate-deploy-examples.mjs` が汎用サンプル 8 ファイルと旧パス不在を確認。`.github/workflows/container.yml` は actionlint v1.7.10 と YAML パースに成功。
- **Quadlet 生成**: rootless Podman 6.2.1 の `quadlet -dryrun -user` で、サンプルの 4 Volume と `narou-rs.container` からユニット生成を確認。生成ユニットには `Volume=` 4 本、`--read-only`、`--read-only-tmpfs=false`、`--stop-timeout 60`、`[Service] TimeoutStopSec=90`、`127.0.0.1:8080:8080` が含まれた。任意の `AutoUpdate=registry` / `PidsLimit=256` / `MemoryHigh` / `MemoryMax` / `CPUQuota` を有効にした場合も生成成功 (`AutoUpdate` は `io.containers.autoupdate=registry` ラベル、`PidsLimit` は `--pids-limit 256`)。
- **rootless Podman 実起動 (フルイメージ)**: WSL 上の rootless Podman 6.2.1 + systemd user で、現在の `Containerfile` から linux/amd64 イメージを `podman build` し、サンプルの 4 `.volume` と `.container` を `~/.config/containers/systemd/` に配置して `systemctl --user start narou-rs` を実行した。名前付き Volume は空の新規状態から開始し、初回起動で `/data/library/.narou/`・`db.sqlite`・`storage-backend=sqlite`・`小説データ/`・`webnovel/` が自動作成されること、`/healthz`・`/readyz`・`/version` が 200 を返すことを確認。`User=10001:10001`、`ReadonlyRootfs=true`、rootfs への書き込み拒否、`/data`・`/config`・`/cache`・`/tmp` が ext4 のディスク Volume であること、4 Volume への書き込みと `systemctl --user stop`→再起動後の永続化、Basic 認証の 401/200、UI ブートストラップトークンが journald に出ないことを確認した。`ReadOnlyTmpfs=false` を付けない初回試験では Podman 既定の自動 tmpfs が `/tmp` を覆ったため、サンプルに `ReadOnlyTmpfs=false` を追加して再確認した。別途、同じ read-only 条件で Podman secret を `/run/secrets/` にマウントして `*_FILE` として読めること、および GHCR の直前ビルドイメージ (`sha256:e4d636f4c654803cd5cc160a2d795881337ebc63c8649de8fb695c0a821226ca`) と既存 SQLite Volume でも同じ起動・停止・永続化を確認した。
- **初回起動 (Windows バイナリ)**: この検証環境 (Windows) で現在のコードからビルドしたネイティブバイナリでも、空ディレクトリ + `NAROU_RS_PROFILE=server` の初回起動で対話プロンプトなしに初期化し `/readyz` 200 に到達すること、UI トークンをログへ出さないことを確認した。
- **HEALTHCHECK の注意**: Podman の OCI 形式ビルドは `HEALTHCHECK` を保存せず警告して無視することを実ビルドで確認した (`Containerfile` の HEALTHCHECK は Docker 形式向け。§6 参照)。Quadlet サンプルは healthcheck を重複定義しない。
- **テスト**: `cargo clippy --workspace --all-targets --all-features -- -D warnings` 成功 (検証環境の Rust 1.100)。`server_profile` 9 件、`d1_to_sqlite_migration` 5 件、`native_browser_epub_plan` 4 件、`s3_server_backend` 8 件、`native::s3::tests` 11 件 (S3 資格情報 `*_FILE` の優先順位・空/欠損/過大ファイルの fail-closed を含む)、CLI 単体テスト 17 件、バイナリ単体テスト 145 件が成功。ライブラリ全体の並列実行では 1950 件中 1947 件成功・2 ignored・1 件 (`unpublished_creation_releases_its_generation_across_native_storage_modes`) がテスト間の環境変数競合で失敗し、単独実行では成功した。
- **未検証・範囲外**: 実 S3/Wasabi・実 D1・実 VPS・Cloudflare Tunnel/Access 実接続はこのリポジトリの検証範囲外。GitHub Actions 上のワークフロー実行結果と GHCR への画像配布は CI で確認する。
