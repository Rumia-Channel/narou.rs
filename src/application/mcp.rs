//! MCP (Model Context Protocol) server layered on the external API.
//! 外部 API 上に構築された MCP (Model Context Protocol) サーバー。
//!
//! 外部公開 API (v2) と同じデータを MCP のツールとして出す。読み取り系の
//! ツールは外部 API の条件 (検索・絞り込み・出力形式) をそのまま引数で
//! 受け取り、返り値は API と同じ JSON / JSON Lines / XML。v2 のジョブ API
//! (`POST /api/v2/jobs` / `GET /api/v2/jobs/{id}`) に対応する `create_job` /
//! `get_job_status` は、HTTP のハンドラと同じ [`ExternalJobService`](crate::application::job_status::ExternalJobService) の
//! アダプタを通すので、どちらの面から投げても同じ結果になる。
//!
//! JSON-RPC 2.0 の実装で、HTTP 伝送 (native の `POST /api/v1/mcp` と
//! Worker の同じパス) と stdIO (バイナリ `narou_rs_mcp`) の両方で使う。
//! 通知 (id なし) には応答しない。

use super::novel_access::NovelReadScope;
use serde_json::{json, Value};

use crate::application::external_api::{
    render, ExternalApiService, ExternalListRequest, OutputFormat, RenderOptions,
};
use crate::hidden::HiddenState;

/// MCP プロトコルのバージョン。
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// サーバーの名前。
pub const SERVER_NAME: &str = "narou.rs";

/// JSON-RPC のエラーコード。
mod error_code {
    /// 実装していないメソッド。
    pub const METHOD_NOT_FOUND: i64 = -32601;
}

/// 外部 API を工具として公開する MCP サーバー。
///
/// The application owns the service; MCP only borrows it for request handling.
pub struct McpServer<'a> {
    api: &'a ExternalApiService,
    jobs: Option<std::sync::Arc<dyn crate::application::job_status::ExternalJobService>>,
}

impl<'a> McpServer<'a> {
    pub fn new(api: &'a ExternalApiService) -> Self {
        Self { api, jobs: None }
    }

    /// v2 のジョブ系ツール (`create_job` / `get_job_status`) を有効にする。
    /// 渡すアダプタは HTTP の `/api/v2/jobs` を処理するものと同じ実装で
    /// なければならない (同じ要求に同じ結果を返すため)。
    pub fn with_jobs(
        mut self,
        jobs: std::sync::Arc<dyn crate::application::job_status::ExternalJobService>,
    ) -> Self {
        self.jobs = Some(jobs);
        self
    }

    /// `initialize` の返り値。
    pub fn initialize_result(&self) -> Value {
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": {
                "name": SERVER_NAME,
                "version": env!("CARGO_PKG_VERSION"),
            }
        })
    }

    /// `tools/list` の返り値。
    pub fn tool_definitions(&self) -> Value {
        json!({ "tools": tool_definitions() })
    }

    /// 1 件の JSON-RPC 要求を処理する。
    ///
    /// 通知 (id なし) は `None` を返す (応答しない)。
    pub async fn handle(&self, scope: &mut NovelReadScope, request: &Value, hidden: Option<HiddenState>) -> Option<Value> {
        let method = request.get("method").and_then(Value::as_str).unwrap_or("");
        let id = request.get("id").cloned();
        let params = request.get("params").cloned().unwrap_or(Value::Null);

        let result = match method {
            "initialize" => Ok(self.initialize_result()),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(self.tool_definitions()),
            "tools/call" => self.call_tool(scope, &params, hidden).await,
            _ => {
                // 未知の通知は黙って受け流す (応答しない)。
                id.as_ref()?;
                Err((
                    error_code::METHOD_NOT_FOUND,
                    format!("未対応のメソッドです: {method}"),
                ))
            }
        };

        let id = id?;
        Some(match result {
            Ok(value) => json!({ "jsonrpc": "2.0", "id": id, "result": value }),
            Err((code, message)) => {
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
            }
        })
    }

    async fn call_tool(
        &self,
        scope: &mut NovelReadScope,
        params: &Value,
        hidden: Option<HiddenState>,
    ) -> Result<Value, (i64, String)> {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
        match self.run_tool(scope, name, &arguments, hidden).await {
            Ok(text) => Ok(tool_result(text)),
            Err(message) => Ok(tool_error(message)),
        }
    }

    async fn run_tool(
        &self,
        scope: &mut NovelReadScope,
        name: &str,
        arguments: &Value,
        hidden: Option<HiddenState>,
    ) -> Result<String, String> {
        match name {
            "list_novels" => {
                let request = ExternalListRequest::from_pairs(&argument_pairs(arguments))
                    .map_err(|error| error.message().to_string())?;
                let list = self
                    .api
                    .list(scope, &request, hidden)
                    .await
                    .map_err(|error| error.message().to_string())?;
                let document = list.to_json();
                Ok(render(
                    &document,
                    &RenderOptions {
                        format: request.format,
                        root: "novels",
                        array_names: &[
                            ("data", "novel"),
                            ("tags", "tag"),
                            ("members", "member"),
                        ],
                        xml_item: "novel",
                        jsonl_items: document.get("data").and_then(Value::as_array).map(Vec::as_slice),
                    },
                ))
            }
            "get_novel" => {
                let id = argument_id(arguments)?;
                let novel = self
                    .api
                    .novel(scope, id)
                    .await
                    .map_err(|error| error.message().to_string())?;
                let document = serde_json::to_value(&novel)
                    .map_err(|error| format!("応答を作れません: {error}"))?;
                Ok(render(
                    &document,
                    &RenderOptions {
                        format: OutputFormat::Json,
                        root: "novel",
                        array_names: &[("tags", "tag"), ("members", "member")],
                        xml_item: "novel",
                        jsonl_items: None,
                    },
                ))
            }
            "get_novel_toc" => {
                let id = argument_id(arguments)?;
                let toc = self
                    .api
                    .toc(scope, id)
                    .await
                    .map_err(|error| error.message().to_string())?;
                let document = serde_json::to_value(&toc)
                    .map_err(|error| format!("応答を作れません: {error}"))?;
                Ok(render(
                    &document,
                    &RenderOptions {
                        format: OutputFormat::Json,
                        root: "toc",
                        array_names: &[("sections", "section"), ("members", "member")],
                        xml_item: "section",
                        jsonl_items: None,
                    },
                ))
            }
            "get_novel_section" => {
                let id = argument_id(arguments)?;
                let key = arguments
                    .get("key")
                    .or_else(|| arguments.get("index"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "key (話番号) を指定してください".to_string())?;
                let section = self
                    .api
                    .section(scope, id, key)
                    .await
                    .map_err(|error| error.message().to_string())?;
                let document = serde_json::to_value(&section)
                    .map_err(|error| format!("応答を作れません: {error}"))?;
                Ok(render(
                    &document,
                    &RenderOptions {
                        format: OutputFormat::Json,
                        root: "section",
                        array_names: &[],
                        xml_item: "section",
                        jsonl_items: None,
                    },
                ))
            }
            "list_tags" => {
                let tags = self
                    .api
                    .tags(scope)
                    .await
                    .map_err(|error| error.message().to_string())?;
                let document = serde_json::to_value(&tags)
                    .map_err(|error| format!("応答を作れません: {error}"))?;
                Ok(render(
                    &document,
                    &RenderOptions {
                        format: OutputFormat::Json,
                        root: "tags",
                        array_names: &[],
                        xml_item: "tag",
                        jsonl_items: None,
                    },
                ))
            }
            "create_job" => {
                let jobs = self
                    .jobs
                    .as_ref()
                    .ok_or_else(|| "この MCP サーバーではジョブの投入に対応していません".to_string())?;
                let kind = arguments
                    .get("kind")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "kind (download または update) を指定してください".to_string())?
                    .to_string();
                // REST は文字列でない要素を 400 で拒否する。MCP でも黙って
                // 落とさずツールエラーに揃える。
                let target_values = arguments
                    .get("targets")
                    .and_then(Value::as_array)
                    .ok_or_else(|| "targets (対象の配列) を指定してください".to_string())?;
                let mut targets = Vec::with_capacity(target_values.len());
                for value in target_values {
                    targets.push(value.as_str().map(str::to_string).ok_or_else(|| {
                        "targets の要素は文字列で指定してください".to_string()
                    })?);
                }
                let force = arguments.get("force").and_then(Value::as_bool).unwrap_or(false);
                let created = jobs
                    .create_jobs(crate::application::job_status::JobsCreateRequest { kind, targets, force })
                    .await
                    .map_err(|error| error.message().to_string())?;
                serde_json::to_string_pretty(&created)
                    .map_err(|error| format!("応答を作れません: {error}"))
            }
            "get_job_status" => {
                let jobs = self
                    .jobs
                    .as_ref()
                    .ok_or_else(|| "この MCP サーバーではジョブの状態取得に対応していません".to_string())?;
                let job_id = arguments
                    .get("job_id")
                    .or_else(|| arguments.get("id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "job_id を指定してください".to_string())?;
                let status = jobs
                    .job_status(job_id)
                    .await
                    .map_err(|error| error.message().to_string())?;
                serde_json::to_string_pretty(&status)
                    .map_err(|error| format!("応答を作れません: {error}"))
            }
            other => Err(format!("未対応のツールです: {other}")),
        }
    }
}

/// MCP のツール定義。
pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "list_novels",
            "description": "ライブラリの一覧を返す。条件での絞り込み、並び替え、JSON / JSON Lines / XML の出力形式を選べる。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "q": {
                        "type": "string",
                        "description": "自由検索。tag: / author: / site: / title: / status: が指定でき、-  negation、a|b の OR、引用符による phrases を使う。"
                    },
                    "tag": { "type": "string", "description": "タグ (完全一致)。`|` 区切りで OR (`a|b`)。AND は配列で複数指定する。" },
                    "not_tag": { "type": "string", "description": "除外するタグ (完全一致)。`|` 区切りも繰り返しもすべて除外対象になる。" },
                    "title": { "type": "string", "description": "題名の部分一致" },
                    "author": { "type": "string", "description": "作者名の部分一致" },
                    "site": { "type": "string", "description": "サイト名 (完全一致)" },
                    "ncode": { "type": "string", "description": "ncode (完全一致。バーチャル小説は所属メンバーの ncode にも一致する)" },
                    "attribute": { "type": "string", "enum": ["小説", "漫画"], "description": "属性タグ" },
                    "novel_type": { "type": "integer", "description": "種別 (0 / 1 = 連載、2 = 短編)" },
                    "end": { "type": "boolean", "description": "完結かどうか" },
                    "suspend": { "type": "boolean", "description": "中断かどうか" },
                    "frozen": { "type": "boolean", "description": "凍結かどうか" },
                    "include_hidden": { "type": "boolean", "description": "非表示設定で隠した作品も含めるか" },
                    "virtual": {
                        "type": "string",
                        "enum": ["group", "expand", "exclude"],
                        "description": "バーチャル小説の扱い。group は既定 (1 行にまとめる)、expand はメンバーを個別に出す、exclude はバーチャル小説とメンバーを出さない。"
                    },
                    "sort": { "type": "string", "description": "並び順のキー (id / last_update / title / author / sitename / length など)" },
                    "order": { "type": "string", "enum": ["asc", "desc"] },
                    "offset": { "type": "integer", "description": "開始位置" },
                    "limit": { "type": "integer", "description": "件数上限 (0 または all で無制限)" },
                    "format": { "type": "string", "enum": ["json", "jsonl", "xml"], "description": "出力形式" }
                }
            }
        }),
        json!({
            "name": "get_novel",
            "description": "作品 1 件の情報を返す (題名・作者・タグ・状態・URL)。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "作品 ID" }
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": "get_novel_toc",
            "description": "作品 1 件の目次を返す。バーチャル小説の ID を渡すとメンバーの目次を連結して返す。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "作品 ID (バーチャル小説も可)" }
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": "get_novel_section",
            "description": "作品 1 件の指定した話の本文を返す。key は目次の sections[].key (通常の作品なら話番号、バーチャル小説なら メンバーID:話番号)。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "作品 ID" },
                    "key": { "type": "string", "description": "話番号 (または メンバーID:話番号)" }
                },
                "required": ["id", "key"]
            }
        }),
        json!({
            "name": "list_tags",
            "description": "ライブラリを使っているタグと使用数を返す。",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "create_job",
            "description": "取得 (download) または更新 (update) のジョブを対象ごとに投入する (API v2 の POST /api/v2/jobs と同じ)。投入はキューへの登録で、実行は `narou web` (Workers では Worker 自体) が行う。結果の確認は get_job_status を使う。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["download", "update"], "description": "download = 新規取得、update = 更新" },
                    "targets": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "対象 (管理 ID・ncode・HTTP(S) URL)。対象ごとに 1 ジョブを投入する (1〜100 件)"
                    },
                    "force": { "type": "boolean", "description": "download では取得済みを無視して全話を取り直し、update では凍結を無視する" }
                },
                "required": ["kind", "targets"]
            }
        }),
        json!({
            "name": "get_job_status",
            "description": "投入したジョブの状態・進捗・完了結果 (新着話) を返す (API v2 の GET /api/v2/jobs/{id} と同じ)。status は pending / running / succeeded / partial / failed / blocked。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "job_id": { "type": "string", "description": "create_job が返した job_id" }
                },
                "required": ["job_id"]
            }
        }),
    ]
}

/// MCP のツール結果を本文だけで返す。
fn tool_result(text: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

/// MCP のツール結果でエラーを返す。
fn tool_error(message: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true
    })
}

/// ツールの引数をクエリパラメータと同じ形にする。
///
/// `null` の引数は「指定なし」として落とす (未指定の値を渡すと
/// 「数値です: 」のようなエラーになる)。
fn argument_pairs(arguments: &Value) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let Some(map) = arguments.as_object() else {
        return pairs;
    };
    for (key, value) in map {
        if value.is_null() {
            continue;
        }
        // 配列は繰り返しパラメータへ展開する (`tag` の AND 指定など)。
        // スカラは従来どおり 1 件のペア。
        if let Value::Array(items) = value {
            for item in items {
                pairs.push((key.clone(), argument_value(item)));
            }
        } else {
            pairs.push((key.clone(), argument_value(value)));
        }
    }
    pairs
}

fn argument_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn argument_id(arguments: &Value) -> Result<i64, String> {
    arguments
        .get("id")
        .and_then(|value| match value {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => text.trim().parse::<i64>().ok(),
            _ => None,
        })
        .ok_or_else(|| "id (作品 ID) を指定してください".to_string())
}
