//! Issue #75: a failed first-time download in SQLite compatibility mode must
//! not leave CLI or Web startup stuck on an abandoned creation reservation.

use narou_rs::application::novel_access::NovelWriteGuard;
use narou_rs::native::novel_repository::NativeNovelRepository;
use narou_rs::native::object_store::NativeStores;
use narou_rs::platform::{NovelObjectKeys, NovelRepository};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn seed_abandoned_creation(
    runtime: &tokio::runtime::Runtime,
    repository: &NativeNovelRepository,
    file_title: &str,
) -> (i64, i64) {
    runtime.block_on(async {
        let stores = NativeStores::for_current_root().unwrap();
        let reservation = repository.allocate_id().await.unwrap();
        let (id, generation) = (reservation.id().0, reservation.generation());
        let keys = NovelObjectKeys::new("Example", file_title, false).unwrap();
        let toc_url = format!("https://example.com/{file_title}/");
        let mut write = NovelWriteGuard::capture_for(&stores.objects, Some(&stores.assets), &keys)
            .await.unwrap();
        write.retain_reservation(&reservation).unwrap();
        repository.reserve_create(write.fence(), &reservation, &toc_url).await.unwrap();
        write.write_small(&keys.toc(), b"partial toc".to_vec()).await.unwrap();
        // Leave the durable owner behind as a terminated download would.
        drop(reservation);
        drop(write);
        (id, generation)
    })
}

fn assert_recovered(root: &std::path::Path, id: i64, generation: i64, diagnostics: &str) {
    let conn = rusqlite::Connection::open(root.join(".narou/db.sqlite")).unwrap();
    let available: i64 = conn.query_row(
        "SELECT available FROM novel_id_reservations WHERE id=?1 AND generation=?2",
        (id, generation), |row| row.get(0),
    ).unwrap();
    assert_eq!(available, 1, "startup must return the abandoned generation to the pool: {diagnostics}");
    let liveness: i64 = conn.query_row(
        "SELECT COUNT(*) FROM native_id_liveness WHERE allocator='sqlite' AND novel_id=?1",
        [id], |row| row.get(0),
    ).unwrap();
    assert_eq!(liveness, 0, "startup must clear the abandoned creation owner: {diagnostics}");
    let claims: i64 = conn.query_row(
        "SELECT COUNT(*) FROM native_transfer_target_claims WHERE owner_kind='ordinary' AND novel_id=?1",
        [id], |row| row.get(0),
    ).unwrap();
    assert_eq!(claims, 0, "startup must release the abandoned namespace claim: {diagnostics}");
}

#[test]
fn cli_and_web_startup_recover_abandoned_sqlite_compat_creation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir(root.join(".narou")).unwrap();
    std::fs::write(root.join(".narou/storage-backend"), "sqlite").unwrap();
    std::fs::write(root.join(".narou/local_setting.yaml"), "narou-compat: true\n").unwrap();
    // This test binary has a single test, so the process-wide cwd/global DB
    // fixture cannot race another case inside it.
    std::env::set_current_dir(root).unwrap();
    unsafe {
        std::env::remove_var("NAROU_RS_LEGACY_YAML");
        std::env::remove_var("NAROU_RS_RESTART_CWD");
    }
    narou_rs::db::init_database().unwrap();
    let state = narou_rs::native::sqlite::state::active_for(&root.join(".narou")).unwrap();
    assert!(state.compat_now(), "fixture must exercise SQLite compatibility mode");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let repository = NativeNovelRepository::new();

    let (list_id, list_generation) = seed_abandoned_creation(&runtime, &repository, "abandoned-cli");
    let output = Command::new(env!("CARGO_BIN_EXE_narou_rs"))
        .arg("list")
        .current_dir(root)
        .env("USERPROFILE", root)
        .env("HOME", root)
        .env_remove("NAROU_RS_LEGACY_YAML")
        .env_remove("NAROU_RS_RESTART_CWD")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "list failed: stdout={stdout}\nstderr={stderr}");
    assert!(!stderr.contains("Error recovering removals"), "{stderr}");
    assert_recovered(root, list_id, list_generation, &format!("list: {stderr}"));

    let (web_id, web_generation) = seed_abandoned_creation(&runtime, &repository, "abandoned-web");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let stdout_log = root.join("web-test-stdout.log");
    let stderr_log = root.join("web-test-stderr.log");
    let mut web = Command::new(env!("CARGO_BIN_EXE_narou_rs"))
        .args(["web", "--port", &port.to_string(), "--no-browser"])
        .current_dir(root)
        .env("USERPROFILE", root)
        .env("HOME", root)
        .env_remove("NAROU_RS_LEGACY_YAML")
        .env_remove("NAROU_RS_RESTART_CWD")
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&stdout_log).unwrap())
        .stderr(std::fs::File::create(&stderr_log).unwrap())
        .spawn()
        .unwrap();
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut ready = false;
    let mut early_exit = None;
    while Instant::now() < deadline {
        if let Some(status) = web.try_wait().unwrap() {
            early_exit = Some(status);
            break;
        }
        if std::net::TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_ok() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if ready {
        web.kill().unwrap();
        web.wait().unwrap();
    } else {
        if early_exit.is_none() {
            let _ = web.kill();
        }
        let _ = web.wait();
    }
    let web_stdout = std::fs::read_to_string(&stdout_log).unwrap_or_default();
    let web_stderr = std::fs::read_to_string(&stderr_log).unwrap_or_default();
    if !ready {
        panic!("web did not start (status={early_exit:?}): stdout={web_stdout}\nstderr={web_stderr}");
    }
    assert!(!web_stderr.contains("Error recovering removals") && !web_stderr.contains("Error recovering ordinary library operations"),
        "web must recover before serving: stdout={web_stdout}\nstderr={web_stderr}");
    assert_recovered(root, web_id, web_generation, &format!("web: {web_stderr}"));
}
