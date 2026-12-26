# Cloudflare Zero Trust の Service Token（手動で用意する）

外部公開 API（`/api/v1`・`/api/v2`）を Cloudflare Workers で使うときは、Cloudflare Zero Trust（Access）の **Service Token** を必要とします。このトークンは**手動で作成**してください。CI では作成しません。

> **注意 (2026-12-26)**: VPS + Rootless Podman 環境への移行に伴い、Cloudflare 実環境を操作する CI/CD は無効化されています。現在の GitHub Actions は Worker のデプロイや secret の投入を行いません。以下は CI デプロイを復活させた場合の手順です。

## なぜ CI では作らないか

- Service Token は Cloudflare アカウントに対する資格情報です。CI が持つ `CLOUDFLARE_API_TOKEN`（アカウント管理権限）を使って自動発行させると、配備のたびに資格情報を自動発行（mint）できる状態になります。発行権限は運用者に限ったほうが安全です。
- Cloudflare の Service Token の secret は**発行時だけ**表示されます（一覧 API は Client ID しか返しません）。自動生成すると、その値をどこへ保存するかが必然的に CI 側に残ります。

## 手順

1. Cloudflare ダッシュボード → Zero Trust → Access → Service Auth → Service tokens → **Add a service token** を開きます。
   - Name: 運用先で分かる名前にします（例: `narou-rs-api`）。
   - Duration: 有効期限を設定します（ローテーションを想定）。
2. 発行された **Client ID** と **Client Secret** を控えます。
3. **GitHub Actions 側の secret** として登録します（Cloudflare のコンソールに入れるのではなく、CI へ渡す環境変数です）。
   - `CF_ACCESS_CLIENT_ID`
   - `CF_ACCESS_CLIENT_SECRET`

   登録先はリポジトリの Settings → Secrets and variables → Actions、もしくは **GitHub Environment `Cloudflare`** の secret です（デプロイジョブは `environment: Cloudflare` を使うため、そこで定義すればこのジョブだけから参照できます）。

   Cloudflare Secrets Store を使う運用なら、代わりに**名前だけ**を登録します（値はストアに置きます）。
   - `NAROU_CF_ACCESS_CLIENT_ID_SECRET_NAME` … ストアのエントリ名
   - `NAROU_CF_ACCESS_CLIENT_SECRET_SECRET_NAME` … ストアのエントリ名

4. 次のデプロイで、CI が Worker secret（`NAROU_CF_ACCESS_CLIENT_ID` / `NAROU_CF_ACCESS_CLIENT_SECRET`）として投入します（`worker_entry/ci/deploy_worker.py` の `secret_file` および `wrangler secret put`）。**Cloudflare 側へ手で入れる必要はありません。** Secrets Store を使う場合は CI が `<名前>_STORE` バインディングを作成し、Worker はそこから読み込みます（値は GitHub 側に残りません）。
5. Worker の設定ページ「外部API」タブに Client ID / Client Secret が表示されます。外部ツールへ転記して利用してください。

### 値が置かれる場所（まとめ）

| 値 | 置く場所 | 設定する主体 |
|---|---|---|
| `CF_ACCESS_CLIENT_ID` / `CF_ACCESS_CLIENT_SECRET` | GitHub Actions の secret（リポジトリ、または Environment `Cloudflare`） | 運用者が手動で登録 |
| `NAROU_CF_ACCESS_CLIENT_ID` / `NAROU_CF_ACCESS_CLIENT_SECRET` | Cloudflare の Worker secret | CI がデプロイ時に自動で投入 |
| `NAROU_CF_ACCESS_CLIENT_ID_STORE` / `NAROU_CF_ACCESS_CLIENT_SECRET_STORE` 経由 | Cloudflare Secrets Store | ストアに手動で登録し、CI は名前だけ受け取る |

## 動作

- Access を設定した Worker は、`CF-Access-Client-Id` / `CF-Access-Client-Secret` ヘッダーが secret と一致すれば通過させます。narou の Bearer トークンは求めません（`external-api.require-token` の値の影響を受けません）。
- Access を設定していない Worker（secret 未投入）は、narou の Bearer トークンを要求します。トークンが 1 件も無い場合は通過できません（fail-closed）。

## 単一ヘッダーで認証する（AI 系のクライアント向け）

MCP クライアントや API 連携サービスなど、**`Authorization` ヘッダーしか送れない**クライアントのために、Access アプリケーションを「単一ヘッダー」方式に揃えることができます。設定すると、Service Token を 1 枚のヘッダーで渡せます。

```http
Authorization: {"cf-access-client-id": "<CLIENT ID>", "cf-access-client-secret": "<CLIENT SECRET>"}
```

### 設定は運用者が明示的に行います

CI は Access アプリケーション・ポリシー・認証ヘッダー設定を変更しません。既存アプリの別クライアントを壊さないため、単一ヘッダー方式への変更も自動では行いません。必要な場合だけ、運用者が `worker_entry/ci/enable_access_single_header.py` を直接呼び出してください（`Access: Apps and Policies (Write)` が必要です）。

本番が既存 DNS と Worker Route を使う構成では、GitHub Actions のリポジトリ変数 `NAROU_DOMAIN_MODE=route` を設定してください。既存 Route のまま配備し、custom domain への切替を試みません。

```powershell
$env:CLOUDFLARE_ACCOUNT_ID = "<account id>"
$env:CLOUDFLARE_API_TOKEN = "<Access: Apps and Policies (Write) を持つ API token>"
$env:NAROU_ACCESS_DOMAIN = "narou.example.com"
python worker_entry/ci/enable_access_single_header.py
```

ダッシュボードから行う場合は、Zero Trust → Access controls → Applications → 対象アプリケーション → 設定の「Read service tokens from header」を `Authorization` にして保存してください。

### Worker 側の受け方

Worker は 2 通りとも受け付けます（`CF-Access-Client-Id` / `CF-Access-Client-Secret` のヘッダー対と、上記の `Authorization` JSON 形式）。Access が前段にあるため、Access を設定した Worker では narou の Bearer トークンは不要です。

## 確認

```powershell
curl -H "CF-Access-Client-Id: <Client ID>" `
     -H "CF-Access-Client-Secret: <Client Secret>" `
     "https://<worker domain>/api/v1/novels?limit=1"
```

200 が返れば Zero Trust 層は通過しています。401 なら secret が未投入か、値が一致していません。

## ローテーション

1. 新しい Service Token を作成します。
2. `CF_ACCESS_CLIENT_ID` / `CF_ACCESS_CLIENT_SECRET` を差し替えます。
3. デプロイし直します（Worker secret が更新されます）。
4. 古いトークンを Zero Trust 側で削除します。
