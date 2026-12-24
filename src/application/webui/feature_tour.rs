//! 新機能ツアーの定義と表示条件 (native `src/web/feature_tour.rs` と Worker
//! `webui/ui_prefs.rs` が共有する)。
//!
//! ツアーの本文テーブル・未表示判定・バージョン比較はここが唯一の定義。
//! seen / disabled の保存先 (native: local_setting.yaml、Worker: D1) と
//! ストレージ移行プロンプトは各ランタイムのアダプタに残す。

use serde::Serialize;

use crate::application::version_compare::{version_compare, version_core};

/// 表示済みツアーのバージョンを保存する設定キー (`webui.feature-tour.seen-version`)。
pub const SEEN_VERSION_KEY: &str = "webui.feature-tour.seen-version";
/// ツアー表示自体を止めたことを保存する設定キー (`webui.feature-tour.disabled`)。
pub const DISABLED_KEY: &str = "webui.feature-tour.disabled";

/// Never lower a previously acknowledged tour version.
pub async fn mark_seen(
    settings: &crate::application::settings::SettingsService,
    requested: &str,
) -> Result<(), crate::application::ApplicationError> {
    settings.update_raw(crate::setting_core::SettingScope::Local, SEEN_VERSION_KEY, |current| {
        let seen = current.and_then(serde_yaml::Value::as_str)
            .filter(|seen| version_greater(seen, requested))
            .unwrap_or(requested);
        serde_yaml::Value::String(seen.to_owned())
    }).await
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct FeatureTourEntry {
    pub version: &'static str,
    pub title: &'static str,
    pub body: &'static str,
    pub items: &'static [&'static str],
}

pub const FEATURE_TOURS: &[FeatureTourEntry] = &[
    FeatureTourEntry {
        version: "0.2.0",
        title: "narou.rb から広がった Web UI",
        body: "narou.rs の Web UI では、narou.rb 互換の管理データを維持しながら、複数作品をまとめて扱う操作が充実しています。",
        items: &[
            "複数作品を選択した更新・変換・タグ編集・凍結・削除に対応しています。",
            "キュー管理と進捗表示を利用できます。",
            "タグを指定した更新と最新話掲載日の確認を行えます。",
        ],
    },
    FeatureTourEntry {
        version: "0.2.0",
        title: "シリーズ URL の一括登録",
        body: "作品 URL だけでなく、シリーズやコレクションの URL から個別作品を展開して登録できます。",
        items: &[
            "小説家になろうのシリーズ URL に対応しています。",
            "ノクターンノベルズなど R18 系のシリーズ URL に対応しています。",
            "カクヨムのコレクション URL に対応しています。",
        ],
    },
    FeatureTourEntry {
        version: "0.2.2",
        title: "更新後の自動変換とコピー設定",
        body: "更新後の convert と copy-to 周りの挙動を見直し、Web UI と CLI の update からの変換結果が揃うようにしています。",
        items: &[
            "convert.multi-device を更新後の自動変換にも反映します。",
            "EPUB 変換時は copy-to への出力を優先します。",
            "テキストのみの変換時は txt を EPUB 保存先へコピーしません。",
        ],
    },
    FeatureTourEntry {
        version: "0.2.3",
        title: "新機能ツアー",
        body: "バージョンごとの追加機能を、必要な分だけ起動時に表示するようになりました。",
        items: &[
            "表示済みのツアーバージョンを local_setting.yaml に保存します。",
            "次回アップデート時は、未表示のツアーだけを表示します。",
            "ツアー項目の追加がないバージョンでは何も表示しません。",
        ],
    },
    FeatureTourEntry {
        version: "0.3.0",
        title: "ハーメルン R18 作品に対応",
        body: "h.syosetu.org に分離されたハーメルンの R18 作品を、h あり・なしどちらの URL からでも登録・ダウンロードできます。",
        items: &[
            "h.syosetu.org と syosetu.org を同一サイトとして扱い、重複登録を防ぎます。",
            "R18 作品の取得時は h ドメインへの転送を自動で追跡します。",
            "R18 作品は over18（18歳以上確認）設定が有効な場合のみ取得します。",
        ],
    },
    FeatureTourEntry {
        version: "0.3.0",
        title: "新規タグの既定色設定",
        body: "新しく作られるタグに割り当てる色を webui.new-tag-color 設定で固定できます。",
        items: &[
            "設定画面の「WEB UI」タブから色を選択できます。",
            "default のままなら、従来どおりタグの追加順に色を巡回します。",
            "Web UI と CLI のどちらでタグを追加しても同じ色が適用されます。",
        ],
    },
    FeatureTourEntry {
        version: "0.3.0",
        title: "失敗したジョブの自動リトライ",
        body: "キューのジョブが一時的なエラーで失敗した場合、間隔を広げながら自動で再試行します。",
        items: &[
            "再試行回数は queue.max-retries 設定で調整できます（既定 3 回）。",
            "再試行間隔は queue.retry-backoff 設定で調整できます（既定 1m,5m,15m）。",
            "再試行の予定は Web UI へ通知されます。",
        ],
    },
    FeatureTourEntry {
        version: "0.4.0",
        title: "管理データの SQLite 移行とライブラリバックアップ",
        body: "0.4.0 では .narou 配下の管理データを SQLite へ移行できます。破壊的な変更に備え、アップデート後の初回起動時にライブラリ全体のバックアップを提案します。",
        items: &[
            "初回起動時にライブラリ全体（小説データ・.narou・webnovel 等）のバックアップを提案します。",
            "narou_rs_backup を使うと、いつでもライブラリ全体を ZIP 形式でバックアップできます。",
            "管理方式は Web UI のツアーまたは .narou/storage-backend で SQLite / YAML から選べます。",
            "narou db verify / export-yaml / vacuum で SQLite 管理データを保守できます。",
            "narou diff --history / --restore で小説本文のバージョン履歴を参照・復元できます。",
        ],
    },
    FeatureTourEntry {
        version: "0.4.3",
        title: "Pixiv の小説・イラスト・漫画に対応",
        body: "Pixiv の URL から作品を登録し、本文やページ画像を取得できるようになりました。",
        items: &[
            "小説・小説シリーズ・イラスト／漫画・漫画シリーズの URL に対応しています。",
            "挿絵や漫画のページ画像を保存でき、うごイラはネイティブ版で APNG に変換します。",
            "R18・ログイン限定作品を取得するには、先にログイン Cookie を登録してください。",
        ],
    },
    FeatureTourEntry {
        version: "0.4.3",
        title: "ログインが必要な作品を取得",
        body: "ログインを求められた作品は、保存済みの Cookie を使って再取得できます。",
        items: &[
            "同梱の narou_rs_login でブラウザの Cookie を取得し、書き出しファイルで別端末へ持ち込めます。",
            "環境設定の「ログイン」タブや narou login で管理し、複数アカウントを試す順序も変更できます。",
            "Cookie は暗号化して保存され、ログイン不要な作品には通常送信しません。",
        ],
    },
    FeatureTourEntry {
        version: "0.4.3",
        title: "ライブラリの検索が便利に",
        body: "Web UI 右上のフィルター欄で、作品の URL や ID を貼り付けて探せます。",
        items: &[
            "作品 URL、なろうの N コード、数値の作品 ID・登録 ID で検索できます。",
            "従来のタイトル・タグ・作者などの検索も引き続き利用できます。",
        ],
    },
    FeatureTourEntry {
        version: "0.4.3",
        title: "更新時の GPL 版・通常版を選択",
        body: "環境設定の Global タブで、今後のセルフアップデートで取得する版を選べます。",
        items: &[
            "GPL 版は AozoraEpub3_Lite を組み込み、通常版は外部 AozoraEpub3 を利用します。",
            "self-update.variant で GPL 版 / 通常版 / 未設定を選べます。CLI の narou setting でも変更できます。",
            "未設定なら、現在利用中のビルドと同じ種類の版を取得します。",
        ],
    },
    FeatureTourEntry {
        version: "0.4.13",
        title: "アルファポリスの小説・作者一覧に対応",
        body: "アルファポリスの無料公開の話と、アカウントでレンタル中の話を、章分けを保って取得できます。",
        items: &[
            "小説トップ・各話・作者ページの URL から作品を登録できます",
            "レンタル中の話は narou_rs_login alphapolis.co.jp で取得したログイン Cookie を登録して取得します",
            "閲覧制限で保存済みの話が見えなくなった場合は、更新を見送って既存の目次・本文を保持します",
        ],
    },
    FeatureTourEntry {
        version: "0.4.13",
        title: "カクヨムネクストに対応",
        body: "カクヨムネクストの作品を取得できます。ログインなしでも無料分を取得し、閲覧権のある Cookie を登録すると有料部分も取得できます。",
        items: &[
            "NEXT 契約など、対象の話を読めるアカウントの閲覧権が必要です",
            "Cookie は narou_rs_login kakuyomu.jp で取得し、環境設定の「ログイン」から取り込めます",
            "無料分を取得した作品も、閲覧権のある Cookie の登録後に更新すれば残りの話を追加できます",
        ],
    },
    FeatureTourEntry {
        version: "0.5.1",
        title: "作品をまとめる「バーチャル小説」",
        body: "「XXX その1」「XXX その2」のような分かれた作品を、1つの作品として一覧に登録できます。実体は各作品のまま、EPUB だけを登録順に結合します。",
        items: &[
            "narou virtual add / list / order / remove で操作できます（Web UI のオプションメニューからも登録・並べ替え・削除が可能）。",
            "ncode は vs_<ID> です。バーチャル小説には vs_<ID> タグが付き、既存の非表示設定で隠せます。",
            "narou convert vs_<ID> でメンバーを登録順に結合した EPUB を出力できます。",
        ],
    },
    FeatureTourEntry {
        version: "0.5.1",
        title: "作品・タグ・作者・サイトの非表示設定",
        body: "一覧に出したくない作品を、作品単位だけでなくタグ・作者・サイト単位でも隠せるようになりました。",
        items: &[
            "一覧の「非表示も表示」チェックや、右クリックメニューの「非表示 / 表示に戻す」で切り替えられます。",
            "非表示設定画面や CLI の narou hidden add / remove / list / clear から管理できます。",
            "タグを非表示にすると、そのタグを持つ作品も一覧から隠れます。",
        ],
    },
    FeatureTourEntry {
        version: "0.5.1",
        title: "小説データを ZIP で持ち出し・取り込み",
        body: "選択した作品の toc.yaml・本文・setting.ini・replace.txt・挿絵などを ZIP にまとめ、別のライブラリへ取り込めます。",
        items: &[
            "CLI の narou export <作品...> -o novels.zip / narou import novels.zip で実行できます。",
            "Web UI のオプションメニューから選択作品のダウンロードや ZIP のアップロードを行えます。",
            "toc_url が同じ作品はスキップまたは上書きを選べ、古いアーカイブで既存の本文を削りません。",
        ],
    },
    FeatureTourEntry {
        version: "0.5.1",
        title: "異なるサイトの並列ダウンロード",
        body: "なろう・カクヨム・Pixiv などをサイト系列ごとに直列化し、異なる系列は並列に更新できるようになりました。",
        items: &[
            "なろう・なろう R18・作者ページ・API は同じ系列として直列に処理します。",
            "サイト定義の site_family で系列を指定でき、未指定時はドメインから自動判定します。",
            "Web UI の個別ダウンロードも、異なる系列であれば同時に実行されます。",
        ],
    },
    FeatureTourEntry {
        version: "0.5.4",
        title: "お気に入りタグ",
        body: "自動付与されるタグが増えすぎたときに備え、よく使うタグをお気に入りとして登録し、タグ編集画面から検索なしで選べるようにしました。",
        items: &[
            "タグ編集画面の入力欄にある「★」ボタン、または作品に付いているタグの「☆」ボタンで登録できます。",
            "登録したタグはタグ編集画面の先頭に常設表示され、「追加」ボタンで選択中の小説へ付けられます。",
            "解除は一覧の「×」ボタンか「★」の切り替えで行えます。設定はお気に入りタグ一覧としてライブラリに保存され、再起動後も維持されます。",
        ],
    },
    FeatureTourEntry {
        version: "0.5.4",
        title: "Web UI のコンソール表示",
        body: "「History」で表示した内容に HTML タグがそのまま表示される不具合を修正し、WebSocket に接続できない環境でもコンソールが更新されるようにしました。",
        items: &[
            "「History」の表示がリアルタイム出力と同じ方式になり、HTML タグがそのまま表示されなくなりました。",
            "WebSocket が使えない場合は履歴の差分取得でコンソールを更新し続けます（接続待ちは 5 秒で切り替え）。",
            "切断が続く場合のみ、許可リストの確認を案内する通知を表示します。",
        ],
    },
    FeatureTourEntry {
        version: "0.6.0",
        title: "外部公開 API と MCP",
        body: "外部ツール（表の作成・自動化・LLM など）からライブラリの読み取り専用データへアクセスできる外部公開 API（/api/v1）を追加しました。同じデータを MCP ツールとしても利用できます。",
        items: &[
            "一覧・目次・本文・EPUB を JSON / JSON Lines / XML で取得できます（/api/v1）。",
            "条件での絞り込みや、バーチャル小説の扱い（まとめる / 個別に出す / 出さない）を切り替えられます。",
            "標準入出力（stdio）版の narou_rs_mcp でも同じツールを利用できます（HTTP 版は POST /api/v1/mcp）。",
            "認証は Bearer トークンを使用します。設定ページの「外部API」タブで作成・確認・削除できます。",
            "Cloudflare Workers では Zero Trust の Service Token を優先します。",
        ],
    },
    FeatureTourEntry {
        version: "0.6.7",
        title: "ノベルアップ＋に対応",
        body: "ノベルアップ＋の作品を取得できるようになりました。サイト対応の実装にあたり、PierreL-H さんのフォーク（PierreL-H/narou.rs）を参考にしました。ありがとうございます。",
        items: &[
            "作品トップや各話の URL から作品を登録できます。",
            "作者ページから作品をまとめて登録できます。継続して確認する場合は、設定の「作者」タブで登録できます。",
            "サイトのブラウザ確認などにより、取得できない場合があります。",
        ],
    },
    FeatureTourEntry {
        version: "0.6.15",
        title: "EPUB の挿絵圧縮に対応",
        body: "EPUB 変換時の挿絵圧縮に対応しました (AozoraEpub3_Lite v0.1.7 の ImageCompress 相当)。既定はオフです。",
        items: &[
            "環境設定の「一般」タブ、または narou setting convert.image-compress=true で有効化できます。",
            "透過の無い PNG / BMP / WebP の挿絵は JPEG に変換し、JPEG は再圧縮して元より小さい場合だけ採用します。写真系の挿絵が多い作品では EPUB の容量を大きく減らせます。",
            "圧縮率は convert.image-jpeg-quality（既定 80）、解像度の上限は convert.image-max-width / convert.image-max-height で調整できます。",
            "組み込みエンジン・外部 AozoraEpub3_Lite.exe・Worker の EPUB ダウンロードに適用されます。JPEG への変換自体は Lite 版の機能です。",
            "Java 版 AozoraEpub3.jar は JPEG 変換機能を持ちませんが、インストール先の AozoraEpub3.ini で ResizeW / ResizeH を 1 にし、ResizeNumW / ResizeNumH の幅・高さを設定すると、超過画像を縮小して容量を減らせます（縮小時の JPEG 品質は JpegQuality）。",
        ],
    },
];

/// 現在のバージョンまでに存在するツアー (表示対象になり得る全件)。
pub fn current_entries(current_version: &str) -> Vec<FeatureTourEntry> {
    FEATURE_TOURS
        .iter()
        .copied()
        .filter(|entry| !version_greater(entry.version, current_version))
        .collect()
}

/// 未表示のツアー: 現在のバージョン以下で、表示済み (`seen_version`) より
/// 新しいもの。`seen_version` が無いときは現在のバージョンまでの全件。
pub fn pending_entries(seen_version: Option<&str>, current_version: &str) -> Vec<FeatureTourEntry> {
    FEATURE_TOURS
        .iter()
        .copied()
        .filter(|entry| {
            !version_greater(entry.version, current_version)
                && seen_version
                    .map(|seen| version_greater(entry.version, seen))
                    .unwrap_or(true)
        })
        .collect()
}

/// テーブル中の最新バージョン (無ければ空文字列)。
pub fn latest_tour_version() -> &'static str {
    FEATURE_TOURS
        .iter()
        .map(|entry| entry.version)
        .max_by(|a, b| compare_versions(a, b))
        .unwrap_or("")
}

/// テーブルに存在するバージョンか (`POST /api/feature_tour/seen` の受理判定)。
pub fn is_known_tour_version(version: &str) -> bool {
    FEATURE_TOURS.iter().any(|entry| entry.version == version)
}

/// `left` が `right` より新しいか。
pub fn version_greater(left: &str, right: &str) -> bool {
    compare_versions(left, right).is_gt()
}

/// バージョン比較。`application::version_compare` の数値比較をそのまま使う
/// (旧実装の 3 要素切り詰めと違い `1.0.0.1` のような 4 要素も比較できる)。
pub fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    version_compare(&comparable_core(left), &comparable_core(right))
        .unwrap_or(std::cmp::Ordering::Equal)
}

/// 解釈できないバージョンは `0.0.0` とみなす (旧実装が数値化できない要素を
/// 0 詰めしていたのと同じ向き — 手で書かれた未知の seen 値でもツアーは
/// 表示側に倒れる)。
fn comparable_core(version: &str) -> String {
    let core = version_core(version);
    if version_compare(&core, "0").is_some() {
        core
    } else {
        "0.0.0".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acknowledging_older_tour_cannot_lower_seen_version() {
        let store = std::sync::Arc::new(crate::application::settings::MemorySettingsStore::new());
        let settings = crate::application::settings::SettingsService::new(store);
        futures::executor::block_on(async {
            mark_seen(&settings, "0.4.3").await.unwrap();
            mark_seen(&settings, "0.2.0").await.unwrap();
            let seen = settings.get_raw(crate::setting_core::SettingScope::Local, SEEN_VERSION_KEY)
                .await.unwrap().unwrap();
            assert!(pending_entries(seen.as_str(), "0.4.3").is_empty());
            mark_seen(&settings, "0.4.10").await.unwrap();
            mark_seen(&settings, "0.4.3").await.unwrap();
            assert_eq!(settings.get_raw(crate::setting_core::SettingScope::Local, SEEN_VERSION_KEY)
                .await.unwrap().unwrap().as_str(), Some("0.4.10"));
        });
    }


    #[test]
    fn version_greater_compares_numeric_parts() {
        assert!(version_greater("0.4.10", "0.4.3"));
        assert!(!version_greater("0.4.3", "0.4.3"));
        assert!(version_greater("v0.4.3", "0.4.2"));
        assert!(version_greater("0.4.3", "0.4"));
        // 4 要素バージョンも数値比較できる (旧実装は 3 要素で切り詰めていた)。
        assert!(version_greater("0.4.3.1", "0.4.3"));
    }

    #[test]
    fn unparsable_versions_are_treated_as_oldest() {
        assert!(version_greater("0.2.0", "手で書いた値"));
        assert!(!version_greater("手で書いた値", "0.2.0"));
        assert!(!version_greater("手で書いた値", ""));
    }

    #[test]
    fn pending_entries_transition_as_seen_version_advances() {
        let all = current_entries("0.4.3");
        assert!(!all.is_empty());
        assert_eq!(pending_entries(None, "0.4.3").len(), all.len());

        let seen = "0.4.0";
        let pending = pending_entries(Some(seen), "0.4.3");
        assert_eq!(
            pending.iter().map(|entry| entry.version).collect::<Vec<_>>(),
            vec!["0.4.3", "0.4.3", "0.4.3", "0.4.3"]
        );
        assert!(pending_entries(Some("0.4.3"), "0.4.3").is_empty());
        // 現在のバージョンより新しいツアーは seen が何であっても出ない。
        assert!(pending_entries(None, "0.1.0").is_empty());
    }

}

