//! Forwards the script-provided NAROU_EPUB_BUILD_ID env var into the
//! compiled crate (read back with option_env! in lib.rs) and asks cargo to
//! rerun this script when the variable changes, so a stale artifact can
//! never silently keep reporting the previous build id.

fn main() {
    println!("cargo:rerun-if-env-changed=NAROU_EPUB_BUILD_ID");
    println!("cargo:rerun-if-changed=build.rs");
    if let Ok(value) = std::env::var("NAROU_EPUB_BUILD_ID")
        && !value.is_empty()
    {
        println!("cargo:rustc-env=NAROU_EPUB_BUILD_ID={value}");
    }
}
