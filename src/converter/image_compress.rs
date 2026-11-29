//! EPUB 変換の画像圧縮オーバーライド (native / Worker 共通の設定形)。
//!
//! `convert.image-*` の解決値 → INI キー (`ImageCompress` / `JpegQuality` /
//! `ResizeW` 系) の写像をここに集約する。組み込みエンジン (Lite) の INI
//! オーバーライドと、外部 `AozoraEpub3_Lite.exe` へ渡す一時 INI、Worker の
//! `download.epub` が同じ規則を使う。Lite エンジン自体には依存しない
//! (`lite` feature 無しのビルドでも外部 Lite exe に INI を渡すため、
//! このモジュールは lite ゲートの外に置く)。

/// EPUB 変換の画像圧縮オーバーライド (native / Worker 共通の設定形)。
/// 各フィールドは INI の対応キーを上書きし、`None` は INI の値に従う。
///
/// 解決は呼び出し側 (native: local → global 設定、Worker: local 設定)
/// が [`image_compress_options_from`] で行う。
#[derive(Debug, Clone, Copy, Default)]
pub struct ImageCompressOptions {
    /// `convert.image-compress` → INI `ImageCompress`。
    pub compress: Option<bool>,
    /// `convert.image-jpeg-quality` → INI `JpegQuality`。
    pub jpeg_quality: Option<u32>,
    /// `convert.image-max-width` → INI `ResizeW` + `ResizeNumW`。
    /// `Some(0)` は ResizeW を明示的に無効化する。
    pub max_width: Option<u32>,
    /// `convert.image-max-height` → INI `ResizeH` + `ResizeNumH`。
    pub max_height: Option<u32>,
}

impl ImageCompressOptions {
    /// すべて未指定なら `None` (オーバーライド不要) を返す。
    pub fn from_parts(
        compress: Option<bool>,
        jpeg_quality: Option<u32>,
        max_width: Option<u32>,
        max_height: Option<u32>,
    ) -> Option<Self> {
        if compress.is_none() && jpeg_quality.is_none() && max_width.is_none() && max_height.is_none() {
            return None;
        }
        Some(Self { compress, jpeg_quality, max_width, max_height })
    }
}

/// 文字列の設定値を bool として解釈する (`setting_core::setting_bool_value`
/// の文字列ルールと同じ)。解釈不能は `None`。
fn parse_setting_bool_str(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// 設定値の読み出し関数から [`ImageCompressOptions`] を解決する
/// (native / Worker 共通)。`get` は local → global など呼び出し側の
/// 優先順位で値を返す。未設定・解釈不能の値は INI に従う (`None`)。
pub fn image_compress_options_from(mut get: impl FnMut(&str) -> Option<String>) -> Option<ImageCompressOptions> {
    let compress = get("convert.image-compress").and_then(|value| parse_setting_bool_str(&value));
    let jpeg_quality = get("convert.image-jpeg-quality").and_then(|value| value.trim().parse::<u32>().ok());
    let max_width = get("convert.image-max-width").and_then(|value| value.trim().parse::<u32>().ok());
    let max_height = get("convert.image-max-height").and_then(|value| value.trim().parse::<u32>().ok());
    ImageCompressOptions::from_parts(
        compress,
        jpeg_quality.map(|value| value.clamp(1, 100)),
        max_width,
        max_height,
    )
}

/// [`ImageCompressOptions`] → INI キーと値の写像 (native / Worker / 外部
/// Lite exe の INI 生成で共有する唯一の規則)。
/// `max_width` / `max_height` は `Some(0)` で Resize を明示的に無効化する。
pub fn image_compress_ini_pairs(options: &ImageCompressOptions) -> Vec<(&'static str, String)> {
    let mut pairs: Vec<(&'static str, String)> = Vec::new();
    if let Some(compress) = options.compress {
        pairs.push(("ImageCompress", if compress { "1" } else { "0" }.to_string()));
    }
    if let Some(quality) = options.jpeg_quality {
        pairs.push(("JpegQuality", quality.clamp(1, 100).to_string()));
    }
    if let Some(width) = options.max_width {
        pairs.push(("ResizeW", if width > 0 { "1" } else { "0" }.to_string()));
        pairs.push(("ResizeNumW", width.to_string()));
    }
    if let Some(height) = options.max_height {
        pairs.push(("ResizeH", if height > 0 { "1" } else { "0" }.to_string()));
        pairs.push(("ResizeNumH", height.to_string()));
    }
    pairs
}
