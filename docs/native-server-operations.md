# Native Server 運用ガイド (VPS / Rootless Podman / systemd Quadlet)

日付: 2026-12-25  
対象: Native Server プロファイルで narou.rs を Linux VPS 上に常駐させる運用  
関連: [設計と互換性](native-server-vps.md) / [S3 バックエンド](native-s3-backend.md) / [バックアップ](backup-restore.md) / [コンテナ](container.md) / [GHCR](ghcr.md)

## 1. 全体構成

```text
Browser / Dantalian
        │ HTTPS
        ▼
Cloudflare Access + cloudflared (別コンテナ / ホスト)
        │ http://127.0.0.1:8080
        ▼
narou_rs web (NAROU_RS_PROFILE=server, SQLite + S3)
        ├─ .narou/db.sqlite (WAL, /data/library)
        ├─ 本文・履歴・変換素材・挿絵 → S3 (Wasabi 等)
        └─ 直接 HTTP 取得 (NativeHttpClient: curl / reqwest / wget)
```

- **取得リレーは任意**。Native は外部サイトへ直接アクセスできる。VPS の IP が
  拒否されるサイトだけ、既存の `download.relay-sites` でリレーを使う。
- 同一 VPS 上の Dantalian / Dantalian Audio Processor / cloudflared と共存するため、
  コンテナのメモリ・CPU・同時実行数・キャッシュ上限を設定する
  ([推奨リソース](resource-guide.md))。
- 本番の認証情報は環境変数またはファイルで渡し、リポジトリ・イメージ・ログ・
  バックアップに含めない。

## 2. 実行プロファイル

`NAROU_RS_PROFILE` (またはローカル設定 `server-profile`) で切り替える。

| 値 | 動作 |
|---|---|
| `local` (既定) | 従来のローカル利用。YAML / SQLite、ローカル保存、ブラウザ自動オープン。既存挙動を維持。 |
| `server` | ヘッドレス。初回起動で空ライブラリを自動作成して SQLite を使用。S3 コンテンツ/挿絵バックエンドが既定。ブラウザは自動オープンしない。 |

`server` で S3 を明示的に使わない構成 (検証用) は
`NAROU_RS_CONTENT_BACKEND=sqlite` と `NAROU_RS_ASSET_BACKEND=local` を設定する。
S3 接続情報が欠けたまま S3 バックエンドを選ぶと起動に失敗する (fail-closed)。

Server プロファイルは `NAROU_RS_LIBRARY` があれば任意の cwd からそのライブラリを
開く。初回起動時は `.narou/`、`webnovel/`、`小説データ/` を作成し、SQLite
マーカーを書き込んでから起動する。既存ライブラリのデータを自動で書き換えたり
削除したりしない。

## 3. 環境変数

ひな形はリポジトリルートの [`.env.example`](../.env.example)。

| 変数 | 既定 | 説明 |
|---|---|---|
| `NAROU_RS_PROFILE` | `local` | `local` / `server`。 |
| `NAROU_RS_LIBRARY` | カレントディレクトリから探索 | ライブラリルート。コンテナでは `/data/library`。 |
| `NAROU_RS_CONFIG_DIR` | `~/.narousetting` (または `.narousetting`) | `global_setting.yaml` を置くディレクトリ。コンテナでは `/config`。 |
| `NAROU_RS_BIND` | `127.0.0.1` | 待ち受けアドレス。コンテナは `0.0.0.0`。 |
| `NAROU_RS_PORT` | `server-port` または空きポート | HTTP ポート。コンテナは `8080`。 |
| `NAROU_RS_WS_PORT` | server は same-port (`/ws`) | 併設 WebSocket リスナー。`0` で無効。 |
| `NAROU_RS_TMP_DIR` | システム既定 | 一時ファイル。起動時に `TMPDIR/TEMP/TMP` へ反映。コンテナは `/tmp`。 |
| `NAROU_RS_CACHE_DIR` | ライブラリ内 | キャッシュルート。コンテナは `/cache`。 |
| `NAROU_RS_CACHE_MAX_BYTES` | server: 512 MiB | 話別変換キャッシュの上限。超過時は古いファイルから削除。 |
| `NAROU_RS_S3_TIMEOUT_SECONDS` | `60` | S3 リクエストのタイムアウト。 |
| `NAROU_RS_S3_MAX_RETRIES` | `3` | 一時失敗の再試行上限。 |
| `NAROU_RS_S3_MAX_CONNECTIONS` | `4` | S3 同時接続上限。 |
| `NAROU_RS_DOWNLOAD_PARALLEL` | server: `2` | 取得・更新のドメイン並列上限。 |
| `NAROU_RS_CONVERT_PARALLEL` | `1` | 変換並列の上限。 |
| `NAROU_RS_LOG_LEVEL` | `info` | `error/warn/info/debug/trace/off`。 |
| `NAROU_WEB_USER` / `NAROU_WEB_PASSWORD` | — | Basic 認証。設定ファイルへ書き込まずに有効化 (プロセス環境のみ)。 |
| `NAROU_WEB_PASSWORD_FILE` | — | パスワードを 1 行ファイルから読む (末尾改行は除去)。 |
| `NAROU_ALLOW_NO_PASSWORD` | — | `1` のときだけ外部 bind の Basic 必須ガードを明示的に解除 (Access 等の認証前段がある場合のみ)。 |

同じ意味の設定は `local_setting.yaml` にもある
(`server-profile`, `s3.content-backend`, `s3.timeout-seconds`, `s3.max-retries`,
`s3.max-connections`, `cache.dir`, `cache.max-bytes`, `tmp.dir`,
`download.parallel`, `convert.parallel`, `logging.level`)。秘密情報は環境変数
または権限を絞ったファイルで渡すことを推奨する。`/api/version/current.json` や
`/version` に秘密情報は含まれない。

## 4. 認証・リバースプロキシ・Cloudflare Access

- 外部 bind (`0.0.0.0` / `::`) では Basic 認証の資格情報が無いと起動を拒否する。
  従来の `server-basic-auth.require-for-external-bind=false` または
  `NAROU_ALLOW_NO_PASSWORD=1` は明示的な opt-out であり、Cloudflare Access 等の
  認証済み前段がある場合だけ使う。
- `server-reverse-proxy.enable=true` は Host 許可リストを緩めない。
  `narou_rs setting server-add-accepted-hosts=narou.example.com` と
  `narou_rs setting server-reverse-proxy.enable=true` を明示する。Public host を
  Host に載せないリクエストは 400 になる。
- Cloudflare Access のヘッダ (`CF-Access-*`) だけを根拠に認証を省略しない。
  `external-api.allowed-origins` は完全一致のみ、ワイルドカード不可。
- `/healthz` `/readyz` `/version` は監視用に Basic 認証を免除するが、Host 許可
  リストとセキュリティヘッダは維持し、データを返さない。公開 Access アプリの
  ポリシーで監視経路を含めるか、トンネル内の loopback から監視する。

### 4.1 Cloudflare Tunnel (cloudflared) 例

`/etc/cloudflared/config.yml`:

```yaml
tunnel: <TUNNEL_UUID>
credentials-file: /etc/cloudflared/<TUNNEL_UUID>.json
ingress:
  - hostname: narou.example.com
    service: http://127.0.0.1:8080
  - service: http_status:404
```

cloudflared は別プロセス/コンテナで運用し、narou.rs は `127.0.0.1:8080` のみに
公開する (Quadlet の例では `PublishPort=127.0.0.1:8080:8080`)。Access の
Application を `narou.example.com` に設定し、許可ユーザー/Service Token を絞る。
Access を前段に置くだけでは narou.rs のアプリ認証は無効にならない。必要なら
Access の検証後に `NAROU_ALLOW_NO_PASSWORD=1` を明示する。

## 5. systemd Quadlet (Rootless Podman)

1. データ用ディレクトリを作る (例: `/srv/narou/{data,config,cache}`)。Podman を
   実行するユーザーが読み書きできる所有者にする。
2. `~/.config/containers/systemd/narou-rs.container`:

```ini
[Unit]
Description=narou.rs Native Server
Wants=network-online.target
After=network-online.target

[Container]
Image=ghcr.io/rumia-channel/narou-rs:stable
ContainerName=narou-rs
PublishPort=127.0.0.1:8080:8080
Volume=/srv/narou/data:/data:Z
Volume=/srv/narou/config:/config:Z
Volume=/srv/narou/cache:/cache:Z
EnvironmentFile=/srv/narou/narou.env
ReadOnly=true
Tmpfs=/tmp:rw,size=256m,mode=1777

[Service]
Restart=on-failure
TimeoutStopSec=45

[Install]
WantedBy=default.target
```

`/srv/narou/narou.env` (権限 0600) には `.env.example` の値を入れる。イメージの
`HEALTHCHECK` が `/healthz` を叩くため、Quadlet 側の healthcheck は必須では
ない。起動・状態確認:

```sh
systemctl --user daemon-reload
systemctl --user start narou-rs
systemctl --user status narou-rs
journalctl --user -u narou-rs -f
curl -fsS http://127.0.0.1:8080/healthz
curl -fsS http://127.0.0.1:8080/readyz
curl -fsS http://127.0.0.1:8080/version
```

Quadlet は rootless でも systemd の `TimeoutStopSec` 内で SIGTERM を送る。
narou.rs は SIGTERM で新規受付を止め、子ジョブを終了させ、キューを保存し、
pid ファイルを削除して終了する。強制終了 (`SIGKILL`) 後の起動では、永続化された
running ジョブが server プロファイルで同じ job ID のまま再キューされる。

## 6. ヘルスチェックとログ

| エンドポイント | 用途 | 応答 |
|---|---|---|
| `GET /healthz` | liveness。DB/S3 に触れない。 | 200 `{"status":"ok","service":"narou_rs"}` |
| `GET /readyz` | readiness。起動完了と直近の SQLite 構成失敗だけを見る。S3 へはアクセスしない。 | 200 `{"status":"ready",...}` / 503 `{"status":"not_ready","reason":"storage_unavailable"\|"shutting_down"}` |
| `GET /version` | 版・profile・ビルド種別。 | 200 JSON (`name`, `version`, `version_string`, `profile`, `build_variant`, ...) |

すべて `Cache-Control: no-store`。起動時に SQLite を開けない構成は `/readyz` が
503 を返す。S3 の障害は `/readyz` の毎回の S3 問い合わせではなく、実際の S3
操作時の構造化エラー・ログで検知する (S3 障害で既存 DB やローカル制御は壊さない)。

ログは stdout / stderr を基本とし、`NAROU_RS_LOG_LEVEL` で量を制御する。
`logging=true` の従来ファイルログはローカルライブラリの `log/` に残るが、
コンテナでは journald (stdout/stderr) を主に使う。署名付き URL、Cookie、Bearer
トークン、S3 資格情報は出力しない。

## 7. 起動と初回確認

```sh
# 手元のバイナリ (GPL 版: browser EPUB エンジン込み)
NAROU_RS_PROFILE=server NAROU_RS_LIBRARY=/srv/narou/data/library \
NAROU_RS_BIND=127.0.0.1 NAROU_RS_PORT=8080 \
S3_ENDPOINT=https://s3.ap-northeast-1.wasabisys.com \
S3_REGION=ap-northeast-1 S3_BUCKET=mybucket S3_PREFIX=narou/library \
S3_ACCESS_KEY_ID=... S3_SECRET_ACCESS_KEY=... \
NAROU_WEB_USER=admin NAROU_WEB_PASSWORD='...' \
./target/release/narou_rs web --no-browser
```

- 初回は空ライブラリが作られ、`webnovel/*.yaml` がコピーされる。
- `/readyz` が 200、`/version` の `profile` が `server` であれば起動完了。
- Web UI へは Basic 認証 (設定時) でアクセスする。
- 既存ライブラリを server で開くときは、先にバックアップと
  [D1 移行手順](d1-to-sqlite-migration.md) / SQLite 設定を確認する。

## 8. 更新とメンテナンス

- コンテナはイメージ更新後に再作成する。自己更新はコンテナ内で無効になる
  (`/version` の `container` が true)。GPL/標準のライセンス境界を守り、
  配布イメージの変種を確認する ([container.md](container.md))。
- SQLite 整合性: `narou_rs db verify`、退避・回収: `narou_rs db vacuum`。
- バックアップ・復元: [backup-restore.md](backup-restore.md)。
- S3 障害時は読み取り/書き込みが fail-closed になり、既存 S3 オブジェクトを
  自動削除・上書きしない。復旧後は同じキー/prefix を設定して再試行する。
- 障害調査: `journalctl --user -u narou-rs`、`/healthz`/`/readyz`/`/version`、
  `narou_rs db verify`、`narou_rs illust s3-verify` (挿絵) を確認する。
