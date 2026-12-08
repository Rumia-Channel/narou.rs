//! `.narou/server.pid` のパス解決と削除。
//!
//! サーバと CLI が同じファイルを見る必要があるため、カレントディレクトリ
//! ではなく「narou ルート」(`.narou` のある最上位ディレクトリ) 基準で決める。
//! ライブラリ直下以外の場所から起動しても同じファイルを指す。
//!
//! 形式は `<pid> <control_token> <port> <host>`。書き込みは bin 側
//! (`commands/web.rs`) が行い、こちらはパス解決と削除だけを共有する。
//! `POST /api/shutdown` は `std::process::exit` で終わるためメインフローの
//! 後処理を通らず、終了前に個別で消す必要がある。`POST /api/reboot` では
//! 消さない: 後続プロセスが起動時に自分の pid ファイルを書き直すので、
//! 旧プロセスが消すと新しい正しいファイルを消す競合になり得る。

/// `server.pid` のパスを返す。
pub fn server_pid_file_path() -> Option<std::path::PathBuf> {
    let root = crate::logger::find_narou_root().or_else(|| std::env::current_dir().ok())?;
    Some(root.join(".narou").join("server.pid"))
}

/// `server.pid` を削除する。プロセス終了直前に呼び、残存ファイルが
/// 別サーバや CLI を古いトークンへ誘導しないようにする。
pub fn remove_server_pid_file() {
    if let Some(path) = server_pid_file_path() {
        let _ = std::fs::remove_file(&path);
    }
}
