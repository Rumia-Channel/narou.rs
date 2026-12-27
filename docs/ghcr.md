# GHCR 配布イメージとタグ (ghcr.io/rumia-channel/narou-rs)

日付: 2026-12-25  
対象: GitHub Container Registry (GHCR) で配布する narou.rs コンテナイメージの取得・タグ・公開フロー  
関連: [コンテナイメージ](container.md) / [GHCR ワークフロー](../.github/workflows/container.yml) / [Native Server 運用ガイド](native-server-operations.md) / [設計と実装計画](native-server-vps.md)

## 1. 配布パッケージ

| 項目 | 内容 |
|---|---|
| レジストリ | `ghcr.io` |
| リポジトリ | `ghcr.io/rumia-channel/narou-rs` |
| プラットフォーム | `linux/amd64`, `linux/arm64` (1 つのマニフェストリスト) |
| 配布変種 | GPL 版 (`--features lite`、ブラウザ EPUB エンジン込み) のみ。通常版 (非 GPL) は [container.md](container.md) の手順で自前ビルド |
| ベース | `debian:stable-slim`、非 root UID/GID 10001 |
| ライセンスラベル | `org.opencontainers.image.licenses=GPL-3.0-only` |

イメージの中身・実行方法・環境変数は [container.md](container.md) を参照してください。

## 2. タグ

| タグ | 更新タイミング | 意味 |
|---|---|---|
| `stable` | `main` への push で、fmt / clippy / Native tests / Worker 互換テスト / 両アーキテクチャのビルド・スモーク / マニフェスト検証が**すべて成功**した後にのみ更新 | リリース検証済みブランチ `main` の最新コミット。PR や未検証コミットからは作られない |
| `develop` | `develop` への push で、同じ全ゲート成功後にのみ更新 | 開発版の最新コミット |
| `vX.Y.Z` (プッシュされたタグ名) | `v*` または数字で始まるリリースタグの push で、全ゲート成功後、かつタグが `Cargo.toml` のバージョンと一致する場合にのみ更新 | リリース版。`+` は `-` に置換して OCI タグとして有効な形にする (例: `v0.7.8+build.1` → `v0.7.8-build.1`) |
| `sha-<short>` | 成功したすべての非 PR push (`develop` / `main` / バージョンタグ) | コミット SHA の先頭 7 桁による不変な識別子。全ゲート成功後にのみ作成 |

- **`latest` タグはありません**。通常運用では `stable` または固定のバージョンタグ / digest を使用してください。
- **`pull_request` では一切 push しません**。PR はイメージをローカルにビルドしてスモークテストするだけで、GHCR へのログインも行いません。fork PR も同様です。
- **`workflow_dispatch` (手動実行) も push しません**。両アーキテクチャをビルド・スモークテストして終了します。手動で公開したい場合は、該当コミットを `develop` / `main` へ push するか、バージョンタグを push してください (既存タグの再実行は GitHub の「Re-run jobs」を使う)。
- **`stable` と GitHub Release の関係**: `main` はリリース検証済みのコミットだけが入るブランチで、`stable` はその `main` への push 時に全 CI が green の場合だけ更新されます。GitHub Release の成果物 (Windows 署名付き zip など) は `.github/workflows/release.yml` がバージョンタグ push で作成・検証します。コンテナの `vX.Y.Z` タグは同じバージョンタグ push を契機にし、`release.yml` と同じ「タグ = `Cargo.toml` の version」検証を行いますが、`release.yml` の完了を待つ `workflow_run` 連携は行いません。リリース資産と完全に同一のコミットを固定したい場合は、リリースコミットの full SHA を `sha-<short>` または digest で指定してください。
- `sha-<short>` は同じコミットに対する複数のタグ (`stable` と `sha-...`、`vX.Y.Z` と `sha-...` など) が同じマニフェストを指します。
- レジストリ内でタグは書き換わり得ます (`stable` / `develop`)。再現性が必要なら digest で固定してください。

### 2.1 タグの決定規則 (実装)

[`.github/workflows/container.yml`](../.github/workflows/container.yml) の `manifest` ジョブが、全ゲート成功後にビルド済みの amd64 / arm64 ダイジェストを 1 つのマニフェストへまとめ、次のタグを付けます。

| ref | 付与タグ |
|---|---|
| `refs/heads/develop` | `develop`, `sha-<short>` |
| `refs/heads/main` | `stable`, `sha-<short>` |
| `refs/tags/<tag>` | `<tag>` (`+` は `-`), `sha-<short>` |
| その他 (手動実行など) | push しない |

タグ push では `GITHUB_REF_NAME` が `Cargo.toml` の version と一致するか (`v` 接頭辞・prerelease/build 接尾辞は許容) を検証し、一致しなければバージョンタグを公開せず失敗します。

## 3. 取得 (pull)

### 3.1 認証

パッケージが public の場合、匿名で pull できます。private の場合は GitHub の Personal Access Token (classic の `read:packages`、または fine-grained token の packages 読み取り) でログインします。

```sh
# Docker
printf '%s' "$GHCR_TOKEN" | docker login ghcr.io -u <github-user> --password-stdin
# Podman (rootless)
printf '%s' "$GHCR_TOKEN" | podman login ghcr.io -u <github-user> --password-stdin
# または Podman の認証ファイル / credential helper を使う
```

`GITHUB_TOKEN` は GitHub Actions の実行内だけで有効です。ローカル環境やコンテナホストでは使用しないでください。最初の公開後にパッケージが private のままなら、GitHub の Package settings で visibility を public に変更するか、pull 側でログインしてください。

### 3.2 pull とプラットフォーム

```sh
docker pull ghcr.io/rumia-channel/narou-rs:stable
podman pull ghcr.io/rumia-channel/narou-rs:stable

# アーキテクチャを明示する (例: x86_64 ホストで arm64 イメージを取得)
docker pull --platform linux/arm64 ghcr.io/rumia-channel/narou-rs:stable
podman pull --arch arm64 ghcr.io/rumia-channel/narou-rs:stable

# バージョン固定
docker pull ghcr.io/rumia-channel/narou-rs:v0.7.8
```

multi-arch マニフェストの中身と digest を確認する:

```sh
docker buildx imagetools inspect ghcr.io/rumia-channel/narou-rs:stable
podman manifest inspect docker://ghcr.io/rumia-channel/narou-rs:stable
```

出力に `Platform: linux/amd64` と `Platform: linux/arm64` の両方が含まれ、それぞれの digest が表示されればマルチアーキテクチャ取得の準備ができています。再現性が必要な環境ではマニフェストの digest (`ghcr.io/rumia-channel/narou-rs@sha256:...`) を記録して固定できます。

### 3.3 ラベルとバージョンの確認

```sh
docker image inspect ghcr.io/rumia-channel/narou-rs:stable \
  --format '{{json .Config.Labels}}'
```

主な OCI ラベル:

| ラベル | 値 |
|---|---|
| `org.opencontainers.image.title` | `narou.rs` |
| `org.opencontainers.image.source` / `url` | `https://github.com/Rumia-Channel/narou.rs` |
| `org.opencontainers.image.documentation` | `https://github.com/Rumia-Channel/narou.rs/blob/develop/docs/container.md` |
| `org.opencontainers.image.revision` | ビルド元コミット SHA |
| `org.opencontainers.image.version` | `Cargo.toml` のバージョン (例 `0.7.8`) |
| `org.opencontainers.image.licenses` | `GPL-3.0-only` (GPL 配布イメージ) |
| `org.opencontainers.image.base.name` | `docker.io/library/debian:stable-slim` |
| `io.github.narou-rs.variant` | `gpl` |

起動後の確認は [container.md §6](container.md#6-ヘルスチェックとシャットダウン) の `/healthz` `/readyz` `/version` を使います。`/version` の `build_variant` は `gpl`、`container` は `true`、`profile` は `server` を返します。

## 4. 公開ワークフロー (`.github/workflows/container.yml`)

### 4.1 トリガー

| イベント | 動作 |
|---|---|
| `push` (`develop`, `main`) | 全テスト + 両アーキテクチャのビルド/スモーク後、`develop` または `stable` + `sha-<short>` を push |
| `push` (`v*`, `[0-9]*` タグ) | 全テスト + ビルド/スモーク + タグ検証後、バージョンタグ + `sha-<short>` を push |
| `pull_request` (関連パスのみ) | 全テスト + 両アーキテクチャのローカルビルド/スモーク。push・GHCR ログインなし |
| `workflow_dispatch` | 全テスト + ローカルビルド/スモーク。push なし |

PR のパスフィルタは `Containerfile`、`.dockerignore`、このワークフロー、`Cargo.toml` / `Cargo.lock` / `build.rs`、`.cargo/**`、`src/**`、`webnovel/**`、`preset/**`、`assets/**`、`vendor/**`、`scripts/**`、`epub_wasm/**`、`transfer_wasm/**`、`worker_entry/**`、`relay/**`、`tests/**`、`docs/container.md`、`docs/ghcr.md` です。

### 4.2 ジョブ

| ジョブ | 内容 |
|---|---|
| `fmt` | 新規追加された Rust ファイルと、変更前の時点で整形済みだった変更ファイルに `rustfmt --edition 2024 --check` を厳格適用 (変更前から未整形だった既存ファイルは警告のみで、無関係な全ファイル再整形を強制しない)。ゲート本体は `scripts/check-rustfmt-gate.sh` に共通化し、CI は `EVENT_NAME` / `PR_BASE` / `PUSH_BEFORE` から基準を決める。リリース前は版数・ライセンス表記の更新後に `bash scripts/check-release-preflight.sh --base <統合前の origin/main コミット>` を実行し、同じゲートで未コミット・untracked の Rust 変更も含めて事前確認する。明示的に修正した既存ファイルは `rustfmt --edition 2024 --check <file>` でも確認する。ワークスペース全体の `cargo fmt --all -- --check` は既存の未整形コードがあるため助言的 (advisory) に結果のみ表示 |
| `clippy` | `cargo clippy --workspace --all-targets --all-features -- -D warnings` |
| `native-tests` | `cargo test --workspace --all-targets --no-fail-fast` (`MALLOC_CHECK_=3`, `MALLOC_PERTURB_=165`) |
| `worker-compat` | Worker ランタイム互換の wasm コンパイル確認 (`narou_rs` の `worker-runtime`、`narou_worker`) と workerd 不要の自己完結 Node テスト (`transfer_trace`, `transfer_transport`, `ui_latency`)。完全な workerd 契約テスト群は `platform.yml` が担当 |
| `image` (matrix: `linux/amd64` on `ubuntu-latest`, `linux/arm64` on `ubuntu-24.04-arm`) | `docker/setup-buildx-action` + `docker/build-push-action` で GPL 版をビルド。push イベントでは GHCR にログインして **digest 指定で push** (`push-by-digest=true`)、PR / 手動実行ではローカルへ load。続けてイメージのスモークテストを実行 |
| `manifest` (`needs: [fmt, clippy, native-tests, worker-compat, image]`, push イベントのみ) | 全ジョブ成功時のみ実行。`docker buildx imagetools create` で両アーキテクチャの digest を 1 つのマニフェストにまとめ、上記タグを付与。`imagetools inspect` で `linux/amd64` と `linux/arm64` の存在を確認 |
| `cross-arch-smoke` (`needs: [manifest]`, push イベントのみ) | `docker/setup-qemu-action` と `--platform linux/arm64` で、公開済み `sha-<short>` の arm64 イメージを amd64 ランナー上で起動。`uname -m` が `aarch64`、`/healthz` `/readyz` `/version` が正常、未認証 `/` が 401 であることを確認 |

### 4.3 権限と GHCR ログイン

- ワークフロー全体は `permissions: contents: read`。`packages: write` は `image` と `manifest` ジョブだけに付与し、`cross-arch-smoke` は `packages: read` です。
- `docker/login-action` による GHCR ログインは `PUSH_IMAGES == 'true'`、つまり **push イベントだけ**で実行し、`${{ secrets.GITHUB_TOKEN }}` を使います。PR と手動実行ではログインしません。
- イメージの push は `image` ジョブの push イベント時のみ digest 指定で行われますが、**タグ付きマニフェストは `manifest` ジョブが全テスト成功後にしか作りません**。テスト失敗時はタグの付かない dangling な digest が残るだけで、`develop` / `stable` / バージョンタグ / `sha-*` は更新されません。
- fork PR の `GITHUB_TOKEN` は読み取り専用で、GHCR ログインも行いません。

### 4.4 キャッシュ

- BuildKit の GitHub Actions キャッシュをアーキテクチャごとに `scope=narou-container-amd64` / `narou-container-arm64` で使用 (`type=gha,mode=max`)。レイヤーキャッシュのみで、ビルドコンテキストやシークレットはキャッシュしません。
- Rust テスト系ジョブは `Swatinem/rust-cache@v2` の共有キー `container-rust` を使用し、`native-tests` のみが保存します。

### 4.5 イメージのスモークテスト内容 (`image` ジョブ)

1. **イメージ設定**: `Config.User` が 10001、exec 形式の `CMD` が `narou_rs web --no-browser`、`HEALTHCHECK` が `/healthz` を参照、`Config.Env` に `PASSWORD` / `SECRET` / `ACCESS_KEY` / `LOGIN_KEY` / `BASIC_AUTH` / `TOKEN` を含む秘密情報が無いこと。
2. **ゼロシークレット・ループバック起動**: `NAROU_RS_BIND=127.0.0.1`、`NAROU_RS_CONTENT_BACKEND=sqlite`、`NAROU_RS_ASSET_BACKEND=local` で起動。UID/GID 10001、`/data` `/data/library` `/config` `/cache` `/tmp` が書き込み可能、`/opt/narou-rs` が書き込み不可、`/healthz` が `status=ok`、`/readyz` が `status=ready` + `profile=server`、`/version` の必須キー・`profile=server`・`container=true`・`os=linux`・`build_variant=gpl`・アーキテクチャ一致を確認。`/healthz` の `Cache-Control: no-store` も確認。
3. **初回ブートストラップと埋め込み成果物**: `/data/library/.narou` と `storage-backend`、`/data/library/webnovel/ncode.syosetu.com.yaml` が作られること。`/assets/transfer/manifest.json` と `/assets/epub-wasm/manifest.json` が HTTP 200 で配信されること。
4. **SIGTERM と再起動**: `/data` `/config` `/cache` に書き込んだマーカーが `docker stop -t 25` 後も残り、終了コードが 0 であること。同じボリュームで再起動して `/readyz` が 200 に戻り、マーカーが読めること。
5. **外部 bind + Basic 認証**: 既定の `NAROU_RS_BIND=0.0.0.0` のまま `NAROU_WEB_USER` / `NAROU_WEB_PASSWORD` を渡し、`/healthz` `/readyz` `/version` は認証なしで 200、`/` は未認証で 401・Basic 認証付きで 200 になること。`--read-only` を付け、read-only rootfs でも起動できることを確認します。
6. **fail-closed (認証)**: 既定 bind のまま資格情報なし・ローカルバックエンド指定で起動すると、タイムアウトせず非 0 で終了し、ログに認証エラー (`server-basic-auth` など) が出ること。
7. **fail-closed (S3)**: `NAROU_WEB_USER` / `NAROU_WEB_PASSWORD` のみで S3 設定なしで起動すると、非 0 で終了し、ログに S3/ストレージ関連のエラーが出ること。

`cross-arch-smoke` では公開済み arm64 イメージを QEMU 上で起動し、`uname -m = aarch64`、`/healthz` `/readyz` `/version`、未認証 `/` の 401 を確認します。

## 5. リリース・運用手順

1. 通常の変更は `develop` へ merge/push → `develop` と `sha-<short>` が更新される。
2. リリース時はリリースコミットを `main` へ反映 → 全 CI 成功後に `stable` と `sha-<short>` が更新される。
3. リリースタグ `vX.Y.Z` を `main` 上のリリースコミットに push → 同じく全 CI 成功後、`vX.Y.Z` と `sha-<short>` が更新される (タグと `Cargo.toml` の version が一致しない場合は失敗)。`release.yml` が同じタグで GitHub Release を作成する。
4. 公開後の確認:

   ```sh
   docker buildx imagetools inspect ghcr.io/rumia-channel/narou-rs:stable
   docker buildx imagetools inspect ghcr.io/rumia-channel/narou-rs:v0.7.8
   docker pull ghcr.io/rumia-channel/narou-rs:v0.7.8
   docker run --rm --entrypoint narou_rs ghcr.io/rumia-channel/narou-rs:v0.7.8 --version
   ```

   `cross-arch-smoke` ジョブが green であることも確認します。
5. コンテナホストの更新は新しいタグ/digest を pull してコンテナを作り直します。ロールバックは以前のバージョンタグまたは digest を指定しますが、DB マイグレーション後の DB はイメージと一緒には戻りません。更新前のバックアップと DB 復旧は [バックアップとリストア](backup-restore.md) を参照してください。Podman Auto Update の任意設定は [Quadlet サンプル README](../deploy/examples/quadlet/README.md) を参照してください。

## 6. トラブルシューティング

| 症状 | 対処 |
|---|---|
| `docker pull` が `unauthorized` / `denied` | パッケージが private の場合は `read:packages` の PAT で `docker login ghcr.io` する。public にできるなら Package settings で visibility を変更する |
| `manifest` ジョブで `tag ... does not match Cargo.toml version` | バージョンタグが `Cargo.toml` の version と不一致。リリースタグを作り直す (既存タグの強制 push ではなく、正しいバージョンのタグを付ける) |
| `stable` が更新されない | `main` への push で `fmt` / `clippy` / `native-tests` / `worker-compat` / `image` / `manifest` のいずれかが失敗している。Actions の失敗ジョブを確認。PR や手動実行では更新されない |
| `image (linux/arm64)` がキューで待つ / 失敗する | `ubuntu-24.04-arm` ランナーが利用できる設定か確認する。利用できない環境では `Containerfile` を `--platform linux/arm64` + QEMU でビルドするか、arm64 ホストで `podman build` する |
| `cross-arch-smoke` だけが失敗する | 公開マニフェストから arm64 イメージを取得できているか、QEMU の起動待ち時間 (120 秒) 内に `/readyz` が 200 になるかをログで確認する |
| GHCR の push が `permission_denied` | `image` / `manifest` ジョブに `packages: write` があること、リポジトリ設定で Actions からのパッケージ書き込みが許可されていることを確認する。fork PR は push しない |
| ビルドキャッシュが効かず毎回遅い | GHA キャッシュはリポジトリあたりの容量上限がある。`scope=narou-container-<arch>` のキャッシュを確認し、不要なブランチのキャッシュを整理する |

## 7. 既知の制約

- 配布するのは GPL 版のみです。通常版 (非 GPL) イメージは公開しません。
- イメージ署名 (cosign 等)、SLSA provenance、SBOM の生成・添付は行っていません。ラベルと digest による検証、および GHCR のアクセス制御を利用してください。
- `stable` は `main` の最新コミットに追従する可変タグです。GitHub Release 資産と完全に同一のコミットを保証する用途には、`vX.Y.Z` タグ (不変運用) または digest / `sha-<short>` を使用してください。
- コンテナワークフローは `platform.yml` / `release.yml` を置き換えません。フル workerd 契約テスト、Windows 署名、crates.io 監査、ライセンス表チェックなどは既存ワークフローが継続して担当します。
- 実 GHCR への push と GitHub Actions 上での実行は、この変更をリポジトリへ push するまで未実施です。ローカル検証結果は [container.md](container.md) と完了報告を参照してください。
