//! `POST /api/shutdown` で終了したとき `.narou/server.pid` が削除されることの
//! 回帰テスト。
//!
//! 以前は `api_shutdown` が `std::process::exit` で即終了するため、メイン
//! フローの `remove_server_pid_file` (Ctrl+C 終了時に走る) に到達せず、
//! pid ファイルが残った。残ったファイルのトークンは次に起動したサーバと
//! 食い違うため、CLI や連携ソフトが古いトークンで認証失敗する原因になった。
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

fn narou_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_narou_rs"))
}

fn post_shutdown(port: u16, token: &str) -> u16 {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("サーバへ接続できる");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("読み込みタイムアウトを設定できる");
    let body = "{}";
    let request = format!(
        "POST /api/shutdown HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
         Content-Type: application/json\r\nx-narou-internal-token: {token}\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(request.as_bytes())
        .expect("リクエストを送信できる");
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0)
}

#[test]
fn api_shutdown_removes_server_pid_file() {
    let temp = tempfile::tempdir().unwrap();
    let library = temp.path().join("library");
    let home = temp.path().join("home");
    std::fs::create_dir_all(library.join(".narou")).unwrap();
    std::fs::create_dir_all(home.join(".narousetting")).unwrap();
    // ws 側に別リスナーを作らせない。
    std::fs::write(
        home.join(".narousetting/global_setting.yaml"),
        "server-ws-port: 0\n",
    )
    .unwrap();

    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("ポートを取れる");
        listener.local_addr().unwrap().port()
    };

    let server_log_path = temp.path().join("server.log");
    let server_log = std::fs::File::create(&server_log_path).unwrap();
    let mut server = Command::new(narou_binary())
        .args(["web", "--port", &port.to_string(), "--no-browser"])
        .current_dir(&library)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::from(server_log.try_clone().unwrap()))
        .stderr(Stdio::from(server_log))
        .spawn()
        .expect("サーバを起動できる");

    let pid_path = library.join(".narou/server.pid");
    let result = std::panic::catch_unwind(|| {
        // 起動して pid ファイルが書かれるまで待つ。
        let mut token = None;
        for _ in 0..80 {
            std::thread::sleep(Duration::from_millis(250));
            if let Ok(content) = std::fs::read_to_string(&pid_path) {
                if let Some(value) = content.split_whitespace().nth(1) {
                    token = Some(value.to_string());
                    break;
                }
            }
        }
        let token = token.unwrap_or_else(|| {
            panic!(
                "サーバが pid ファイルを書かなかった:\n{}",
                std::fs::read_to_string(&server_log_path).unwrap_or_default()
            )
        });

        // 制御トークンで shutdown を呼ぶ。
        assert_eq!(
            post_shutdown(port, &token),
            200,
            "shutdown API が 200 を返さなかった"
        );

        // プロセスの終了を待つ。
        for _ in 0..80 {
            std::thread::sleep(Duration::from_millis(250));
            if TcpStream::connect(("127.0.0.1", port)).is_err() {
                break;
            }
        }

        // 正常終了なら pid ファイルは残らない。
        assert!(
            !pid_path.exists(),
            "api_shutdown 後も server.pid が残っている"
        );
    });

    let _ = server.kill();
    let _ = server.wait();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}
