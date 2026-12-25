# Quadlet サンプル (rootless Podman)

このディレクトリは **汎用的な自己ホスト向けの参考構成** です。特定の VPS、
プロバイダ、ドメイン、バケット、本番ネットワーク、監視基盤には依存しません。
本番環境の Quadlet・リソース制限・ネットワーク・Volume・Cloudflare Tunnel・
監視・バックアップスケジュールなどは、利用者または別のインフラ管理リポジトリで
管理してください。

## ファイル

| ファイル | 用途 |
|---|---|
| `narou-rs.container` | Native Server コンテナのサンプル Quadlet |
| `narou-rs-data.volume` | `/data` 用の永続ディスク Volume (ライブラリ、SQLite、ログイン鍵) |
| `narou-rs-config.volume` | `/config` 用の永続ディスク Volume (グローバル設定) |
| `narou-rs-cache.volume` | `/cache` 用のディスク Volume (再生成可能なキャッシュ) |
| `narou-rs-tmp.volume` | `/tmp` 用のディスク Volume (一時ファイル。tmpfs にしない) |
| `narou-rs.env.example` | 環境変数サンプル。S3 / SQLite、Basic 認証、`*_FILE`、CORS の例を含む |
| `../cloudflared/config.example.yml` | Cloudflare Tunnel を使う場合の任意の ingress 例 |

`narou-rs.container` はサンプルのため、リソース上限 (`MemoryHigh` /
`MemoryMax` / `CPUQuota` / `PidsLimit`) と自動更新 (`AutoUpdate`) を有効に
していません。調整方法は [Native Server 運用ガイド](../../../docs/native-server-operations.md)
と [リソースガイド](../../../docs/resource-guide.md) を参照してください。

## コピーして使う

rootless Podman を実行する一般ユーザーで:

```sh
mkdir -p ~/.config/containers/systemd ~/.config/narou-rs
cp deploy/examples/quadlet/narou-rs.container \
   deploy/examples/quadlet/narou-rs-*.volume \
   ~/.config/containers/systemd/
cp deploy/examples/quadlet/narou-rs.env.example ~/.config/narou-rs/narou-rs.env
chmod 600 ~/.config/narou-rs/narou-rs.env
$EDITOR ~/.config/narou-rs/narou-rs.env
systemctl --user daemon-reload
systemctl --user start narou-rs
```

`narou-rs.env` では最低限、Basic 認証 (`NAROU_WEB_USER` と
`NAROU_WEB_PASSWORD` または `NAROU_WEB_PASSWORD_FILE`) と、S3 バックエンドの
接続情報 (または SQLite バックエンドを選ぶ場合は `NAROU_RS_CONTENT_BACKEND=sqlite`
と `NAROU_RS_ASSET_BACKEND=local`) を設定します。外部公開しない検証で
Basic 認証を省略する場合だけ `NAROU_RS_BIND=127.0.0.1` に変更してください
(ホスト公開ポートもその場合は到達不能になります)。

状態確認:

```sh
systemctl --user status narou-rs
journalctl --user -u narou-rs -f
curl -fsS http://127.0.0.1:8080/healthz
curl -fsS http://127.0.0.1:8080/readyz
curl -fsS http://127.0.0.1:8080/version
```

## Volume と権限

- 4 つの Volume はディスクベースです。`/tmp` に tmpfs を使うと、256MiB 等の
  メモリ上限を超える EPUB / ZIP 生成、D1 移行、バックアップ、ライブラリの一時展開で
  失敗し得るため、このサンプルでは `Tmpfs=` を使わず `narou-rs-tmp.volume` を
  `/tmp` にマウントします。
- **Podman の read-only tmpfs を明示的に無効化**: Podman は `--read-only` のとき
  既定で `--read-only-tmpfs=true` とし、`/tmp` などに書き込み可能な tmpfs を
  自動で重ねます。そのままだと上でマウントした `narou-rs-tmp.volume` が
  `/tmp` の tmpfs に隠れてしまうため、サンプルは `ReadOnlyTmpfs=false` を設定します。
  `podman run` を直接使う場合も `--read-only --read-only-tmpfs=false` とします。
- コンテナは UID/GID **10001**・`ReadOnly=true` で動作します。新規の名前付き
  Volume はイメージのディレクトリ所有権を引き継ぐため、通常は追加の chown は不要です。
  既存のバインドマウントを使う場合は `podman unshare chown -R 10001:10001 <dir>`
  または Quadlet の `:U,Z` を使ってください。
- `/data` と `/config` は永続データです。アプリケーションやサンプルは既存
  ライブラリ・ユーザーデータを自動削除しません。削除・初期化は明示的な操作で行って
  ください。`/cache` と `/tmp` は再生成可能ですが、削除はコンテナ停止中に行うのが
  安全です。
- コンテナ内の `/tmp`・`/cache` の実体はホスト側では rootless Podman の
  ボリューム領域 (`podman volume inspect`) にあります。ホストの容量監視はその
  保存先も対象にしてください。

## ポートとネットワーク

- コンテナ内は `NAROU_RS_BIND=0.0.0.0`、`NAROU_RS_PORT=8080` です。
  サンプルは `PublishPort=127.0.0.1:8080:8080` でホストのループバックにだけ
  公開します。利用者が明示的に変更しない限り全インターフェースへ公開しません。
- **ホストから直接**: `http://127.0.0.1:8080/` (ブラウザは Basic 認証)。
- **ホスト上のリバースプロキシ**: 例として nginx/Caddy 等が
  `http://127.0.0.1:8080` へ転送し、TLS 終端と認証を担当します。公開ホストを
  `narou_rs setting server-add-accepted-hosts=<host>` に追加し、リバースプロキシ
  モードを使う場合は `server-reverse-proxy.enable=true` を設定します。
- **Cloudflare Tunnel**: cloudflared がホスト上なら `http://127.0.0.1:8080` へ
  転送します。cloudflared を **別コンテナ** で動かす場合、cloudflared コンテナ内の
  `127.0.0.1` は narou.rs ではなく cloudflared 自身を指します。両方を同じ Podman
  ネットワークに参加させ、コンテナ名で `http://narou-rs:8080` へ接続してください
  (ネットワーク名・ingress は環境ごとに設定)。[cloudflared の例](../cloudflared/config.example.yml)
  も参照してください。Access を前段に置く場合も Host 許可リストは明示し、
  `NAROU_ALLOW_NO_PASSWORD=1` は Access/認証プロキシ以外から到達できない構成でだけ
  明示的に使います。
- **同一 Podman Network 内の別コンテナ**: そのネットワークに参加するコンテナから
  `http://narou-rs:8080` で接続できます。この場合ホストの `PublishPort` は不要、
  または `127.0.0.1` のままにできます。ネットワーク名はサンプルに固定しません。

## 更新と自動更新

サンプルでは `# AutoUpdate=registry` はコメントアウトされており、Podman Auto
Update は既定で無効です。有効にする場合は `narou-rs.container` の
`# AutoUpdate=registry` を外し、ホストの `podman-auto-update.timer` を有効化します
(利用者の systemd 環境に合わせて rootless の user timer を使います)。

- `stable` タグは `main` の検証済みイメージを追従します。開発版は `develop`、
  固定版は `vX.Y.Z` タグまたは digest を使ってください。
- バージョン固定: `Image=ghcr.io/rumia-channel/narou-rs:vX.Y.Z`。
- digest 固定: `Image=ghcr.io/rumia-channel/narou-rs@sha256:<digest>`。
- 確認と手動更新:
  ```sh
  podman auto-update --dry-run
  podman auto-update
  ```
- `podman-auto-update.timer` はイメージ更新を定期確認します。タイマーの有効化・
  スケジュールはホストのポリシーに従って別途設定してください。
- **DB マイグレーションを伴う更新**は事前にバックアップを取り、リリースノートを
  確認してください。コンテナイメージを旧バージョン/digest に戻しても、新しい
  バージョンが変更した SQLite DB は自動的に元へ戻りません。DB 復旧は
  [バックアップとリストア](../../../docs/backup-restore.md) の手順で別に行います。
- コンテナ内の自己更新は無効 (`NAROU_RS_DISABLE_SELF_UPDATE=1`) のままです。
  更新はイメージを pull してコンテナを作り直す方式です。

## ヘルスチェックと停止

- イメージの `HEALTHCHECK` は `/healthz` を `curl` で確認します。
  `/healthz` は DB/S3 に触れない liveness 用の軽量応答です。
- **Podman の OCI 形式ビルドでは HEALTHCHECK が保存されません**: rootless
  Podman 6.2.1 の既定 `podman build` (OCI 形式) は `HEALTHCHECK is not supported
  for OCI image format and will be ignored` と警告し、イメージに healthcheck を
  記録しません。Docker / Docker 形式でビルドしたイメージや GHCR の配布イメージ
  では healthcheck 設定を利用できますが、Podman ではイメージ形式と実行環境に
  依存するため、このサンプルは Podman healthcheck の存在を前提にしません。
- このサンプルは Quadlet 側に同等の healthcheck を重複定義しません。
  systemd の `Restart=on-failure` はプロセス終了を監視し、HTTP の健康状態を
  監視するものではありません。必要に応じて別途 `/readyz` を監視してください
  (S3 へ毎回アクセスする監視は避け、readiness は起動済み・SQLite 構成の確認に
  使います)。
- 停止待ちは `[Container] StopTimeout=60` (Podman がコンテナの終了を待つ時間) と
  `[Service] TimeoutStopSec=90` (systemd がユニット停止処理全体を待つ時間) を
  初期推奨値とし、`RestartSec=5` と併せて使います。`TimeoutStopSec` は必ず
  `StopTimeout` より長く取り、Podman の停止処理 (タイムアウト時の SIGKILL 後の
  コンテナ削除・Volume 後始末を含む) が systemd に途中で打ち切られないよう余裕を
  確保してください。サンプルでは `TimeoutStopSec` を `StopTimeout` より 30 秒
  長くしています。narou.rs は SIGTERM で新規受付を止め、実行中の子ジョブを終了・
  キュー保存し、HTTP の graceful shutdown を行って終了します。長時間の変換や接続が
  残る環境で `StopTimeout` を増やす場合は、`TimeoutStopSec` もそれより長く
  調整してください。`StopTimeout` 未指定時の Podman 既定値は 10 秒で、Podman が
  待ち時間を超えるとコンテナへ SIGKILL します。次回起動時、server プロファイルは
  running だったジョブを同じ job ID で再キューします。
