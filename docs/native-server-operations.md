# Native Server 運用ガイド (セルフホスト / Rootless Podman / systemd Quadlet)

日付: 2026-12-25
対象: narou.rs Native Server プロファイルを Linux サーバーやコンテナ上で常駐させる運用
関連: [設計と互換性](native-server-vps.md) / [S3 バックエンド](native-s3-backend.md) / [バックアップとリストア](backup-restore.md) / [コンテナ](container.md) / [GHCR](ghcr.md) / [Quadlet サンプル](../deploy/examples/quadlet/README.md)

## 0. リポジトリの責務

このリポジトリが管理するのは、アプリケーション本体、`Containerfile` と OCI イメージ、
GitHub Actions / GHCR 配布、環境変数の仕様、汎用的なコンテナ起動方法、汎用的な
Quadlet サンプル、アプリケーション固有の運用ドキュメントです。

特定のサーバー事業者、VPS のサイズ、本番ネットワーク、本番 Volume、Cloudflare
Tunnel の本番設定、OS 設定、自動更新ポリシー、バックアップスケジュール、監視、
障害復旧、他アプリケーションとの統合構成は **このリポジトリに含めません**。
利用者または別のインフラ管理リポジトリで管理してください。このリポジトリの
サンプルはコピーして使うための参考構成であり、本番固有の値を前提にしません。

## 1. 全体構成

```text
ブラウザ / API クライアント (任意のリバースプロキシ / Cloudflare Tunnel 経由も可)
        │ HTTPS (前段で TLS 終端する場合は任意)
        ▼
narou_rs web (NAROU_RS_PROFILE=server, SQLite + S3 またはローカル保存)
        ├─ .narou/db.sqlite (SQLite WAL, /data/library)
        ├─ 本文・履歴・変換素材・挿絵 → S3 (設定時) / ローカル (/data)
        └─ 外部サイトへ直接 HTTP 取得 (NativeHttpClient: curl / reqwest / wget)
```

- 外部サイト取得のためのリレーは **任意** です。Native は外部サイトへ直接
  アクセスできます。IP や回線の都合で必要なサイトだけ、既存の
  `download.relay-sites` でリレーを使えます。
- コンテナのメモリ・CPU・同時実行数・キャッシュ上限は、ホストの余力に合わせた
  任意のチューニングです。サンプルには特定サイズ向けの上限を固定していません。
  [推奨リソースと任意のチューニング](resource-guide.md) を参照してください。
- 認証情報は環境変数または権限を絞ったファイルで渡し、リポジトリ・イメージ・
  ログ・バックアップに含めないでください。

## 2. 実行プロファイル

`NAROU_RS_PROFILE` (またはローカル設定 `server-profile`) で切り替えます。

| 値 | 動作 |
|---|---|
| `local` (既定) | 従来のローカル利用。YAML / SQLite、ローカル保存、ブラウザ自動オープン。既存挙動を維持。 |
| `server` | ヘッドレス。初回起動で空ライブラリを自動作成して SQLite を使用。S3 コンテンツ/挿絵バックエンドが既定。ブラウザは自動オープンしない。 |

`server` で S3 を明示的に使わない構成 (自己完結したローカル保存) は
`NAROU_RS_CONTENT_BACKEND=sqlite` と `NAROU_RS_ASSET_BACKEND=local` を設定します。
S3 接続情報が欠けたまま S3 バックエンドを選ぶと起動に失敗します (fail-closed)。

Server プロファイルは `NAROU_RS_LIBRARY` があれば任意の cwd からそのライブラリを
開きます。初回起動時は `.narou/`、`webnovel/`、`小説データ/` を作成し、SQLite
マーカーを書き込んでから起動します。既存ライブラリのデータを自動で書き換えたり
削除したりしません。

## 3. 環境変数

汎用サンプルは [`deploy/examples/quadlet/narou-rs.env.example`](../deploy/examples/quadlet/narou-rs.env.example)
です。コピー先の例は `~/.config/narou-rs/narou-rs.env` (権限 0600) です。
S3 バックエンド・SQLite バックエンド・`*_FILE`・Basic 認証・Cloudflare Access
背後での設定・CORS の例を 1 ファイルにまとめています。

| 変数 | 既定 | 説明 |
|---|---|---|
| `NAROU_RS_PROFILE` | `local` | `local` / `server`。 |
| `NAROU_RS_LIBRARY` | カレントディレクトリから探索 | ライブラリルート。コンテナでは `/data/library`。 |
| `NAROU_RS_CONFIG_DIR` | `~/.narousetting` (または `.narousetting`) | `global_setting.yaml` を置くディレクトリ。コンテナでは `/config`。 |
| `NAROU_RS_BIND` | `127.0.0.1` | 待ち受けアドレス。コンテナ内は `0.0.0.0` (ホスト公開は Quadlet で loopback に限定)。 |
| `NAROU_RS_PORT` | `server-port` または空きポート | HTTP ポート。コンテナは `8080`。 |
| `NAROU_RS_WS_PORT` | server は same-port (`/ws`) | 併設 WebSocket リスナー。`0` で無効。 |
| `NAROU_RS_TMP_DIR` | システム既定 | 一時ファイル保存先。起動時に `TMPDIR/TEMP/TMP` へ反映。コンテナは `/tmp`。 |
| `NAROU_RS_CACHE_DIR` | ライブラリ内 | キャッシュルート。コンテナは `/cache`。 |
| `NAROU_RS_CACHE_MAX_BYTES` | server: 512 MiB | 話別変換キャッシュの上限。超過時は古いファイルから削除。 |
| `NAROU_RS_S3_TIMEOUT_SECONDS` | `60` | S3 リクエストのタイムアウト。 |
| `NAROU_RS_S3_MAX_RETRIES` | `3` | 一時失敗の再試行上限。 |
| `NAROU_RS_S3_MAX_CONNECTIONS` | `4` | S3 同時接続上限。 |
| `NAROU_RS_DOWNLOAD_PARALLEL` | server: `2` | 取得・更新のドメイン並列上限。 |
| `NAROU_RS_CONVERT_PARALLEL` | `1` | 変換並列の上限。 |
| `NAROU_RS_LOG_LEVEL` | `info` | `error/warn/info/debug/trace/off`。 |
| `S3_ENDPOINT` / `S3_REGION` / `S3_BUCKET` / `S3_PREFIX` | — | S3 互換ストレージの接続先。値は利用者の環境・バケットに合わせる。 |
| `S3_ACCESS_KEY_ID` / `S3_SECRET_ACCESS_KEY` | — | S3 資格情報。直接指定する場合はイメージやリポジトリへ書かない。 |
| `S3_ACCESS_KEY_ID_FILE` / `S3_SECRET_ACCESS_KEY_FILE` | — | S3 資格情報を 1 ファイル (最大 16 KiB、前後空白除去) から読む。直接の環境変数が設定されていればそちらが優先。読めない・空・過大なファイルは fail-closed。 |
| `NAROU_WEB_USER` / `NAROU_WEB_PASSWORD` | — | Basic 認証。設定ファイルへ書き込まずに有効化 (プロセス環境のみ)。 |
| `NAROU_WEB_PASSWORD_FILE` | — | パスワードを 1 行ファイルから読む (前後改行・空白は除去)。コンテナ内 UID 10001 が読めること。 |
| `NAROU_ALLOW_NO_PASSWORD` | — | `1` のときだけ外部 bind の Basic 必須ガードを明示的に解除。認証済みリバースプロキシ / Access が前段にあり、それ以外から到達できない場合のみ。既定では設定しない。 |
| `NAROU_RS_LOGIN_KEY` | — | ログイン Cookie 暗号鍵 (base64)。未設定なら永続 Volume 内の `.narou/login.key` を生成・再利用。 |

同じ意味の設定は `local_setting.yaml` にもあります
(`server-profile`, `s3.content-backend`, `s3.timeout-seconds`, `s3.max-retries`,
`s3.max-connections`, `cache.dir`, `cache.max-bytes`, `tmp.dir`,
`download.parallel`, `convert.parallel`, `logging.level`)。コンテナ / サーバープロファイルでは
環境変数が保存済み設定より優先され、Web UI では環境変数で固定された設定や実行構成上使えない設定が
無効表示になります。ローカル実行 (local profile) の S3 資格情報の解決順は
「local_setting → 直接の環境変数 → `*_FILE`」、コンテナ / サーバープロファイルでは
「直接の環境変数 → `*_FILE` → local_setting」です。その他の秘密情報も
`*_FILE` が使えるものはファイル指定を推奨し、ファイルをイメージやリポジトリへ
含めないでください。

**CORS**: `/api/read/v1` の CORS は環境変数ではなく、保存されるグローバル設定
`external-api.allowed-origins` です。完全一致の Origin をカンマ区切りで指定し、
ワイルドカードは使えません。例:

```sh
narou_rs setting external-api.allowed-origins=https://app.example.com
```

または `/config/global_setting.yaml` に同じキーを記述します。許可しない Origin は
403 になります。`/api/v1` / `/api/v2` の Bearer 認証は別の仕組みです
([外部 API](external-api.md) を参照)。

## 4. 認証・リバースプロキシ・Cloudflare Access

- 外部 bind (`0.0.0.0` / `::`) では Basic 認証の資格情報が無いと起動を拒否します。
  従来の `server-basic-auth.require-for-external-bind=false` または
  `NAROU_ALLOW_NO_PASSWORD=1` は明示的な opt-out であり、Cloudflare Access 等の
  認証済み前段がある場合だけ使います。既定状態で無認証公開にはなりません。
- `server-reverse-proxy.enable=true` は Host 許可リストを緩めません。
  `narou_rs setting server-add-accepted-hosts=<公開ホスト名>` と
  `narou_rs setting server-reverse-proxy.enable=true` を明示します。許可リストに
  載らない Host のリクエストは 400 になります。
- Cloudflare Access のヘッダ (`CF-Access-*`) だけを根拠に認証を省略しません。
  Access は前段の認証として使い、narou.rs 側の Basic 認証は可能な限り維持します。
  Service Token や Access ポリシーは Cloudflare 側で管理し、本リポジトリの CI は
  自動変更しません。
- CORS は完全一致のみ許可します。ワイルドカードや認証情報付きの任意 Origin 許可は
  行いません。
- `/healthz` `/readyz` `/version` は監視用に Basic 認証を免除しますが、Host 許可
  リストとセキュリティヘッダは維持し、データや秘密情報を返しません。公開 Access
  アプリのポリシーで監視経路を保護するか、トンネル/ホスト内の loopback から監視
  してください。

### 4.1 Cloudflare Tunnel (cloudflared) の任意例

サンプルは [`deploy/examples/cloudflared/config.example.yml`](../deploy/examples/cloudflared/config.example.yml)
にあります。ホスト上で cloudflared を動かす場合:

```yaml
tunnel: <TUNNEL_UUID>
credentials-file: /etc/cloudflared/<TUNNEL_UUID>.json
ingress:
  - hostname: <your-public-host>
    service: http://127.0.0.1:8080
  - service: http_status:404
```

**cloudflared が別コンテナの場合**: cloudflared コンテナ内の `127.0.0.1` は
cloudflared 自身を指し、narou.rs には届きません。cloudflared と narou.rs を同じ
Podman ネットワークに参加させ、narou.rs のコンテナ名 (サンプルでは `narou-rs`) で
`service: http://narou-rs:8080` を指定します。ネットワーク名は環境ごとに決め、
サンプルへ固定しません。

Cloudflare Access の Application を公開ホストに設定し、許可ユーザー/Service Token
を絞ります。Access を前段に置くだけでは narou.rs のアプリ認証は無効になりません。
Access の検証後にアプリ認証を省略する場合だけ `NAROU_ALLOW_NO_PASSWORD=1` を
明示し、Host 許可リストも設定します。

## 5. systemd Quadlet (Rootless Podman)

汎用サンプルは [`deploy/examples/quadlet/`](../deploy/examples/quadlet/README.md)
にあります。本番用の Quadlet ではなく、自己ホスト利用者がコピーして編集するための
参考構成です。

| ファイル | 用途 |
|---|---|
| `narou-rs.container` | コンテナ定義。`PublishPort=127.0.0.1:8080:8080`、`ReadOnly=true`、名前付き Volume。 |
| `narou-rs-data.volume` | `/data` 永続 Volume (ライブラリ、SQLite、`.narou`)。 |
| `narou-rs-config.volume` | `/config` 永続 Volume (`global_setting.yaml`)。 |
| `narou-rs-cache.volume` | `/cache` Volume (再生成可能なキャッシュ)。 |
| `narou-rs-tmp.volume` | `/tmp` のディスクベース Volume (一時ファイル)。 |
| `narou-rs.env.example` | 環境変数サンプル。 |

```sh
mkdir -p ~/.config/containers/systemd ~/.config/narou-rs
cp deploy/examples/quadlet/narou-rs.container deploy/examples/quadlet/narou-rs-*.volume \
   ~/.config/containers/systemd/
cp deploy/examples/quadlet/narou-rs.env.example ~/.config/narou-rs/narou-rs.env
chmod 600 ~/.config/narou-rs/narou-rs.env
# ~/.config/narou-rs/narou-rs.env を編集して認証情報・ストレージを設定
systemctl --user daemon-reload
systemctl --user start narou-rs
systemctl --user status narou-rs
journalctl --user -u narou-rs -f
```

サンプルは **リソース上限を設定しません**。また `AutoUpdate=registry` は
コメントアウトされた任意設定です。設定例と注意点は
[リソースガイド](resource-guide.md) と [README](../deploy/examples/quadlet/README.md)
を参照してください。

## 6. 永続データ・キャッシュ・一時ファイル

| パス | 種類 | 内容 | 消えてよいか |
|---|---|---|---|
| `/data` | 永続ディスク Volume | ライブラリ (`.narou/` の SQLite DB・WAL/SHM・設定・キュー・ログイン鍵、`小説データ/`、`webnovel/`) | 不可 |
| `/config` | 永続ディスク Volume | `global_setting.yaml` (`NAROU_RS_CONFIG_DIR=/config`) | 不可 |
| `/cache` | ディスク Volume | 話別変換キャッシュなど。上限超過時は古いものから削除 | 可 (再生成) |
| `/tmp` | **ディスクベース** Volume | 一時ファイル (EPUB/ZIP、D1 移行、バックアップ、展開作業など) | 可 |

- **一時領域に 256MiB の tmpfs を使わないでください。** EPUB 生成、ZIP 生成、
  D1 移行、ライブラリの一時展開、バックアップ等は 256MiB を超えることがあります。
  サンプルは `Tmpfs=` を無効にし、`narou-rs-tmp.volume` を `/tmp` にマウントします。
  `ReadOnly=true` の rootfs でも、書き込み可能な Volume を `/tmp`・`/data`・
  `/config`・`/cache` にマウントするため動作します。
- **Podman の自動 tmpfs に注意**: Podman は `--read-only` 時に既定で
  `--read-only-tmpfs=true` とし、`/tmp` 等へ書き込み可能な tmpfs を重ねます。
  Quadlet サンプルは `ReadOnlyTmpfs=false` を明示して自動 tmpfs を止め、
  `narou-rs-tmp.volume` が実際に `/tmp` の実体になるようにしています。手動の
  `podman run` では `--read-only --read-only-tmpfs=false` を使ってください。
- コンテナ内 UID/GID は **10001** です。Podman の名前付き Volume は初回作成時に
  イメージ内ディレクトリの所有者を引き継ぎます。バインドマウントを使う場合は
  `podman unshare chown -R 10001:10001 <dir>` または `:U` を使います
  (SELinux 有効環境では `:Z` も検討)。
- `NAROU_RS_TMP_DIR=/tmp` と `TMPDIR=/tmp` はコンテナイメージの既定です。
  実行時に変更する場合は一時ファイルの実体もそのマウント先へ置くようにします。
- アプリケーションは既存のユーザーデータ・孤児オブジェクト・マイグレーション前の
  データを自動削除しません。`/tmp` の異常終了後の残骸は再起動で自動的に既存
  ライブラリを消すことはなく、`/cache` と `/tmp` は明示的にコンテナ停止中に
  整理できます。バックアップ/リストアは [backup-restore.md](backup-restore.md)。

## 7. ポートとネットワーク

コンテナ内部は `NAROU_RS_BIND=0.0.0.0`、`NAROU_RS_PORT=8080`、ホスト公開は
サンプルで `PublishPort=127.0.0.1:8080:8080` です。ホストのループバックだけに
公開し、利用者が明示的に変更しない限り全インターフェースへ公開しません。

| 利用方法 | 接続先 | 注意 |
|---|---|---|
| ホストから直接 | `http://127.0.0.1:8080/` | Basic 認証を設定。ホスト外からは届かない。 |
| ホスト上のリバースプロキシ | プロキシ → `http://127.0.0.1:8080` | TLS 終端・認証をプロキシで行い、narou.rs の Host 許可リストと reverse proxy 設定を明示する。 |
| Cloudflare Tunnel (cloudflared がホスト上) | cloudflared → `http://127.0.0.1:8080` | Access の Application/ポリシーを設定。 |
| Cloudflare Tunnel (cloudflared が別コンテナ) | cloudflared → `http://narou-rs:8080` (同じ Podman ネットワーク) | cloudflared 内の `127.0.0.1` は自分自身を指すため使えない。両コンテナを同じネットワークへ。 |
| 同一 Podman Network 内の別コンテナ | `http://narou-rs:8080` | コンテナ名で接続。ネットワーク名は環境ごとに決め、サンプルに固定しない。 |

特定の本番ネットワーク名や他アプリケーションへの依存はサンプルに含めません。
ホスト公開ポートを全インターフェースへ広げる場合は、必ず TLS 終端と認証を前段に
置いてください。Dantalian 等のクライアント連携は任意の外部クライアントであり、
同一ホストへの同居を要件にしません ([Dantalian API 契約](dantalian-api-contract.md))。

## 8. ヘルスチェック・ログ・停止

| エンドポイント | 用途 | 応答 |
|---|---|---|
| `GET /healthz` | liveness。DB/S3 に触れない軽量応答。 | 200 `{"status":"ok","service":"narou_rs"}` |
| `GET /readyz` | readiness。起動完了と直近の SQLite 構成失敗だけを確認。S3 へはアクセスしない。 | 200 `{"status":"ready",...}` / 503 `{"status":"not_ready","reason":"storage_unavailable"\|"shutting_down"}` |
| `GET /version` | 版・profile・ビルド種別。秘密情報なし。 | 200 JSON (`name`, `version`, `version_string`, `profile`, `build_variant`, ...) |

- 3 つとも `Cache-Control: no-store`。S3 障害を `/readyz` の毎回の S3 問い合わせで
  検知せず、実際の S3 操作時の構造化エラー・ログで検知します (S3 障害で既存 DB や
  ローカル制御は壊しません)。
- **HEALTHCHECK の責務**: `Containerfile` の `HEALTHCHECK` は OCI ランタイムの
  コンテナ状態確認用に `curl` で `/healthz` を叩きます。ただし **Podman の
  OCI 形式ビルドは `HEALTHCHECK` を保存せず警告して無視**します (rootless
  Podman 6.2.1 で確認)。Docker 形式のイメージや Docker ランタイムでは利用
  できますが、Podman + Quadlet では healthcheck 設定の有無に依存しません。
  Quadlet サンプルは同じチェックを重複定義しません。systemd の
  `Restart=on-failure` はプロセスの終了を監視するもので、HTTP の健康状態による
  自動再起動は行いません。必要なら監視基盤から `/readyz` を低頻度で確認してください
  (S3 への問い合わせは発生しません)。
- **SIGTERM / Graceful Shutdown**: `Containerfile` は `STOPSIGNAL SIGTERM`、
  実行形式 CMD で `narou_rs` が PID 1 として動作します。SIGTERM を受けると新規
  受付を止め、実行中の子ジョブを終了・キュー保存し、HTTP の graceful shutdown を
  行って終了します。サンプルは `[Container]` に `StopTimeout=60` (Podman が
  コンテナの終了を待つ時間。未指定時の既定は 10 秒)、`[Service]` に
  `Restart=on-failure`、`RestartSec=5`、`TimeoutStopSec=90` を設定しています。
  `TimeoutStopSec` は systemd がユニット停止処理全体を待つ時間なので、
  Podman の停止処理が途中で強制終了されないよう **`StopTimeout` より十分長く**
  取ります (サンプルでは 30 秒の差)。実際の長時間処理や残存接続に合わせて
  `StopTimeout` を増やす場合は `TimeoutStopSec` も連動して調整してください。
- SIGKILL 後の次回起動では、server プロファイルが永続化された running ジョブを
  同じ job ID のまま再キューします。
- ログは stdout / stderr (journald / `podman logs`)。`NAROU_RS_LOG_LEVEL` で量を
  調整します。`logging=true` の従来ファイルログはライブラリの `log/` に残ります。
  署名付き URL、Cookie、Bearer トークン、S3 資格情報は出力しません。

## 9. 起動と初回確認

```sh
# 手元のバイナリで直接起動する例 (値は利用者の環境に置き換える)
NAROU_RS_PROFILE=server NAROU_RS_LIBRARY=/var/lib/narou/library \
NAROU_RS_BIND=127.0.0.1 NAROU_RS_PORT=8080 \
S3_ENDPOINT=https://s3.example.com S3_REGION=us-east-1 \
S3_BUCKET=your-bucket S3_PREFIX=narou/library \
S3_ACCESS_KEY_ID_FILE=/run/secrets/s3-access-key-id \
S3_SECRET_ACCESS_KEY_FILE=/run/secrets/s3-secret-access-key \
NAROU_WEB_USER=admin NAROU_WEB_PASSWORD_FILE=/run/secrets/narou-web-password \
./target/release/narou_rs web --no-browser
```

- 初回は空ライブラリが作られ、`webnovel/*.yaml` がコピーされます。
- `/readyz` が 200、`/version` の `profile` が `server` であれば起動完了です。
- Web UI へは Basic 認証 (設定時) でアクセスします。
- 既存ライブラリを server で開くときは、先にバックアップと
  [D1 移行手順](d1-to-sqlite-migration.md) / SQLite 設定を確認します。

## 10. 更新・自動更新・メンテナンス

- コンテナ内の自己更新は無効です (`NAROU_RS_DISABLE_SELF_UPDATE=1`、`/version` の
  `container` が true)。更新は新しいイメージを pull してコンテナを作り直します。
  GPL/標準のライセンス境界を守り、配布イメージの変種を確認してください
  ([container.md](container.md) / [ghcr.md](ghcr.md))。
- **AutoUpdate はサンプルで既定無効** です。`narou-rs.container` の
  `# AutoUpdate=registry` を外し、ホストの `podman-auto-update.timer` (rootless なら
  user timer) を有効にすると Podman Auto Update を使えます。stable タグを追従する
  運用、`vX.Y.Z` タグや digest で固定する運用のどちらも選べます。確認:
  `podman auto-update --dry-run`、手動実行: `podman auto-update`。
- **DB マイグレーションを伴う更新**は事前にバックアップを取り、リリースノートを
  確認してください。コンテナイメージを以前のタグ/digest に戻しても、新しい
  バージョンが変更した SQLite DB は自動的には戻りません。DB の復旧は
  [backup-restore.md](backup-restore.md) の手順でイメージのロールバックとは別に
  行います。
- SQLite 整合性: `narou_rs db verify`、退避・回収: `narou_rs db vacuum`。
- S3 障害時は読み取り/書き込みが fail-closed になり、既存 S3 オブジェクトを
  自動削除・上書きしません。復旧後は同じキー/prefix を設定して再試行します。
- 障害調査: `journalctl --user -u narou-rs`、`/healthz`/`/readyz`/`/version`、
  `narou_rs db verify`、`narou_rs illust s3-verify` (挿絵) を確認します。
