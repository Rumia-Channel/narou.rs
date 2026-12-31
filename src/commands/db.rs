//! `narou db` — maintenance operations for the SQLite management database.
//!
//! - `verify`: run `PRAGMA integrity_check` (SQLite) / YAML re-parse (legacy)
//! - `export-yaml`: regenerate the legacy file bundle for rollback to
//!   pre-P2 versions (backward-compatibility escape hatch)
//! - `vacuum`: reclaim space after history pruning
//! - `repair-freeze`: restore freeze state from `freeze.yaml.imported-*`
//!   fragments written by builds before the freeze-state fix (issue #35)

use clap::Subcommand;

#[derive(Subcommand, Debug)]
pub enum DbAction {
    /// データベースの整合性を検証します。
    Verify,
    /// 現在の管理状態を従来互換の YAML / TXT 形式で書き出します。
    ExportYaml {
        /// 出力先フォルダ (既定: `narou-yaml-export`)。
        #[arg(long)]
        out: Option<String>,
        /// 実配置 (`.narou/*.yaml`、`~/.narousetting/global_setting.yaml`) へ書き戻し、
        /// YAML モードへ切り替えます。
        #[arg(long)]
        in_place: bool,
    },
    /// 不要な内部データを回収し、データベースファイルを最適化します。
    Vacuum,
    /// 旧ビルドが残した `freeze.yaml.imported-*` から失われた凍結状態を復旧します (解除はしません)。
    RepairFreeze {
        /// 復旧予定の内容を表示するのみで変更しません。
        #[arg(long)]
        dry_run: bool,
    },
    /// 残存する本文ファイルから目次・本文の世代不整合を修復します (対象省略時は全通常作品)。
    RepairSections {
        /// 検査対象の小説 (ID / Nコード / URL / 別名 / タイトル)。
        targets: Vec<String>,
        /// 修復予定の内容を表示するのみで変更しません。
        #[arg(long)]
        dry_run: bool,
    },
    /// Cloudflare D1 のエクスポート (SQLite / SQL ダンプ) を現在のライブラリの SQLite へ移行します。
    MigrateD1 {
        /// D1 エクスポートの SQLite ファイルまたは `wrangler d1 export` の SQL ダンプ。
        input: String,
        /// 変更内容を確認するのみで、対象ライブラリを変更しません。
        #[arg(long)]
        dry_run: bool,
        /// 移行レポート (JSON) を書き出すファイル。
        #[arg(long, value_name = "FILE")]
        report: Option<String>,
    },
}

pub fn cmd_db(action: DbAction) -> narou_rs::error::Result<()> {
    if let DbAction::MigrateD1 { input, dry_run, report } = action {
        return cmd_migrate_d1(input, dry_run, report);
    }
    // Every action operates on the live handle; this also triggers the
    // legacy import on first run.
    narou_rs::db::init_database()?;
    match action {
        DbAction::Verify => cmd_verify(),
        DbAction::ExportYaml { out, in_place } => cmd_export_yaml(out, in_place),
        DbAction::Vacuum => cmd_vacuum(),
        DbAction::RepairFreeze { dry_run } => cmd_repair_freeze(dry_run),
        DbAction::RepairSections { targets, dry_run } => cmd_repair_sections(&targets, dry_run),
        DbAction::MigrateD1 { .. } => unreachable!("handled above without opening the legacy database"),
    }
}

fn cmd_migrate_d1(
    input: String,
    dry_run: bool,
    report: Option<String>,
) -> narou_rs::error::Result<()> {
    let report_data = narou_rs::native::d1_migration::migrate_d1(
        std::path::Path::new(&input),
        dry_run,
    )?;
    if let Some(path) = report {
        let path = std::path::PathBuf::from(path);
        if let Some(parent) = path.parent() && !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
        narou_rs::native::d1_migration::write_report_file(&report_data, &path)?;
        print!("{}", report_data.render_summary());
        println!("report: {}", path.display());
    } else {
        print!("{}", report_data.render_summary());
    }
    Ok(())
}

fn cmd_verify() -> narou_rs::error::Result<()> {
    match narou_rs::db::with_database(|db| db.sqlite_integrity())? {
        Some(report) => println!("integrity: {report}"),
        None => println!("レガシー YAML モードのため整合性チェックをスキップしました"),
    }
    // Payload-level check: every objects/section_bodies row's stored CRC-32
    // must match its decompressed payload. PRAGMA integrity_check covers
    // B-tree structure, not application-level corruption.
    match narou_rs::db::with_database(|db| db.sqlite_payload_check())? {
        Some(issues) if issues.is_empty() => println!("payloads: ok"),
        Some(issues) => {
            for issue in &issues {
                println!("payloads: {issue}");
            }
            println!("payloads: {} corrupted", issues.len());
        }
        None => {}
    }
    // Freeze fragments written by older builds still hold ids the stored
    // payload may have lost (issue #35); point at the repair command.
    if let Ok(inventory) = narou_rs::db::inventory::Inventory::with_default_root() {
        let narou_dir = inventory.root_dir().join(".narou");
        let fragments =
            narou_rs::native::sqlite::freeze_repair::imported_freeze_files(&narou_dir).len();
        if fragments > 0 {
            println!(
                "freeze: 取り込み済み freeze.yaml が {fragments} 件あります（`narou db repair-freeze` で復旧できます）"
            );
        }
    }
    Ok(())
}

fn cmd_export_yaml(out: Option<String>, in_place: bool) -> narou_rs::error::Result<()> {
    let dir = narou_rs::native::sqlite::export_yaml::export_yaml(
        out.map(std::path::PathBuf::from),
        in_place,
    )?;
    if in_place {
        println!("前方互換ファイルを .narou/ に書き戻し、YAML モードへ切り替えました");
    } else {
        println!("エクスポートしました: {}", dir.display());
    }
    Ok(())
}

fn cmd_vacuum() -> narou_rs::error::Result<()> {
    #[cfg(feature = "native-runtime")]
    if !narou_rs::native::sqlite::state::legacy_yaml_active() {
        let narou_dir = narou_rs::db::inventory::Inventory::with_default_root()?
            .root_dir()
            .join(".narou");
        if let Some(state) = narou_rs::native::sqlite::state::active_for(&narou_dir) {
            let conn = state.conn();
            let mut guard = conn.lock();
            let report = narou_rs::native::sqlite::object_store::reclaim_sqlite_bloat(
                &mut guard,
                None,
                0,
            )?;
            guard
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .map_err(|error| {
                    narou_rs::error::NarouError::Database(format!("checkpoint failed: {error}"))
                })?;
            guard.execute_batch("VACUUM").map_err(|error| {
                narou_rs::error::NarouError::Database(format!("VACUUM failed: {error}"))
            })?;
            guard
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .map_err(|error| {
                    narou_rs::error::NarouError::Database(format!("checkpoint failed: {error}"))
                })?;
            drop(guard);
            if report.total() > 0 {
                println!(
                    "不要な内部データを回収しました (孤立オブジェクト: {}, ステージ: {}, チェックポイント: {}, 重複本体: {}, 残骸: {}, 本文キャッシュ: {})",
                    report.unreferenced_blobs,
                    report.stage_ledgers,
                    report.stage_checkpoints,
                    report.shadowed_objects,
                    report.internal_debris + report.verified_orphans,
                    report.section_bodies,
                );
            }
            println!("最適化しました");
            return Ok(());
        }
    }
    println!("SQLite バックエンドが無効のため、最適化は不要です");
    Ok(())
}

/// Restore freeze state that older builds scattered across
/// `freeze.yaml.imported-*` fragments (issue #35).
///
/// The stored payload is the source of truth, so the command only ever *adds*
/// the ids found in the fragments; it never unfreezes a novel. That is the
/// intended direction: the old builds could only lose frozen ids, and a novel
/// that was unfrozen on purpose can be released again with `narou freeze --off`.
fn cmd_repair_freeze(dry_run: bool) -> narou_rs::error::Result<()> {
    use narou_rs::native::sqlite::freeze_repair;

    let inventory = narou_rs::db::inventory::Inventory::with_default_root()?;
    let plan = freeze_repair::plan(&inventory)?;
    if plan.files == 0 {
        println!("freeze.yaml.imported-* が見つかりません（修復の必要はありません）");
        return Ok(());
    }
    println!("取り込み済み freeze.yaml: {} 件", plan.files);
    if plan.unreadable > 0 {
        println!("  読み取れなかったファイル: {} 件", plan.unreadable);
    }
    if plan.is_empty() {
        println!("凍結状態は最新です（修復対象なし）");
        return Ok(());
    }

    let titles = freeze_titles(&plan.missing_ids);
    if dry_run {
        println!("復旧予定: {} 件", plan.missing_ids.len());
        for (id, title) in plan.missing_ids.iter().zip(&titles) {
            println!("  {id}: {title}");
        }
        println!("--dry-run のため変更していません");
        return Ok(());
    }

    freeze_repair::apply(&inventory, &plan.missing_ids)?;
    println!("{} 件の凍結状態を復旧しました", plan.missing_ids.len());
    for (id, title) in plan.missing_ids.iter().zip(&titles) {
        println!("  {id}: {title}");
    }
    Ok(())
}

/// Repair section/TOC generation mismatches from surviving section files.
///
/// The command deliberately works through the object-store write fence rather
/// than the filesystem layout, so YAML and SQLite libraries (including
/// mirror-files=false) receive the same repair. Damaged superseded files are
/// parked below `本文/cache/`; the command never deletes the only copy.
fn cmd_repair_sections(targets: &[String], dry_run: bool) -> narou_rs::error::Result<()> {
    use narou_rs::error::NarouError;

    let mut records = Vec::new();
    if targets.is_empty() {
        records = narou_rs::db::with_database(|db| {
            let mut records = db
                .all_records()
                .values()
                .map(|record| record.as_ref().clone())
                .collect::<Vec<_>>();
            records.sort_by_key(|record| record.id);
            Ok(records)
        })?;
    } else {
        for target in targets {
            let Some(id) = super::resolve_target_to_id(target)? else {
                return Err(NarouError::InvalidTarget(format!("{target} は存在しません")));
            };
            let record = narou_rs::native::novel_repository::NativeNovelRepository::new()
                .get_current_sync(narou_rs::platform::NovelId(id))?
                .ok_or_else(|| NarouError::NotFound(format!("ID: {id}")))?;
            records.push(record);
        }
    }

    let mut scanned = 0usize;
    let mut planned = 0usize;
    let mut unresolved = 0usize;
    let mut failed = 0usize;
    let mut clean = 0usize;
    for record in records {
        if narou_rs::virtual_novel::is_virtual_record(&record) {
            continue;
        }
        scanned += 1;
        let inspection = if dry_run {
            narou_rs::native::section_repair::inspect_record(&record)
        } else {
            narou_rs::native::section_repair::repair_record(&record)
        };
        match inspection {
            Ok(report) if report.is_clean() => clean += 1,
            Ok(report) => {
                println!("ID: {} {}", record.id, record.title);
                if report.toc_missing {
                    println!("  保留: toc.yaml がないため修復できません");
                    unresolved += 1;
                }
                for plan in &report.planned {
                    planned += 1;
                    println!(
                        "  {} {}: {} / {} を使います ({})",
                        plan.index,
                        plan.subtitle,
                        plan.problem.label(),
                        plan.selected,
                        plan.reason.label(),
                    );
                    if plan.write_body {
                        println!("    本文ファイルを正規の名前・メタデータへそろえます");
                    }
                    if plan.toc_changed {
                        println!("    toc.yaml の取得世代をこの本文へ合わせます");
                    }
                    for parked in &plan.parked {
                        println!("    退避: {parked}");
                    }
                }
                for section in &report.unresolved {
                    unresolved += 1;
                    println!(
                        "  保留 {} {}: {} / {}",
                        section.index,
                        section.subtitle,
                        section.problem.label(),
                        section.reason,
                    );
                }
            }
            Err(error) => {
                failed += 1;
                println!("ID: {} {}", record.id, record.title);
                println!("  失敗: {error}");
            }
        }
    }

    if planned == 0 && unresolved == 0 && failed == 0 {
        if scanned == 0 {
            println!("検査対象の小説がありません");
        } else {
            println!("本文セクションの世代は一致しています（修復対象なし、{clean} 作品）");
        }
        return Ok(());
    }
    if dry_run {
        println!("修復予定: {planned} 件 / 保留: {unresolved} 件 / 失敗: {failed} 件");
        println!("--dry-run のため変更していません");
    } else {
        println!("修復しました: {planned} 件 / 保留: {unresolved} 件 / 失敗: {failed} 件");
    }
    if failed > 0 {
        return Err(NarouError::Platform(format!("{failed} 作品の修復に失敗しました")));
    }
    Ok(())
}

/// Titles for the repaired ids, `"<不明>"` for records that no longer exist.
fn freeze_titles(ids: &[i64]) -> Vec<String> {
    narou_rs::db::with_database(|db| {
        Ok(ids
            .iter()
            .map(|id| {
                db.get(*id)
                    .map(|record| record.title.clone())
                    .unwrap_or_else(|| "<不明>".to_string())
            })
            .collect::<Vec<_>>())
    })
    .unwrap_or_else(|_| ids.iter().map(|_| "<不明>".to_string()).collect())
}
