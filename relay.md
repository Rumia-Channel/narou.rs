# VPS リレー設定手順（narou-relay-vps）

> **SORAHOST / Cloud Run (GCP) へのリレー配備は非推奨 (2026-10-21) で、Node 版リレーは削除しました。**
> リレーは Rust 版 `narou_relay` をこの VPS 手順または自宅回線（[docs/home-relay.md](docs/home-relay.md)）で運用してください。

Cloudflare の保護下にあるサイト（ハーメルン等）を Cloudflare Workers から取得するための、VPS 上の取得リレー設定手順です。リレー本体はワークスペース crate `relay/` のバイナリ `narou_relay`（Rust 実装）です。現在の構成と設定値は以下のとおりです。

以下の `<relay-root>` は配置先、`<relay-user>` は実行ユーザー、`<relay-home>` はそのホーム、`<systemd-unit-dir>` は unit の保存先、`<cloudflared-bin>` は cloudflared の実行ファイル、`relay.example.com` は公開ドメインの例示を表します。山括弧およびドメイン例示の項目は実環境に合わせて置換してください。現行サービスの配置先は `systemctl show narou-relay.service -p ExecStart -p WorkingDirectory` で確認し、端末固有の絶対パスや一時配置パスを文書へ転記しないでください。

| 項目 | 値 |
| --- | --- |
| 公開 URL | `https://relay.example.com`（実運用ドメインは Cloudflare / `config.yml` / GitHub Environment `Cloudflare` を参照） |
| Cloudflare Tunnel | `narou-relay-vps`（ID `ec95cf93-f801-49a2-9a2a-019385e1d0ea`） |
| リレー本体 | `<relay-root>/bin/narou_relay`（commit `d157b80` の Linux x86_64 musl 静的バイナリ、`NAROU_RELAY_FETCH=wget,curl`） |
| 待受 | `127.0.0.1:3000` |
| Worker 側 | GitHub Environment `Cloudflare` の Secret `RELAY_DOMAIN=relay.example.com`（`NAROU_RELAY_KEY` は VPS の `.env` と一致） |

2026-11-10 に、実機で残っていた Node/npm 版を停止し、旧サービス定義を自動起動されない私有バックアップへ退避しました。残存 Node プロセス・PM2・cron・別のユーザーサービスがないことを確認し、`narou-relay.service` は Rust のみを起動する定義へ置換しています。認証鍵・許可ホスト・トンネルは維持しています。

設定は **`<relay-root>/runtime/.env`** で管理します。旧定義は起動経路から外した保全用バックアップとして扱い、復元・再起動しないでください。公開経路で認証拒否、従来 JSON と `NRS1` バイナリ応答、ハーメルン HTTP 200 と Cookie の引き継ぎを確認しています。

```text
Worker ──HTTPS──> relay.example.com (Cloudflare) ──tunnel──> cloudflared ──> 127.0.0.1:3000 (narou_relay) ──wget──> 対象サイト
```

## 0. 今の状態の確認

```sh
# VPS 内
curl -sS http://127.0.0.1:3000/health        # 応答が無ければリレー未起動
# => {"ok":true,"fetch":"wget,curl"}
# 外部（自宅 PC など）
curl -sS https://relay.example.com/health    # 502 は「リレー未起動」か「DNS 未ルーティング」
```

502 のままだと Worker からは使えません。以下を順に実施してください。

## 1. 依存パッケージ

リレーのビルドに Rust ツールチェーン、実行に **システムの curl または wget（両方可）** と CA 証明書を使います。**Node.js は不要**です（Node 版リレーは 2026-10 に削除しました）。

```sh
sudo apt-get update
sudo apt-get install -y git wget curl ca-certificates build-essential

# Rust ツールチェーン (rustup)。ログインシェルに反映する
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
. "$HOME/.cargo/env"
rustup default stable
cargo --version
wget --version
curl --version
command -v cloudflared
```

- ビルドだけなら Rust ツールチェーンで足りますが、リンカが必要なため `build-essential` を入れます。
- 実行時に curl / wget の両方が使えない場合は、リレーは起動時に fail fast で終了します（同梱 curl はありません）。
- `cloudflared` が未導入の場合は公式ドキュメント（https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/downloads/）からインストールしてください。

## 2. リポジトリ

Rust リレーの crate（`relay/Cargo.toml`）が入ったブランチを使ってください（通常は `main`、未統合の検証時は `develop`）。

```sh
cd ~/narou.rs 2>/dev/null || git clone https://github.com/Rumia-Channel/narou.rs.git ~/narou.rs
cd ~/narou.rs
git fetch origin
git pull

# relay/Cargo.toml が無い場合は develop へ切り替える
if [ ! -f relay/Cargo.toml ]; then
  git checkout develop 2>/dev/null || git checkout -b develop origin/develop
  git pull
fi
test -f relay/Cargo.toml && echo "Rust relay crate: OK"
git log --oneline -3
```

## 3. リレーの設定（.env）

`narou_relay` は `NAROU_RELAY_ENV_FILE` → 起動時の `WorkingDirectory`（CWD）の `./.env` → バイナリのディレクトリの `.env` → `$HOME/.env` の順で、最初に見つかった 1 つを読み込みます（既に設定済みの環境変数が優先されます）。

常設運用（§7.1 の systemd unit は `WorkingDirectory=<relay-root>/runtime`）では **`<relay-root>/runtime/.env` を正本**とします。リポジトリ作業ツリー側の `~/narou.rs/scripts/relay/.env` に置くと systemd 起動時に読み込まれないため、最初から `<relay-root>/runtime/.env` に作成してください。

```sh
mkdir -p "<relay-root>/runtime"
cd "<relay-root>/runtime"
install -m 600 /dev/null .env
${EDITOR:-vi} .env   # 下記の内容を記入する (鍵をコマンドラインや履歴に残さない)
```

`<relay-root>/runtime/.env` の内容:

```ini
NAROU_RELAY_KEY=ここにキー
NAROU_RELAY_ALLOWED_HOSTS=syosetu.org,www.syosetu.org,h.syosetu.org
PORT=3000
NAROU_RELAY_HOST=127.0.0.1
NAROU_RELAY_FETCH=wget,curl
```

- `NAROU_RELAY_KEY` は **GitHub の `NAROU_RELAY_KEY` と同じ値**にしてください（GitHub の Secret 値は読み出せないため、手元に無ければ作り直してください）。
- キーを作り直す場合の手順は次のとおりです。

```sh
# 新しい鍵を作る (表示された値はエディタで .env の NAROU_RELAY_KEY に記入する)
openssl rand -base64 32
# 自宅 PC（gh 認証済み）。鍵を引数に載せず、プロンプト/標準入力で設定する
gh secret set NAROU_RELAY_KEY --env Cloudflare
# その後 Worker を再配備（§8）
```

- `NAROU_RELAY_FETCH` は取得クライアントの順序です。既定は `curl,wget` ですが、この VPS では Cloudflare の challenge を避けるため `wget` を先頭にした `wget,curl` を指定します。
  - 値は `curl` / `wget` のカンマ区切りのみです。未知の名前は起動エラーになります。
  - `wget` が無い場合は起動時に取得順から自動で外れます（`/health` の `fetch` と起動ログで確認できます）。
- 許可ホストを増やすときは `NAROU_RELAY_ALLOWED_HOSTS` にカンマ区切りで追加します（例: `www.pixiv.net`）。`*` や URL は指定できません。
- `.env` の値がログへ出ることはありません。
- もし一時的な検証で `~/narou.rs/scripts/relay/.env` を使う場合は、`NAROU_RELAY_ENV_FILE` で明示指定するか、常設化（§7.1）の前に `<relay-root>/runtime/.env` へ移動して `chmod 600` を設定してください。

## 4. ビルドしてローカル確認

```sh
cd ~/narou.rs
cargo build --release -p narou_relay
# => target/release/narou_relay

# 正本と同じ <relay-root>/runtime/.env を読むようにして確認する
cd "<relay-root>/runtime"
~/narou.rs/target/release/narou_relay
# => narou relay listening on 127.0.0.1:3000 (fetch: wget:path, curl:path)
```

`(fetch: ...)` の値は解決済みの取得順と、`NAROU_RELAY_CURL` / `NAROU_RELAY_WGET` の指定元（`env` = 環境変数、`path` = PATH から発見）です。

別ターミナルから確認します。

```sh
curl -sS http://127.0.0.1:3000/health
# => {"ok":true,"fetch":"wget,curl"}
```

`fetch` が `curl,wget` になる場合は `NAROU_RELAY_FETCH` の設定漏れです。`curl` だけになる場合は wget が未導入か実行できません（`sudo apt-get install -y wget`）。

起動ログが `narou relay startup failed: ...` で終了する場合は §11 を参照してください。

## 5. DNS をトンネルへ向ける

```sh
cloudflared tunnel route dns --overwrite-dns narou-relay-vps relay.example.com
```

## 6. 外部から確認

```sh
curl -sS https://relay.example.com/health
# => {"ok":true,"fetch":"wget,curl"}
```

- 502 のまま: リレー（`narou_relay`）が止まっている / cloudflared が止まっている / `route dns` 未実施のいずれかです。
- 403 の JSON `{"error":"forbidden"}` が見える場合はリレーに届いています（キー不一致は Worker 側で発生しています）。
- `/health` は認証不要、`/proxy` は `X-Proxy-Token` が必須です。
- 認証一致の確認には `python3 scripts/relay/verify_auth.py` を使用します（`NAROU_RELAY_ENDPOINT=https://relay.example.com`、鍵は `read -rsp` で渡してください。fail closed・リダイレクト非追跡です。詳細は [docs/vps-relay.md](docs/vps-relay.md) を参照してください）。

## 7. 常駐化（systemd）

### 7.1 リレー

```sh
sudo tee "<systemd-unit-dir>/narou-relay.service" >/dev/null <<'EOF'
[Unit]
Description=narou relay
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=<relay-user>
WorkingDirectory=<relay-root>/runtime
ExecStart=<relay-root>/bin/narou_relay
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
EOF
sudo systemctl daemon-reload
sudo systemctl enable --now narou-relay
curl -sS http://127.0.0.1:3000/health
journalctl -u narou-relay -n 20 --no-pager
```

- `WorkingDirectory` の `.env`（`<relay-root>/runtime/.env`）が読み込まれます。現行配置の認証鍵・許可ホストはそのまま維持します。
- VPS 内でビルドするか、別のビルド環境で作った Linux バイナリを配置してください（§10）。実行時に Rust ツールチェーンは不要です。
- 手動で起動した `narou_relay` は `Ctrl+C` で停止してから実行してください。

### 7.2 cloudflared（名前付きトンネル）

`~/.cloudflared/config.yml`:

```yaml
tunnel: narou-relay-vps
credentials-file: <relay-home>/.cloudflared/<tunnel-id>.json
ingress:
  - hostname: relay.example.com
    service: http://127.0.0.1:3000
  - service: http_status:404
```

systemd ユニット（`<systemd-unit-dir>/narou-tunnel.service`）:

```ini
[Unit]
Description=narou relay tunnel
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=<relay-user>
Environment=HOME=<relay-home>
ExecStart=<cloudflared-bin> --no-autoupdate --config <relay-home>/.cloudflared/config.yml tunnel run narou-relay-vps
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
```

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now narou-tunnel
sudo systemctl status narou-tunnel --no-pager
```

- 手動で試すだけなら `cloudflared tunnel run --url http://127.0.0.1:3000 narou-relay-vps` でも動作します（上記の service と同時には起動しないでください）。
- パッケージ版 cloudflared を使う場合は `sudo cloudflared service install` でも常駐化できます。

## 8. Worker 側（GitHub）

```sh
# リレードメイン（実運用のドメインを指定）
gh secret set RELAY_DOMAIN --env Cloudflare --body relay.example.com
# キーを変更した場合のみ（--body を使わず、プロンプト/標準入力で設定する）
gh secret set NAROU_RELAY_KEY --env Cloudflare

# develop Worker の再配備
gh workflow run platform.yml --ref develop -f target=develop
```

- `RELAY_DOMAIN` があると `NAROU_RELAY_ENDPOINT=https://relay.example.com` が自動で使われます（`NAROU_RELAY_ENDPOINT` より優先されます）。
- production Worker の自動配備は `main` への push が起点です（リリースタグの push は検証のみを実行します）。手動配備は `target=production` を指定してください。

## 9. 動作確認（Worker）

- Web UI でハーメルンの作品を取得・更新します。
- リレーのログ: `journalctl -u narou-relay -f`
  - `narou relay wget: ...` / `narou relay curl: ...` が出る場合は取得失敗です（理由は `tls-verification` / `not-installed` / `failed` など）。
  - `narou relay upstream status 403` は上流サイトの拒否です（リレー自身の認証拒否とは別です）。
  - `narou relay proxy: authentication failed (X-Proxy-Token mismatch)` はキー不一致です。
  - 何も出ず 403 の場合は上流サイトが拒否しています。
- Worker 側ログ:
  - `relay transport returned 403, keeping fetch 403` → 上流サイトの拒否です。
  - `relay transport failed ... relay request rejected (relay HTTP 403): forbidden` → キー不一致です。
  - `malformed relay response` / 接続失敗 → Worker からリレーに届いていません（この場合は Cloudflare フロントの名前付きトンネルではなく Tailscale Funnel / ngrok を検討してください）。

## 10. 更新

VPS 内の Rust 環境でも更新用バイナリをビルドできます。ただしメモリの小さい VPS では稼働中サービスとの競合を避け、別の Linux / WSL 等でのビルドを推奨します。実行にツールチェーンは不要で、検証済みバイナリをそのまま利用できます。以下は別環境からも持ち込める静的バイナリの作成例です。

```sh
# ビルド環境（対象コミットを取得済みのリポジトリ）
rustup target add x86_64-unknown-linux-musl
RUSTFLAGS='-C linker=rust-lld -C linker-flavor=ld.lld' \
  cargo build --locked --release --target x86_64-unknown-linux-musl -p narou_relay --bin narou_relay
sha256sum target/x86_64-unknown-linux-musl/release/narou_relay
```

生成物を VPS へ転送し、SHA-256 の一致と別の loopback ポートでの認証・JSON・`NRS1` 応答を確認してから、現行 unit の `ExecStart` が指すバイナリを置換して `sudo systemctl restart narou-relay` を実行します。設定の認証鍵と許可ホストは変更しません。ビルド・検証に失敗した場合は配備しないでください。

Rust 版の停止が必要な場合は `sudo systemctl disable --now narou-relay.service` を使用します。障害時も旧 Node/npm 版へは戻さないでください。

## 11. トラブルシューティング

| 現象 | 確認 |
| --- | --- |
| 外部 `/health` が 502 | `curl http://127.0.0.1:3000/health`、`systemctl status narou-relay`、`systemctl status narou-tunnel`、`cloudflared tunnel info narou-relay-vps` を確認してください |
| `/health` の `fetch` が `curl,wget` | `.env` の `NAROU_RELAY_FETCH=wget,curl` が未設定（既定順で動作中）です |
| `/health` の `fetch` が `curl` だけ | `wget --version` を確認し、`sudo apt-get install -y wget` を実行してください |
| 起動ログの `(fetch: ...)` に wget が無い | wget が PATH に無いか実行不可です。`NAROU_RELAY_WGET` でパスを明示することもできます |
| 起動直後に終了する | `journalctl -u narou-relay -n 50 --no-pager` の `narou relay startup failed: ...` を確認してください。`NAROU_RELAY_KEY` 未設定、`NAROU_RELAY_FETCH` の不正名、CA バンドル、curl/wget が両方使えない、のいずれかです |
| 403 `{"error":"forbidden"}` | VPS のキーと GitHub の `NAROU_RELAY_KEY` が不一致です |
| TLS エラー | `ca-certificates` と VPS の時刻（`timedatectl`）を確認してください |
| 上流が 403 challenge | その出口 IP が Cloudflare に拒否されています。wget でも通らない場合は別回線（自宅）が必要です |
| 起動時に `CA バンドルを検証できません` | `NAROU_RELAY_CACERT` のバンドルが古い（2026-10-20 の eMudhra 中間 CA 侵害で失効したルートを含む）状態です。`ca-certificates` を更新して再起動してください（下の「CA バンドルの侵害対応」を参照してください） |
| VPS の wget は直接 200 なのにリレー経由だけ 403 challenge | リレー呼び出し JSON のヘッダー名が小文字化されていないか確認してください。HTTP/1.1 の wget は渡された綴りをそのまま送るため、`Sec-Fetch-*` 等が小文字だと Cloudflare がブラウザ相当と見なしません。2026-10-21 に `platform::relay` を修正済みです。Worker を更新して再配備してください（リレー側の変更は不要です） |
| TLS 証明書の不一致 | `relay.example.com` は `*.example.com` の範囲内ですが、それより深い名前（例: `relay.narou.example.com`）は証明書がないため TLS が失敗します |

### CA バンドルの侵害対応（2026-10、eMudhra 中間 CA）

2026-10-20 に eMudhra の 8 つの中間 CA の秘密鍵が復元可能だったとして失効しました。侵害された中間 CA は `AAA Certificate Services`（Sectigo）と `emSign ECC Root CA - G3` などへ連鎖するため、失効情報を扱わないクライアントは任意ホストへの証明書偽造（MITM）を受け入れてしまいます。

このリポジトリの対応は次のとおりです。

- Rust リレーは TLS 検証を curl / wget に委ね、`NAROU_RELAY_CACERT` を指定した場合はそのバンドルが検証の根拠になります。`relay/src/ca.rs` の SHA-256 指紋デナイリストで既知の侵害ルートを検出し、起動時に fail closed で停止します。`NAROU_RELAY_CACERT` は curl の `--cacert` / wget の `--ca-certificate` に渡り、クライアント既定の CA ストアを置き換えます（指定しない場合は各クライアントの既定を使用します）。
- 起動時に `NAROU_RELAY_CACERT` のバンドルを検証します。古いバンドルのままでは起動しません。
- Rust 依存の `rustls-webpki` は修正版 0.103.16（失効した中間 CA の SPKI を拒否）へ、`rustls` は 0.23.46 へ更新しました（現構成の Native TLS は native-tls / OS ストアなので未使用ですが監査対象です。`webpki-roots` / `webpki-root-certs` は依存に含まれていません）。

VPS の手順は次のとおりです。

```sh
# 1) OS の CA を更新（例: Ubuntu 20260816ubuntu0.24.04.1 / Debian 20260816+nmu1 以降）
sudo apt-get update && sudo apt-get install --only-upgrade ca-certificates
# 2) システムバンドルに侵害ルートが残っていないことを確認（0 なら OK）
grep -c -E 'AAA Certificate Services|emSign ECC Root CA - G3' /etc/ssl/certs/ca-certificates.crt || true
# 3) リレーを更新し、システムバンドルを明示して再起動
cd ~/narou.rs && git pull && cargo build --release -p narou_relay
# §10 に従って <relay-root>/bin/narou_relay を更新し、正本の .env へ追記する
printf '\nNAROU_RELAY_CACERT=/etc/ssl/certs/ca-certificates.crt\n' >> "<relay-root>/runtime/.env"
sudo systemctl restart narou-relay
```

`NAROU_RELAY_CACERT` を設定すると curl / wget の両方がそのバンドルで検証します。侵害ルートが残っていれば `narou relay startup failed: CA バンドルを検証できません: ...` で停止します。未設定の場合は起動時に「侵害されたルート CA の検査は行いません」という警告が出ます（既定ストアの安全性は OS / クライアントの更新状況に依存するためです）。

- Native アプリの TLS は OS の証明書ストア（Windows Schannel / Linux OpenSSL / macOS）を使うため、OS の更新（Windows Update、`ca-certificates` パッケージ等）が必要です。

## 12. 運用上の注意点

- 3000 番ポートを直接インターネットへ公開しないでください（外部公開は Cloudflare Tunnel 経由のみとします）。
- `.env` のパーミッションは 600（所有者のみ読み書き可能）に設定し、認証キーをログ、チャット、Git コミット等へ露出させないでください。
- 不要になった旧サブドメイン（例: `relay.narou.example.com`）の DNS レコードは削除して問題ありません。
- VPS の共有 IPv4 NAT 出口が Cloudflare に拒否される場合、wget を用いても 403 となる場合があります。その際は自宅回線を利用したリレー（[docs/home-relay.md](docs/home-relay.md)）の利用をご検討ください。
- 旧 Cloud Run / SORAHOST 向けの配備スクリプト（`bootstrap.mjs` / `deploy-sorahost.mjs` / `relay.js` / `worker/`）および `docs/cloud-run-relay.md` / `docs/sorahost-relay.md` は廃止・削除済みです。Node.js のインストールも不要です。
- 関連資料: [docs/vps-relay.md](docs/vps-relay.md)（一般的な VPS 手順）、[docs/home-relay.md](docs/home-relay.md)（自宅回線リレー手順）
