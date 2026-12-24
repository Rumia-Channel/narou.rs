//! `narou epub-order` — EPUB 出力時の話順だけを保存・表示・解除する。
//!
//! 保存するのは「元の位置 (1 始まり) の並べ替え」だけで、取得した目次
//! (source) の順序は変えない。新しく取得された話はカスタム順の末尾へ
//! 自動で追加される。バーチャル小説 (vs_<ID>) では全メンバーの話を
//! まとめて 1 つの並びとして扱う。実際の並び替え判定・永続化は
//! `application::epub_order` が一貫して担う (Web API と同じ契約)。

use std::sync::Arc;

use narou_rs::application::ApplicationError;
use narou_rs::application::epub_order::{EpubOrderRequest, EpubOrderView};
use narou_rs::db;
use narou_rs::db::inventory::Inventory;
use narou_rs::error::{NarouError, Result};

/// `narou epub-order <target> [<order>] [--reset]`。
///
/// `order` は元位置 (1 始まり) のカンマ区切り列挙。`order` と `--reset`
/// の両方を省略すると現在の並びを表示する。更新は現在のリビジョンを
/// 付けて楽観排他する (ずれていればサービス側が競合エラーを返す)。
pub async fn cmd_epub_order(target: &str, order: Option<&str>, reset: bool) -> Result<()> {
    db::init_database()?;
    let id = super::resolve_target_to_id(target)?
        .ok_or_else(|| NarouError::Database(format!("作品が見つかりません: {target}")))?;
    let inventory = Inventory::with_default_root()?;
    let services =
        narou_rs::native::application::NativeAppServices::new(Arc::new(inventory))?.services;

    // 表示と更新で同じリビジョン取得を使う。更新系は必ず「読んだ並び」へ
    // 対する差分なので、現在のリビジョンを送って競合を検知させる。
    let current = services.epub_order(id, None).await.map_err(app_error)?;
    if reset {
        let updated = services
            .epub_order(
                id,
                Some(EpubOrderRequest {
                    revision: current.revision.clone(),
                    order: None,
                    reset: true,
                }),
            )
            .await
            .map_err(app_error)?;
        println!("{} の EPUB 話順を取得順に戻しました", updated.title);
        display(&updated);
        return Ok(());
    }
    match order {
        None => display(&current),
        Some(order) => {
            let positions = parse_order(order)?;
            let updated = services
                .epub_order(
                    id,
                    Some(EpubOrderRequest {
                        revision: current.revision,
                        order: Some(positions),
                        reset: false,
                    }),
                )
                .await
                .map_err(app_error)?;
            println!("{} の EPUB 話順を変更しました", updated.title);
            display(&updated);
        }
    }
    Ok(())
}

fn parse_order(order: &str) -> Result<Vec<usize>> {
    let positions: Vec<usize> = order
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.parse::<usize>()
                .map_err(|_| NarouError::InvalidTarget(format!("順序が不正です: {part}")))
        })
        .collect::<Result<Vec<_>>>()?;
    if positions.is_empty() {
        return Err(NarouError::InvalidTarget(
            "順序が指定されていません".to_string(),
        ));
    }
    Ok(positions)
}

fn display(view: &EpubOrderView) {
    println!("{}  全{}件", view.title, view.episodes.len());
    println!(
        "EPUB 話順: {}",
        if view.custom {
            "カスタム"
        } else {
            "取得順 (既定)"
        }
    );
    // メンバーが複数いる (バーチャル小説) ときだけ出自を併記する。
    let member_ids: std::collections::BTreeSet<i64> = view
        .episodes
        .iter()
        .map(|episode| episode.member_id)
        .collect();
    let multiple_members = member_ids.len() > 1;
    for (display_index, episode) in view.episodes.iter().enumerate() {
        let chapter = if episode.chapter.is_empty() {
            String::new()
        } else {
            format!("{} ", episode.chapter)
        };
        let member = if multiple_members {
            format!(" (ID:{} {})", episode.member_id, episode.member_title)
        } else {
            String::new()
        };
        println!(
            "  {:>3}. [元 {:>3}] {}{}{}",
            display_index + 1,
            episode.position,
            chapter,
            episode.subtitle.trim_end(),
            member,
        );
    }
}

fn app_error(error: ApplicationError) -> NarouError {
    match error {
        ApplicationError::NotFound(message) => NarouError::NotFound(message),
        ApplicationError::InvalidRequest(message) => NarouError::InvalidTarget(message),
        ApplicationError::Conflict(message) | ApplicationError::Platform(message) => {
            NarouError::Platform(message)
        }
    }
}
