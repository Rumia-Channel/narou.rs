//! ライブラリの保存方式に応じたサイト定義ストア。
//!
//! - **YAML モード** (既定): ライブラリの `webnovel/` フォルダ。narou.rb と同じ場所を
//!   そのまま使うので、Ruby 版と相互に差し替えられる。
//! - **SQLite モード** (`storage-backend = sqlite`): オブジェクトストア (SQLite) 上の
//!   `webnovel/<name>.yaml`。切り替え時に既存の `webnovel/` から一度だけ取り込むので、
//!   SQLite 構成は YAML ファイルに依存しない。
//!
//! どちらの場合も Web UI / CLI は `SiteDefinitions` (core) 越しに同じ操作をする。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::application::site_definitions::{
    ObjectStoreSiteDefinitions, SiteDefinitionStore, SiteDefinitions,
};
use crate::db::inventory::Inventory;
use crate::error::Result;
use crate::platform::PlatformFuture;

/// `webnovel/` フォルダを置き場にする実装（YAML モード）。
pub struct FsSiteDefinitions {
    dir: PathBuf,
}

impl FsSiteDefinitions {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

impl SiteDefinitionStore for FsSiteDefinitions {
    fn list(&self) -> PlatformFuture<'_, Result<Vec<String>>> {
        Box::pin(async move {
            let mut names = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&self.dir) {
                for entry in entries.flatten() {
                    let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                        continue;
                    };
                    if name.ends_with(".yaml") {
                        names.push(name);
                    }
                }
            }
            names.sort();
            Ok(names)
        })
    }

    fn get<'a>(&'a self, name: &'a str) -> PlatformFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            let path = self.path(name);
            if !path.is_file() {
                return Ok(None);
            }
            Ok(Some(std::fs::read_to_string(path)?))
        })
    }

    fn put<'a>(&'a self, name: &'a str, yaml: &'a str) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            std::fs::create_dir_all(&self.dir)?;
            crate::db::inventory::atomic_write(&self.path(name), yaml)?;
            Ok(())
        })
    }

    fn delete<'a>(&'a self, name: &'a str) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            let path = self.path(name);
            if path.is_file() {
                std::fs::remove_file(path)?;
            }
            Ok(())
        })
    }
}

/// 取り込み済みマーカー (`app_state('inv','webnovel_imported')`)。
const IMPORT_MARKER: &str = "webnovel_imported";

/// 現在のライブラリに合ったストアを返す。
///
/// SQLite モードでは、初回だけ `webnovel/` の内容をオブジェクトストアへ取り込む
/// (元ファイルは残す: narou.rb 側の運用を壊さないため)。以後はファイルを読まない。
pub async fn store_for_current_library() -> Result<Arc<dyn SiteDefinitionStore>> {
    let root = Inventory::with_default_root()?.root_dir().to_path_buf();
    let narou_dir = root.join(".narou");
    match crate::native::sqlite::state::active_for(&narou_dir) {
        Some(state) => {
            let objects: Arc<dyn crate::platform::ObjectStore> =
                Arc::new(crate::native::object_store::NativeStore::for_narou_root(&root)?);
            let store: Arc<dyn SiteDefinitionStore> =
                Arc::new(ObjectStoreSiteDefinitions::new(objects));
            import_once(&state, &store, &root.join("webnovel")).await?;
            Ok(store)
        }
        None => Ok(Arc::new(FsSiteDefinitions::new(root.join("webnovel")))),
    }
}

/// 配布物の `webnovel/*.yaml` を bundle として返す。
///
/// 実行ファイル隣のファイルは利用者が編集でき、ライブラリ直下に実行ファイルを
/// 置いた構成ではそのライブラリ自身の古い利用者定義でもある。版ゲートの土台が
/// 可変ファイルに左右されないよう、正本はコンパイル時に埋め込んだ定義を使う。
fn shipped_bundle() -> Vec<(String, String)> {
    crate::downloader::site_setting::bundled_site_yaml()
        .iter()
        .map(|(name, yaml)| ((*name).to_string(), (*yaml).to_string()))
        .collect()
}

/// 管理（Web UI / CLI）が使うサービス。保存方式に応じたストアを選ぶ。
pub async fn site_definition_service() -> Result<SiteDefinitions> {
    Ok(SiteDefinitions::new(
        shipped_bundle(),
        store_for_current_library().await?,
    ))
}

/// 有効なサイト定義を確定・差し替えする。
///
/// YAML モードでは `webnovel/` を、SQLite モードではオブジェクトストアを読み、
/// bundle + ユーザー定義のマージ結果をプロセス内に保持する。起動時だけでなく
/// `PUT/DELETE /api/sites` の保存後や、外部編集を拾う定期再読込からも呼ぶ。
/// 内容に変化がなければ再コンパイルはしない。以後の同期コードは
/// [`crate::downloader::site_setting::effective_site_settings`] を使う。
pub async fn install_effective_site_settings() -> Result<()> {
    let store = store_for_current_library().await?;
    let service = SiteDefinitions::new(shipped_bundle(), store);
    install_runtime_snapshot(&service).await
}

/// fetch policy 用のスナップショットを [`SiteDefinitions`] から確定する。
///
/// [`SiteDefinitions::effective_runtime`] を使う: ユーザー定義の `version` が同梱版
/// より低ければ同梱版が勝つ version gate が掛かり、Worker の
/// `bundled_sites::load_site_settings` と同じ fetch policy になる。管理表示・
/// 保存経路 (`/api/sites`、Web UI) は gate 無しの [`SiteDefinitions::effective`]
/// のままで、ユーザーが書いた本文をそのまま見せる。
pub(crate) async fn install_runtime_snapshot(service: &SiteDefinitions) -> Result<()> {
    use crate::downloader::site_setting::{
        effective_site_settings_fingerprint_matches,
        install_effective_site_settings_fingerprinted, site_settings_fingerprint,
    };

    let effective = service.effective_runtime().await?;
    let fingerprint = site_settings_fingerprint(&effective);
    if effective_site_settings_fingerprint_matches(fingerprint) {
        return Ok(());
    }
    let contents: Vec<&str> = effective.iter().map(|(_, yaml)| yaml.as_str()).collect();
    let settings = crate::downloader::site_setting::SiteSetting::load_bundled(&contents)?;
    install_effective_site_settings_fingerprinted(settings, fingerprint);
    Ok(())
}

/// YAML モードからの一回きりの取り込み。
///
/// オブジェクトストア側が空のときだけ `webnovel/` の内容を写す。元ファイルは
/// 残すので narou.rb 側の運用は壊れない。取り込み済みは `app_state` のマーカーで
/// 覚えるので、以後はファイルを読まない (SQLite 構成が YAML に依存しない)。
async fn import_once(
    state: &crate::native::sqlite::state::StateDb,
    store: &Arc<dyn SiteDefinitionStore>,
    folder: &Path,
) -> Result<()> {
    // マーカーは `meta` キーと同じ app_state 専用の記帳で、compat モードでも
    // ファイルには出さない (`state_inventory::legacy_path` が None を返す)。
    if state.get_raw_db("inv", IMPORT_MARKER)?.is_some() {
        return Ok(());
    }
    if store.list().await?.is_empty() {
        let source = FsSiteDefinitions::new(folder.to_path_buf());
        for name in source.list().await? {
            if let Some(yaml) = source.get(&name).await? {
                store.put(&name, &yaml).await?;
            }
        }
    }
    state.set_raw_db("inv", IMPORT_MARKER, "true")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::site_definitions::{SiteDefinitionOrigin, SiteDefinitions};
    use crate::downloader::site_setting::SiteSetting;

    /// 確定済みスナップショットの `sitename` (未確定なら panic)。
    fn installed_sitename(domain: &str) -> String {
        crate::downloader::site_setting::effective_site_settings()
            .into_iter()
            .find(|setting| setting.domain == domain)
            .map(|setting| setting.sitename)
            .unwrap_or_else(|| panic!("no installed site definition for {domain}"))
    }

    #[test]
    fn fs_store_round_trips_definitions() {
        let dir = std::env::temp_dir().join(format!("narou_rs_sites_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let store = FsSiteDefinitions::new(dir.clone());

        let yaml = "name: Example\ndomain: example.com\ntop_url: https://example.com\nsitename: Example\ntoc_url: https://example.com/\\k<url>\n";
        futures::executor::block_on(async {
            store.list().await.map(|names| assert!(names.is_empty())).unwrap();
            store.put("example.com.yaml", yaml).await.unwrap();
            let names = store.list().await.unwrap();
            assert_eq!(names, vec!["example.com.yaml".to_string()]);
            assert_eq!(store.get("example.com.yaml").await.unwrap().unwrap(), yaml);
            store.delete("example.com.yaml").await.unwrap();
            assert!(store.get("example.com.yaml").await.unwrap().is_none());
        });
        std::fs::remove_dir_all(&dir).ok();
    }

    /// YAML モードのストアでも、core のサービス越しに bundle とマージできる。
    #[test]
    fn service_over_the_fs_store_overrides_and_restores() {
        let dir = std::env::temp_dir().join(format!("narou_rs_sites_svc_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let bundled = vec![(
            "example.com.yaml".to_string(),
            "name: Example\ndomain: example.com\ntop_url: https://example.com\nsitename: Bundled\ntoc_url: https://example.com/\\k<url>\n"
                .to_string(),
        )];
        let service =
            SiteDefinitions::new(bundled, Arc::new(FsSiteDefinitions::new(dir.clone())));

        futures::executor::block_on(async {
            let user = "name: Example\ndomain: example.com\ntop_url: https://example.com\nsitename: User\ntoc_url: https://example.com/\\k<url>\n";
            service.put("example.com", user).await.unwrap();
            let listed = service.list().await.unwrap();
            assert_eq!(listed[0].origin, SiteDefinitionOrigin::User);
            let effective = service.effective().await.unwrap();
            assert_eq!(effective[0].1, user);

            service.delete("example.com.yaml").await.unwrap();
            let listed = service.list().await.unwrap();
            assert_eq!(listed[0].origin, SiteDefinitionOrigin::Bundled);
        });
        std::fs::remove_dir_all(&dir).ok();
    }

    /// ランタイム スナップショット (fetch policy 用) は Worker と同じ version gate を
    /// 掛ける: 同梱版より低い `version` のユーザー定義は無視され、同版以上なら
    /// キー単位でマージされる。gate 無しの `effective()` を使うと古いユーザー定義が
    /// 勝ち、native の DL と Worker で挙動が分かれる (回帰)。
    #[tokio::test]
    async fn install_runtime_snapshot_applies_the_worker_version_gate() {
        let _guard = crate::test_support::global_state_guard();
        let bundled_store =
            FsSiteDefinitions::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("webnovel"));
        let mut bundled = Vec::new();
        for name in bundled_store.list().await.unwrap() {
            if let Some(yaml) = bundled_store.get(&name).await.unwrap() {
                bundled.push((name, yaml));
            }
        }
        let (name, bundled_yaml) = bundled.first().cloned().expect("同梱 webnovel/*.yaml");
        let bundled_setting: SiteSetting = serde_yaml::from_str(&bundled_yaml).unwrap();

        let user_dir = tempfile::tempdir().unwrap();
        let service = SiteDefinitions::new(
            bundled,
            Arc::new(FsSiteDefinitions::new(user_dir.path().to_path_buf())),
        );
        let user_yaml = |version: f64, sitename: &str| {
            let mut value: serde_yaml::Value = serde_yaml::from_str(&bundled_yaml).unwrap();
            let mapping = value.as_mapping_mut().unwrap();
            mapping.insert("version".into(), serde_yaml::Value::Number(version.into()));
            mapping.insert(
                "sitename".into(),
                serde_yaml::Value::String(sitename.to_string()),
            );
            serde_yaml::to_string(&value).unwrap()
        };

        // 同梱版より低い version: ユーザー本文は fetch policy に出ない。
        std::fs::write(
            user_dir.path().join(&name),
            user_yaml(bundled_setting.version - 0.5, "低バージョン定義"),
        )
        .unwrap();
        install_runtime_snapshot(&service).await.unwrap();
        assert_eq!(
            installed_sitename(&bundled_setting.domain),
            bundled_setting.sitename
        );

        // 同梱版より新しい version: キー単位でマージされユーザー本文が勝つ。
        std::fs::write(
            user_dir.path().join(&name),
            user_yaml(bundled_setting.version + 1.0, "高バージョン定義"),
        )
        .unwrap();
        install_runtime_snapshot(&service).await.unwrap();
        assert_eq!(
            installed_sitename(&bundled_setting.domain),
            "高バージョン定義"
        );

        // 後始末: ファイル由来のスナップショットへ戻す (他テストと共有する状態)。
        crate::downloader::site_setting::install_effective_site_settings(
            SiteSetting::load_all().unwrap_or_default(),
        );
    }

    #[tokio::test]
    async fn shipped_bundle_ignores_stale_hameln_file_in_the_library() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("syosetu.org.yaml"),
            "name: ハーメルン\nversion: 1.9\nsubtitles: 'disabled'\n",
        )
        .unwrap();
        let service = SiteDefinitions::new(
            shipped_bundle(),
            Arc::new(FsSiteDefinitions::new(dir.path().to_path_buf())),
        );

        let effective = service.effective_runtime().await.unwrap();
        let (_, yaml) = effective
            .iter()
            .find(|(name, _)| name == "syosetu.org.yaml")
            .unwrap();
        let setting = SiteSetting::load_bundled(&[yaml.as_str()])
            .unwrap()
            .remove(0);
        assert!(
            setting.version >= 2.1,
            "stale library copy won: {}",
            setting.version
        );
        let toc_source = concat!(
            r#"<li class="episode-list__item"><a href="./1.html" class="episode-list__link episode-list__link--shaded"><span class="episode-list__mark"></span><span class="episode-list__title" >奇数話</span><time class="episode-list__date">2026/12/10 22:00</time><span class="episode-list__revision"></span></a></li>"#,
            r#"<li class="episode-list__item"><a href="./2.html" class="episode-list__link"><span class="episode-list__mark"></span><span class="episode-list__title" >偶数話</span><time class="episode-list__date">2026/12/11 10:30</time><span class="episode-list__revision"></span></a></li>"#,
        );
        let rows =
            crate::downloader::toc::parse_subtitles(&setting, toc_source, &Default::default())
                .unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row.index.as_str())
                .collect::<Vec<_>>(),
            ["1", "2"]
        );
    }
}
