//! コンパイル時にバイナリへ埋め込んだ `webnovel/*.yaml`。
//!
//! 実行ファイル隣の `webnovel/` は利用者が編集でき、旧版のまま残ることも、
//! ライブラリ直下に置いた実行ファイルでは利用者定義そのものであることもある。
//! 版ゲートの基準がその可変ファイルに依存しないよう、配布時の定義はここから
//! 読み、利用者側の定義は `effective_runtime` / ローダーが上から重ねる。

include!(concat!(env!("OUT_DIR"), "/bundled_sites.rs"));

/// 同梱定義の `(ファイル名, YAML)` 一覧（ファイル名昇順）。
pub fn bundled_site_yaml() -> &'static [(&'static str, &'static str)] {
    BUNDLED_SITE_YAML
}
