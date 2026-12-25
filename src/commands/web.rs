use std::collections::HashMap;
use std::io::{self, IsTerminal};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use narou_rs::db::inventory::{Inventory, InventoryScope};
use narou_rs::db::settings as settings_store;
use narou_rs::setting_core::SettingScope;
use serde_yaml::{Number, Value};
use tracing::info;

#[cfg(windows)]
#[path = "web_tray.rs"]
mod web_tray;

#[derive(Debug, Clone)]
struct WebAddress {
    host: String,
    port: u16,
    /// 併設 WebSocket リスナーのポート。`server-ws-port=0` のときは None
    /// (本体ポートの `/ws` だけで受ける)。
    ws_port: Option<u16>,
}

pub async fn run_web_server(port: Option<u16>, no_browser: bool, hide_console: bool) {
    use narou_rs::web;

    let runtime_profile = match narou_rs::server_profile::validate_runtime() {
        Ok(profile) => profile,
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
    };
    let no_browser = no_browser || runtime_profile == narou_rs::server_profile::RuntimeProfile::Server;

    // Server/container first boot: create a usable library without asking
    // questions. Existing libraries are never moved or rewritten here.
    if runtime_profile == narou_rs::server_profile::RuntimeProfile::Server
        && !narou_rs::db::narou_root_exists()
    {
        if let Err(error) = super::init::cmd_init_headless() {
            eprintln!("Error initializing library: {error}");
            std::process::exit(1);
        }
        let root = narou_rs::server_profile::library_root()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        if let Err(error) = narou_rs::native::sqlite::state::write_mode(
            &root.join(".narou"),
            narou_rs::native::sqlite::state::StorageMode::Sqlite,
        ) {
            eprintln!("Error enabling SQLite storage: {error}");
            std::process::exit(1);
        }
    }

    #[cfg(not(windows))]
    if hide_console {
        eprintln!("warning: --hide-console は現在 Windows のみ対応です。通常モードで起動します。");
    }

    if let Err(e) = narou_rs::db::init_database() {
        eprintln!("Error initializing database: {}", e);
        std::process::exit(1);
    }
    if runtime_profile == narou_rs::server_profile::RuntimeProfile::Server
        && let Ok(inventory) = Inventory::with_default_root()
        && narou_rs::native::sqlite::state::read_mode(&inventory.root_dir().join(".narou"))
            != narou_rs::native::sqlite::state::StorageMode::Sqlite
    {
        eprintln!(
            "Error: server profile requires SQLite storage. Migrate this library to SQLite first (or use local profile)."
        );
        std::process::exit(1);
    }
    // Recover interrupted transfer publication before bootstrap readers or tasks.
    if let Err(e) = narou_rs::native::transfer::recover_startup() {
        eprintln!("Error recovering transfer publication: {}", e);
        std::process::exit(1);
    }
    if let Err(e) = narou_rs::native::application::recover_removals() {
        eprintln!("Error recovering ordinary library operations: {}", e);
        std::process::exit(1);
    }
    if let Err(e) = fill_general_all_no_in_database() {
        eprintln!("Error: {}", e);
        std::process::exit(1);
    }

    let address = match resolve_web_address(port) {
        Ok(address) => address,
        Err(e) => {
            eprintln!("Error: {}", e);
            std::process::exit(1);
        }
    };
    let _ = confirm_first_web_boot(no_browser, hide_console);

    info!(
        "Starting narou.rs web server on {}:{} (ws:{})",
        address.host,
        address.port,
        match address.ws_port {
            Some(port) => port.to_string(),
            None => "off (same port)".to_string(),
        }
    );

    let server_security =
        match narou_rs::web::server_security::ServerSecurity::load(&address.host) {
            Ok(settings) => settings,
            Err(e) => {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        };
    let push_server = web::push::PushServer::new();
    push_server.set_accepted_domains(server_security.accepted_ws_domains.clone());
    let push_server = Arc::new(push_server);
    if requires_basic_auth_for_bind(&address.host)
        && server_security.require_basic_auth_for_external_bind
        && server_security.basic_auth_header.is_none()
    {
        eprintln!(
            "Error: server-bind が外部公開設定のため、server-basic-auth を有効にして user/password を設定して下さい"
        );
        std::process::exit(1);
    }
    if requires_basic_auth_for_bind(&address.host)
        && server_security.basic_auth_header.is_some()
        && !server_security.reverse_proxy_mode
    {
        eprintln!(
            "WARN: 外部 bind の Basic 認証は平文 HTTP です。LAN 外へ公開する場合は TLS 終端つきリバースプロキシを使用し、server-reverse-proxy.enable と server-add-accepted-hosts を設定してください"
        );
    }
    if requires_basic_auth_for_bind(&address.host)
        && server_security.basic_auth_header.is_none()
    {
        eprintln!(
            "WARN: server-bind が外部公開ですが Basic 認証が無効です (server-basic-auth.require-for-external-bind=false)。LAN 内の誰でも Web UI/API を操作できます"
        );
    }
    if server_security.reverse_proxy_mode {
        eprintln!(
            "WARN: server-reverse-proxy.enable=true では、公開ホストを server-add-accepted-hosts / server-ws-add-accepted-domains に明示し、前段 proxy で Host を検証してください"
        );
    }
    let control_token = generate_control_token();
    let ui_bootstrap_ticket = generate_control_token();
    let inventory = match Inventory::with_default_root() {
        Ok(inventory) => Arc::new(inventory),
        Err(e) => {
            eprintln!("Error: {}", e);
            std::process::exit(1);
        }
    };
    let root_dir = inventory.root_dir().to_path_buf();
    let ui_token = match load_or_create_ui_token(&root_dir) {
        Ok(token) => token,
        Err(e) => {
            eprintln!("Error: UI トークンを準備できません: {}", e);
            std::process::exit(1);
        }
    };
    let native_services =
        match narou_rs::native::application::NativeAppServices::new(inventory.clone()) {
            Ok(services) => services,
            Err(e) => {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        };
    let site_updates = native_services.site_updates;
    let services = native_services.services;
    let queue =
        match narou_rs::queue::PersistentQueue::new(&root_dir.join(".narou").join("queue.yaml")) {
            Ok(queue) => Arc::new(queue),
            Err(e) => {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        };
    if runtime_profile == narou_rs::server_profile::RuntimeProfile::Server {
        // Headless/server restart: the old process may have died with jobs in
        // the persisted running section. Requeue those once (same job id) so
        // completed work is reused and duplicate ids are not created. Local
        // keeps the existing manual "resume unfinished tasks" prompt.
        match queue.activate_restorable_tasks() {
            Ok(count) if count > 0 => {
                eprintln!("Recovered {count} unfinished job(s) from the persisted queue");
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!("Error recovering persisted jobs: {error}");
                std::process::exit(1);
            }
        }
    }
    let restorable_tasks_available = Arc::new(AtomicBool::new(queue.has_restorable_tasks()));
    let restore_prompt_pending = Arc::new(AtomicBool::new(queue.restore_prompt_pending()));
    let running_jobs = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let running_child_pids = Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let cancelled_job_ids = Arc::new(parking_lot::Mutex::new(std::collections::HashSet::new()));
    let auto_update_scheduler = Arc::new(parking_lot::Mutex::new(None));
    // 外部 API (`/api/v2/jobs`) が参照するジョブの進捗・完了情報のメモリ捕捉。
    // キュー worker (子プロセスの stdout 解析) と HTTP 層で共有する。
    let job_outcomes: web::worker::JobOutcomeCapture =
        Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let job_progress: web::worker::JobProgressCapture =
        Arc::new(parking_lot::Mutex::new(HashMap::new()));
    let app_state = web::AppState {
        port: address.port,
        // 併設リスナーを切っているときは本体ポートで受ける (`/ws` は本体のルータにもある)。
        ws_port: address.ws_port.unwrap_or(address.port),
        push_server: push_server.clone(),
        services: services.clone(),
        server_security: Arc::new(parking_lot::RwLock::new(server_security)),
        bind_host: Arc::from(address.host.as_str()),
        control_token: control_token.clone(),
        ui_token: ui_token.clone(),
        ui_bootstrap_ticket: ui_bootstrap_ticket.clone(),
        ui_bootstrap_hosts: Arc::new(parking_lot::Mutex::new(std::collections::HashSet::new())),
        queue: queue.clone(),
        restore_prompt_pending: restore_prompt_pending.clone(),
        restorable_tasks_available: restorable_tasks_available.clone(),
        running_jobs: running_jobs.clone(),
        running_child_pids: running_child_pids.clone(),
        cancelled_job_ids: cancelled_job_ids.clone(),
        auto_update_scheduler: auto_update_scheduler.clone(),
        library_backup: Arc::new(web::library_backup::LibraryBackupState::new()),
        job_outcomes: job_outcomes.clone(),
        job_progress: job_progress.clone(),
    };
    let app = web::create_router(app_state.clone());
    let local_auth_required = app_state.local_ui_auth_required();
    let ws_app = address
        .ws_port
        .map(|_| web::push::create_push_router(app_state.clone()));
    let addr: SocketAddr = format!("{}:{}", address.host, address.port)
        .parse()
        .unwrap();
    let url = format!("http://{}:{}/", display_host(&address.host), address.port);
    let mut browser_url = url.clone();
    if local_auth_required {
        browser_url.push('?');
        browser_url.push_str(web::UI_AUTH_QUERY_PARAM);
        browser_url.push('=');
        browser_url.push_str(&ui_bootstrap_ticket);
    }
    if !hide_console {
        println!("{}", url);
        // Server profile is headless: never write the one-shot UI bootstrap
        // ticket (a credential URL) to stdout/journald. Local profile keeps
        // its existing first-browser instructions.
        if local_auth_required
            && runtime_profile != narou_rs::server_profile::RuntimeProfile::Server
        {
            // チケットは使う origin ごとに 1 回だけ有効。reverse proxy 経由の
            // 公開ホストで開くときにも必要なので、常に URL ごと見せる。
            println!("ブラウザで開く URL: {}", browser_url);
            if app_state.server_security.read().reverse_proxy_mode {
                println!(
                    "WARN: reverse proxy 経由の公開ホストで開く URL にも {} を付けてください (上の URL と同じチケット値)",
                    web::UI_AUTH_QUERY_PARAM
                );
            }
        }
        println!("サーバを止めるには {}", web_stop_hint(hide_console));
        println!();
    }

    if !no_browser {
        let _ = open::that(&browser_url);
    }

    let listener = bind_or_shutdown_and_retry(addr, &address.host, address.port, "HTTP").await;
    let ws_listener = match address.ws_port {
        Some(ws_port) => {
            let ws_addr: SocketAddr = format!("{}:{}", address.host, ws_port)
                .parse()
                .unwrap();
            Some(bind_or_shutdown_and_retry(ws_addr, &address.host, ws_port, "WebSocket").await)
        }
        None => None,
    };

    // Write PID file for restart recovery
    write_pid_file(&control_token, address.port, &address.host);

    #[cfg(windows)]
    if hide_console {
        web_tray::spawn_web_tray(
            control_request_host(&address.host).to_string(),
            address.port,
            control_token.clone(),
        );
    }

    let worker_tasks = web::worker::start_queue_workers(
        web::worker::QueueWorkerContext {
            root_dir: root_dir.clone(),
            queue: queue.clone(),
            push_server: push_server.clone(),
            library: services.library.clone(),
            site_updates,
            running_jobs: running_jobs.clone(),
            running_child_pids,
            cancelled_job_ids,
            job_outcomes,
            job_progress,
        },
        narou_rs::compat::load_local_setting_bool("concurrency"),
    );
    let body_repair_task = web::scheduler::start_body_repair_scheduler(
        queue.clone(), services.library.clone(), push_server.clone(),
    );
    web::scheduler::start_or_restart_auto_update_scheduler(
        services.scheduler.clone(),
        queue,
        running_jobs,
        push_server.clone(),
        &auto_update_scheduler,
    );

    // サイト定義 (webnovel/*.yaml またはオブジェクトストア) の外部変更を拾う。
    // 自分のプロセスからの保存は PUT/DELETE が即時差し替えるので、ここは
    // 「外部編集が反映されるまでの最大遅延」として 30 秒間隔で再読込する
    // (worker_entry::isolate_cache の TTL と同じ粒度)。
    let site_definitions_poll = tokio::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if !narou_rs::db::narou_root_exists() {
                continue;
            }
            if let Err(error) =
                narou_rs::native::site_definitions::install_effective_site_settings().await
            {
                tracing::warn!("サイト定義の再読み込みに失敗しました: {error}");
            }
        }
    });

    // `server-*` / `update.auto-schedule.*` / `webui.*` / `logging*` など、
    // 別プロセス (narou setting や手編集) からの設定変更を拾って再適用する。
    // 保存 API からの変更は即時反映済みなので、ここは外部変更が反映されるまでの
    // 最大遅延として 30 秒間隔でポーリングする (上のサイト定義と同じ粒度)。
    let settings_watch = watch_server_settings(app_state.clone());

    // Ruby parity: broadcast startup messages to web console
    {
        use narou_rs::termcolor::colored;
        let ver = narou_rs::version::create_version_string();
        push_server.broadcast_echo(
            &colored(&format!("Narou.rs version {}", ver), "white"),
            "stdout",
        );

        if let Ok(queue) = narou_rs::queue::PersistentQueue::with_default() {
            let count = queue.pending_count() + queue.running_count();
            if count > 0 {
                push_server.broadcast_echo(
                    &colored(
                        &format!(
                            "前回未完了のタスクが{}件見つかりました。WEB UI から再開できます。",
                            count
                        ),
                        "yellow",
                    ),
                    "stdout",
                );
            }
        }
    }

    // Graceful shutdown on SIGTERM / SIGINT so the ports are properly released
    let shutdown_signal = async {
        wait_for_shutdown_signal().await;
        narou_rs::web::health::mark_not_ready();
        eprintln!();
    };

    let ws_task = match (ws_listener, ws_app) {
        (Some(listener), Some(app)) => {
            Some(tokio::spawn(async move { axum::serve(listener, app).await }))
        }
        _ => None,
    };
    narou_rs::web::health::mark_ready();
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal)
        .await
        .unwrap();
    narou_rs::web::prepare_process_shutdown(&app_state).await;
    for worker_task in worker_tasks {
        worker_task.abort();
    }
    web::scheduler::stop_auto_update_scheduler(&auto_update_scheduler);
    if let Some(task) = ws_task {
        task.abort();
    }
    site_definitions_poll.abort();
    body_repair_task.abort();
    settings_watch.abort();
    narou_rs::web::pid_file::remove_server_pid_file();
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let Ok(mut terminate) = signal(SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        let mut interrupt = signal(SignalKind::interrupt()).ok();
        tokio::select! {
            _ = terminate.recv() => {}
            _ = async {
                if let Some(interrupt) = interrupt.as_mut() {
                    interrupt.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn fill_general_all_no_in_database() -> Result<(), String> {
    use narou_rs::platform::NovelFilter;

    let novels = narou_rs::native::novel_repository::NativeNovelRepository::new();
    let ids = novels
        .scan_ids_sync(&NovelFilter::all(), None, usize::MAX)
        .map_err(|e| e.to_string())?;
    // One metadata load for the whole library. Every single-record read
    // re-reads and re-parses the library metadata, so a per-id loop turns a
    // large library (a multi-megabyte title included) into minutes of
    // startup work before the server binds its port.
    let records = novels
        .get_many_current_sync(&ids)
        .map_err(|error| error.to_string())?;

    for (id, record) in ids.into_iter().zip(records) {
        let Some(record) = record else {
            continue;
        };
        if record.general_all_no.is_some() {
            continue;
        }
        let keys = narou_rs::platform::NovelObjectKeys::new(&record.sitename, &record.file_title, record.use_subdirectory).map_err(|error| error.to_string())?;
        let write = narou_rs::native::materialization::capture_write_for_record(&record).map_err(|error| error.to_string())?;
        narou_rs::native::materialization::block_on(async {
            let mut access = narou_rs::application::novel_access::NovelAccess::from_writer(write.clone(), "web-fill-count").await?;
            let result = async {
                let Some(bytes) = access.read()?.read_small(&keys.toc()).await? else {
                    return Ok(false);
                };
                let toc: narou_rs::downloader::TocFile = serde_yaml::from_slice(&bytes)?;
                novels.update_existing_guarded_sync(write.fence(), id, |record| {
                    if record.general_all_no.is_none() {
                        record.general_all_no = Some(toc.subtitles.len() as i64);
                    }
                    Ok(())
                })
            }.await;
            let released = access.release().await;
            result.and_then(|value| released.map(|_| value))
        }).map_err(|error| error.to_string())?;
    }

    Ok(())
}


fn resolve_web_address(user_port: Option<u16>) -> Result<WebAddress, String> {
    let inventory = Inventory::with_default_root().map_err(|e| e.to_string())?;
    let mut global_setting: HashMap<String, Value> =
        settings_store::load_with_inventory(&inventory, SettingScope::Global).unwrap_or_default();
    let host = normalize_bind_host(
        narou_rs::server_profile::bind_host_override()
            .or_else(|| yaml_string(global_setting.get("server-bind"))),
    );
    let environment_port = narou_rs::server_profile::port_override().map_err(|e| e.to_string())?;
    let port = if let Some(port) = user_port {
        port
    } else if let Some(port) = environment_port {
        port
    } else if let Some(port) = yaml_u16(global_setting.get("server-port")) {
        port
    } else {
        let port = find_available_web_port(&host)?;
        global_setting.insert("server-port".to_string(), Value::Number(Number::from(port)));
        settings_store::save_with_inventory(&inventory, SettingScope::Global, &global_setting)
            .map_err(|e| e.to_string())?;
        port
    };
    // `server-ws-port`: 未設定は従来どおり server-port + 1。0 を指定すると
    // 併設リスナーを作らない (本体ポートの `/ws` で受ける)。SORAHOST のように
    // 前段が port + 1 を使うプラットフォーム向け。
    let configured_ws_port = narou_rs::server_profile::ws_port_override()
        .map_err(|e| e.to_string())?
        .or_else(|| yaml_u16(global_setting.get("server-ws-port")));
    let ws_port = match configured_ws_port {
        Some(0) => None,
        Some(value) => Some(value),
        None if narou_rs::server_profile::is_server() => None,
        None => Some(
            port.checked_add(1)
                .ok_or_else(|| "server-port + 1 が不正な値になります".to_string())?,
        ),
    };
    Ok(WebAddress {
        host,
        port,
        ws_port,
    })
}

async fn bind_or_shutdown_and_retry(
    addr: SocketAddr,
    host: &str,
    port: u16,
    label: &str,
) -> tokio::net::TcpListener {
    // First attempt: bind with SO_REUSEADDR (matching Ruby/WEBrick behavior).
    // On Windows this succeeds even when the old process still holds the port.
    // On Unix this handles TIME_WAIT but NOT an active listener.
    match create_reusable_listener(addr) {
        Ok(l) => return l,
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            // Active listener exists (Unix) — try cleanup
            try_shutdown_via_http(host, port);
            try_kill_via_pid_file(port);
        }
        Err(e) => {
            eprintln!("{} サーバの起動に失敗しました: {}", label, e);
            std::process::exit(1);
        }
    }

    // Retry after cleanup
    match create_reusable_listener(addr) {
        Ok(l) => l,
        Err(_) => {
            eprintln!(
                "ポート {} は既に使用されています。\n\
                 既にサーバが起動していませんか？\n\
                 別のポートを指定するには --port オプションを使ってください。",
                port
            );
            std::process::exit(1);
        }
    }
}

/// Create a TCP listener with SO_REUSEADDR set, matching Ruby/WEBrick behaviour.
/// This allows rebinding a port that is in TIME_WAIT (all platforms) or still
/// held by a lingering old process (Windows).
fn create_reusable_listener(addr: SocketAddr) -> io::Result<tokio::net::TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};

    let domain = if addr.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    socket.listen(1024)?;

    let std_listener: std::net::TcpListener = socket.into();
    tokio::net::TcpListener::from_std(std_listener)
}

// --- PID file management ---

/// PID ファイルに書く内容。
///
/// 形式は `<pid> <control_token> <port> <host>`。
/// port / host も同じファイルに書く。
/// サーバは自分が実際に待ち受けているポートとホストを書くので、
/// CLI 側は `server-port` 設定に依存せず稼働中のサーバへ到達できる
/// (`--port` で起動したときの取りこぼしを防ぐ)。
fn write_pid_file(control_token: &str, port: u16, host: &str) {
    if let Some(path) = narou_rs::web::pid_file::server_pid_file_path() {
        let _ = write_private_file(
            &path,
            &format!(
                "{} {} {} {}",
                std::process::id(),
                control_token,
                port,
                host
            ),
        );
    }
}

/// 起動プロセスだけが読めるファイルを書く (Unix は 0600、Windows は
/// ユーザープロファイルの ACL を継承)。`.narou/` 配下の秘密情報に使う。
fn write_private_file(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write as _;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// loopback ブラウザ UI 用トークンを読む/作る。
///
/// サーバ再起動やセルフアップデート後もブラウザの Cookie を維持できるよう、
/// `.narou/ui_token` に永続化する。既存ファイルが壊れている場合だけ作り直す。
fn load_or_create_ui_token(root: &std::path::Path) -> std::io::Result<String> {
    let path = root.join(".narou").join("ui_token");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let token = text.trim();
        if token.len() >= 32 && token.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Ok(token.to_ascii_lowercase());
        }
    }
    let token = generate_control_token();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(mut file) => {
            use std::io::Write as _;
            file.write_all(token.as_bytes())?;
            drop(file);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            Ok(token)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let text = std::fs::read_to_string(&path)?;
            let existing = text.trim();
            if existing.len() >= 32 && existing.chars().all(|ch| ch.is_ascii_hexdigit()) {
                Ok(existing.to_ascii_lowercase())
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("{} が不正です", path.display()),
                ))
            }
        }
        Err(error) => Err(error),
    }
}

fn read_pid_file() -> Option<(u32, Option<String>)> {
    let path = narou_rs::web::pid_file::server_pid_file_path()?;
    let content = std::fs::read_to_string(&path).ok()?;
    let mut parts = content.split_whitespace();
    let pid = parts.next()?.trim().parse().ok()?;
    let token = parts.next().map(ToString::to_string);
    Some((pid, token))
}

/// PID ファイルから待ち受けポートとホストを読む。
///
/// 旧形式 (`<pid> <token>` だけ) なら `None` を返す。
fn read_pid_file_endpoint() -> Option<(u16, String)> {
    let path = narou_rs::web::pid_file::server_pid_file_path()?;
    let content = std::fs::read_to_string(&path).ok()?;
    let mut parts = content.split_whitespace();
    let _pid = parts.next()?;
    let _token = parts.next();
    let port = parts.next()?.parse::<u16>().ok()?;
    let host = parts.next().unwrap_or("127.0.0.1").to_string();
    Some((port, host))
}

// --- Shutdown strategies ---

/// Best-effort HTTP shutdown of a running narou server.
/// May fail if the server is in graceful-shutdown mode (Ctrl+C already pressed).
fn try_shutdown_via_http(host: &str, port: u16) {
    use std::net::TcpStream;

    let request_host = control_request_host(host);
    let control_token = read_pid_file().and_then(|(_, token)| token);

    eprintln!(
        "ポート {} で稼働中のサーバへシャットダウンを要求しています...",
        port
    );

    if !send_control_request(host, port, control_token.as_deref(), "/api/shutdown") {
        return;
    }

    // Brief wait for the old server to exit
    let addr: SocketAddr = match format!("{}:{}", request_host, port).parse() {
        Ok(a) => a,
        Err(_) => return,
    };
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(250));
        if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_err() {
            return;
        }
    }
}

fn control_request_host(host: &str) -> &str {
    match host {
        "0.0.0.0" => "127.0.0.1",
        "::" => "::1",
        _ => host,
    }
}

/// 稼働中のサーバへ `server-*` 設定の再適用を求める。
///
/// `narou setting` で許可ホストや WebSocket の Origin 許可リストを変えた
/// とき、サーバ側は 30 秒のポーリングで拾うので、その間だけ変更が反映され
/// ない。CLI 側から再適用の API を呼ぶと即座に反映される。
///
/// サーバが動いていない場合は何もしない (設定の保存自体には影響しない)。
pub(crate) fn notify_running_server_to_reload_security() -> bool {
    let Some((_, token)) = read_pid_file() else {
        return false;
    };
    // 待ち受けポートとホストはサーバ自身が PID ファイルに記録している。
    // `server-port` 設定は `--port` で起動したときは反映されないため、
    // ここでは PID ファイルの値を優先する (旧形式なら設定へ戻る)。
    let (port, host) = match read_pid_file_endpoint() {
        Some((port, host)) => (port, host),
        None => {
            let Ok(global_setting) = settings_store::load(SettingScope::Global) else {
                return false;
            };
            let Some(port) = global_setting
                .get("server-port")
                .and_then(|value| value.as_u64())
                .and_then(|port| u16::try_from(port).ok())
            else {
                return false;
            };
            let host = yaml_string(global_setting.get("server-bind"))
                .unwrap_or_else(|| "127.0.0.1".to_string());
            (port, host)
        }
    };
    send_control_request(
        &host,
        port,
        token.as_deref(),
        "/api/server_security/reload",
    )
}

pub(crate) fn send_control_request(
    host: &str,
    port: u16,
    control_token: Option<&str>,
    endpoint: &str,
) -> bool {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let request_host = control_request_host(host);
    let display = if request_host == "127.0.0.1" {
        "localhost"
    } else {
        request_host
    };
    let addr: SocketAddr = match format!("{}:{}", request_host, port).parse() {
        Ok(a) => a,
        Err(_) => return false,
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return false;
    };

    let control_header = control_token
        .map(|token| format!("{}: {}\r\n", narou_rs::web::INTERNAL_CONTROL_HEADER, token))
        .unwrap_or_default();
    let request = format!(
        "POST {} HTTP/1.1\r\n\
         Host: {}:{}\r\n\
         Content-Type: application/json\r\n\
         {}\
         Content-Length: 2\r\n\
         Connection: close\r\n\r\n\
         {{}}",
        endpoint, display, port, control_header
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }

    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 512];
    let _ = stream.read(&mut buf);
    true
}

/// Best-effort kill of the old server process via PID file.
fn try_kill_via_pid_file(port: u16) {
    let Some((pid, _)) = read_pid_file() else {
        return;
    };

    if pid == std::process::id() {
        return;
    }

    eprintln!(
        "PIDファイルから前回のサーバプロセス (PID: {}) を終了しています...",
        pid
    );

    let _ = narou_rs::compat::terminate_process(pid);

    // Wait for the process to die and port to free, regardless of kill exit code
    let addr: SocketAddr = match format!("127.0.0.1:{}", port).parse() {
        Ok(a) => a,
        Err(_) => return,
    };
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(250));
        if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_err() {
            return;
        }
    }
}

// `server-*` 系の導出値は `narou_rs::web::server_security::ServerSecurity` が
// `global_setting` から再計算する。起動時と同じ関数を、保存 API フックと
// `watch_server_settings` のポーリングからも呼び、稼働中の再適用を可能にする。

#[cfg(test)]
fn is_wildcard_bind_host(host: &str) -> bool {
    matches!(host, "0.0.0.0" | "::")
}

fn requires_basic_auth_for_bind(host: &str) -> bool {
    !matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn generate_control_token() -> String {
    let mut token = [0u8; 16];
    getrandom::fill(&mut token).expect("failed to generate control token");
    hex::encode(token)
}

fn confirm_first_web_boot(no_browser: bool, hide_console: bool) -> Result<bool, String> {
    let inventory = Inventory::with_default_root().map_err(|e| e.to_string())?;
    let mut server_setting: HashMap<String, Value> = inventory
        .load("server_setting", InventoryScope::Global)
        .unwrap_or_default();
    if !is_first_web_boot(&server_setting) {
        return Ok(false);
    }

    println!(
        "初めてサーバを起動します。ファイアウォールのアクセス許可を尋ねられた場合、許可をして下さい。"
    );
    println!(
        "また、起動したサーバを止めるには {}。",
        web_stop_hint(hide_console)
    );
    println!();
    // Server profile is headless even when launched from a terminal/container
    // wrapper that happens to attach a TTY: never block first boot on a key.
    if io::stdin().is_terminal() && !narou_rs::server_profile::is_server() {
        if no_browser {
            println!("(何かキーを押して下さい)");
        } else {
            println!("(何かキーを押して下さい。サーバ起動後ブラウザが立ち上がります)");
        }
        let mut buffer = String::new();
        let _ = io::stdin().read_line(&mut buffer);
    }

    mark_first_web_boot_done(&mut server_setting);
    inventory
        .save("server_setting", InventoryScope::Global, &server_setting)
        .map_err(|e| e.to_string())?;
    Ok(true)
}

/// `server_setting` の `already-server-boot` を読む。
///
/// narou.rb は素の文字列キー `"already-server-boot"` を読み書きするが、YAML
/// ファイルには Ruby シンボル由来の `:already-server-boot:` キーが紛れ込む
/// ことがあるため、読みは両形式を見る。
fn is_first_web_boot(server_setting: &HashMap<String, Value>) -> bool {
    let value = server_setting
        .get("already-server-boot")
        .or_else(|| server_setting.get(":already-server-boot"));
    !value
        .and_then(narou_rs::setting_core::setting_bool_value)
        .unwrap_or(false)
}

/// `already-server-boot = true` を narou.rb と同じ素の文字列キーで書く
/// (`narou.rb` は `setting["already-server-boot"]` を読む)。シンボルキー
/// 由来の `:already-server-boot:` が残っていれば消して一本化する。
fn mark_first_web_boot_done(server_setting: &mut HashMap<String, Value>) {
    server_setting.remove(":already-server-boot");
    server_setting.insert("already-server-boot".to_string(), Value::Bool(true));
}

fn find_available_web_port(host: &str) -> Result<u16, String> {
    let range_start = 4000u16;
    let range_len = 61000u16;
    let seed = chrono::Utc::now().timestamp_subsec_nanos() as u16;
    for offset in 0..range_len {
        let port = range_start + ((seed.wrapping_add(offset)) % range_len);
        if port == u16::MAX {
            continue;
        }
        if can_bind(host, port) && can_bind(host, port + 1) {
            return Ok(port);
        }
    }
    Err("使用可能な server-port を確保できませんでした".to_string())
}

fn can_bind(host: &str, port: u16) -> bool {
    std::net::TcpListener::bind((host, port)).is_ok()
}

fn normalize_bind_host(bind: Option<String>) -> String {
    match bind.as_deref() {
        Some("localhost") => "127.0.0.1".to_string(),
        Some(value) if !value.trim().is_empty() => value.trim().to_string(),
        _ => "127.0.0.1".to_string(),
    }
}

fn display_host(host: &str) -> &str {
    if host == "127.0.0.1" {
        "localhost"
    } else {
        host
    }
}

fn web_stop_hint(hide_console: bool) -> &'static str {
    #[cfg(windows)]
    if hide_console {
        return "タスクトレイのアイコンを右クリックして「終了」または「再起動」を選んで下さい";
    }

    #[cfg(not(windows))]
    let _ = hide_console;

    "コンソール上で Ctrl+C を入力して下さい"
}

fn yaml_string(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(Value::Bool(b)) => Some(b.to_string()),
        _ => None,
    }
}

fn yaml_u16(value: Option<&Value>) -> Option<u16> {
    match value {
        Some(Value::Number(n)) => n.as_u64().and_then(|v| u16::try_from(v).ok()),
        Some(Value::String(s)) => s.parse::<u16>().ok(),
        _ => None,
    }
}

/// Polls `local_setting` / `global_setting` for changes made outside this
/// process (`narou setting`, manual YAML edits, other tools) and re-applies
/// the affected runtime state:
///
/// - `server-*` 系 (`server-basic-auth.*` / `server-add-accepted-hosts` /
///   `server-ws-add-accepted-domains` / `server-reverse-proxy.enable`) →
///   `AppState::reload_server_security`
/// - `update.auto-schedule(.enable/.timezone)` → 自動更新スケジューラの再起動
/// - `webui.*` / `concurrency` → `webui.config.reload` をブラウザへ broadcast
/// - `logging*` / `concurrency` (ログ分割) → `logger::init` で状態を再構築
///
/// 保存 API からの変更は `save_global_settings` が即時反映するため、この
/// ポーリングは「外部編集が反映されるまでの最大遅延」を決めるだけ。
fn watch_server_settings(state: narou_rs::web::AppState) -> tokio::task::JoinHandle<()> {
    fn signature(
        settings: &HashMap<String, Value>,
        names: &[&str],
    ) -> Vec<(String, Value)> {
        names
            .iter()
            .map(|name| (name.to_string(), settings.get(*name).cloned().unwrap_or(Value::Null)))
            .collect()
    }

    const AUTO_SCHEDULE_NAMES: &[&str] = &[
        "update.auto-schedule.enable",
        "update.auto-schedule",
        "update.auto-schedule.timezone",
    ];
    const LOGGING_NAMES: &[&str] = &[
        "logging",
        "logging.format-filename",
        "logging.format-timestamp",
        "concurrency",
    ];
    /// 起動時に組んだストア (NativeStore / SqliteObjectStore / SplitStore) を
    /// 組み替えないと反映できない設定。値をその場で差し替えると、CLI の
    /// 子プロセス (新しい設定を読む) と常駐 Web (古いストア) が別の保存先を
    /// 指すため、ここでは変更を検知して再起動を要求するだけにする。
    /// 判定対象と文言は `SettingsEffect::StorageRestartRequired` と共有する。
    const STORAGE_NAMES: &[&str] = narou_rs::native::application::STORAGE_RESTART_SETTING_NAMES;

    tokio::spawn(async move {
        let mut last_auto_schedule: Option<Vec<(String, Value)>> = None;
        let mut last_webui: Option<Vec<(String, Value)>> = None;
        let mut last_logging: Option<Vec<(String, Value)>> = None;
        let mut last_storage: Option<Vec<(String, Value)>> = None;
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if !narou_rs::db::narou_root_exists() {
                continue;
            }

            // global: server-* セキュリティ設定。load が失敗した tick は
            // 既存の値を維持する (一時的な読み取り失敗で締め出さない)。
            match narou_rs::web::server_security::ServerSecurity::load(&state.bind_host) {
                Ok(security) => {
                    if *state.server_security.read() != security {
                        state.apply_server_security(&security);
                        state
                            .push_server
                            .broadcast_echo("サーバー設定を再適用しました", "stdout");
                    }
                }
                Err(error) => {
                    tracing::warn!("サーバー設定の再読み込みに失敗しました: {error}");
                }
            }

            let local = settings_store::load(SettingScope::Local).unwrap_or_default();

            let auto_schedule = signature(&local, AUTO_SCHEDULE_NAMES);
            if last_auto_schedule.as_ref() == Some(&auto_schedule) {
                // unchanged
            } else {
                let first = last_auto_schedule.replace(auto_schedule).is_none();
                if !first {
                    let started = narou_rs::web::scheduler::start_or_restart_auto_update_scheduler(
                        state.services.scheduler.clone(),
                        state.queue.clone(),
                        state.running_jobs.clone(),
                        state.push_server.clone(),
                        &state.auto_update_scheduler,
                    );
                    let message = if started {
                        "自動アップデートスケジューラーを更新しました"
                    } else {
                        "自動アップデートスケジューラーを停止しました"
                    };
                    state.push_server.broadcast_echo(message, "stdout");
                }
            }

            let webui = signature(&local, narou_rs::application::LIVE_WEBUI_CONFIG_NAMES);
            if last_webui.as_ref() == Some(&webui) {
                // unchanged
            } else {
                let first = last_webui.replace(webui).is_none();
                if !first {
                    state.push_server.broadcast_event("webui.config.reload", "");
                }
            }

            let logging = signature(&local, LOGGING_NAMES);
            if last_logging.as_ref() == Some(&logging) {
                // unchanged
            } else {
                let first = last_logging.replace(logging).is_none();
                if !first {
                    // 設定変更で LoggerState を再構築する。ロガーは lib 側
                    // (`narou_rs::logger`) を bin と共有しているので 1 回で足りる。
                    crate::logger::init();
                }
            }

            let storage = signature(&local, STORAGE_NAMES);
            if last_storage.as_ref() == Some(&storage) {
                // unchanged
            } else {
                let first = last_storage.replace(storage).is_none();
                if !first {
                    // 常駐ストアを組み替えられないため、保存先の構成変更は
                    // ストレージモード切替と同じ再起動経路に乗せる
                    // (CLI の子プロセスだけ新設定を読み続ける混在を防ぐ)。
                    let note = narou_rs::native::application::STORAGE_RESTART_REQUIRED_NOTE;
                    match narou_rs::web::jobs::schedule_server_reboot(state.clone()).await {
                        Ok(()) => {
                            state.push_server.broadcast_event("reboot", "");
                            state.push_server.broadcast_echo(note, "yellow");
                        }
                        Err(error) => {
                            state.push_server.broadcast_echo(
                                &format!(
                                    "{note} (自動再起動に失敗したので手動で再起動して下さい: {error})"
                                ),
                                "yellow",
                            );
                        }
                    }
                }
            }
        }
    })
}


#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_yaml::Value;

    use super::{
        control_request_host, display_host, generate_control_token, is_wildcard_bind_host,
        normalize_bind_host, requires_basic_auth_for_bind,
    };

    #[test]
    fn first_boot_reads_both_key_forms() {
        // narou.rb は素の文字列キー、紛れ込んだ YAML にはシンボルキー由来の
        // `:already-server-boot` もある。どちらも「起動済み」として読む。
        let mut settings = HashMap::new();
        assert!(super::is_first_web_boot(&settings));
        settings.insert("already-server-boot".to_string(), Value::Bool(true));
        assert!(!super::is_first_web_boot(&settings));

        let mut symbol_only = HashMap::new();
        symbol_only.insert(":already-server-boot".to_string(), Value::Bool(true));
        assert!(!super::is_first_web_boot(&symbol_only));

        let mut symbol_false = HashMap::new();
        symbol_false.insert(":already-server-boot".to_string(), Value::Bool(false));
        assert!(super::is_first_web_boot(&symbol_false));
    }

    #[test]
    fn first_boot_write_uses_plain_key_and_drops_symbol_key() {
        // 書き込みは narou.rb が読む素のキー一本に揃える。
        let mut settings = HashMap::new();
        settings.insert(":already-server-boot".to_string(), Value::Bool(false));
        super::mark_first_web_boot_done(&mut settings);
        assert_eq!(
            settings.get("already-server-boot"),
            Some(&Value::Bool(true))
        );
        assert!(!settings.contains_key(":already-server-boot"));
    }

    #[test]
    fn normalize_bind_host_defaults_to_loopback() {
        assert_eq!(normalize_bind_host(None), "127.0.0.1");
        assert_eq!(
            normalize_bind_host(Some("localhost".to_string())),
            "127.0.0.1"
        );
    }

    #[test]
    fn display_host_prefers_localhost_alias() {
        assert_eq!(display_host("127.0.0.1"), "localhost");
        assert_eq!(display_host("0.0.0.0"), "0.0.0.0");
    }


    #[test]
    fn wildcard_bind_hosts_require_explicit_auth() {
        assert!(is_wildcard_bind_host("0.0.0.0"));
        assert!(requires_basic_auth_for_bind("0.0.0.0"));
        assert!(!requires_basic_auth_for_bind("127.0.0.1"));
    }


    #[test]
    fn control_token_generation_is_non_empty() {
        let token = generate_control_token();
        assert_eq!(token.len(), 32);
        assert!(token.chars().all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn wildcard_bind_control_requests_use_loopback() {
        assert_eq!(control_request_host("0.0.0.0"), "127.0.0.1");
        assert_eq!(control_request_host("::"), "::1");
        assert_eq!(control_request_host("127.0.0.1"), "127.0.0.1");
    }

    #[test]
    fn ui_token_file_is_stable_and_private() {
        // Other tests change the process-wide cwd, so anchor the artifact
        // directory to the manifest instead of the current directory.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("web-ui-token-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let first = super::load_or_create_ui_token(&root).unwrap();
        let second = super::load_or_create_ui_token(&root).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.len(), 32);
        assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert!(root.join(".narou").join("ui_token").is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(root.join(".narou").join("ui_token"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
