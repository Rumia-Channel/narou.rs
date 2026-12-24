use std::io::{self, Write};

use crate::backtracer;
use crate::commands::setting;
use crate::logger;

struct CmdInfo {
    name: &'static str,
    oneline: &'static str,
}

const COMMANDS: &[CmdInfo] = &[
    CmdInfo {
        name: "download",
        oneline: "指定した小説をダウンロードします",
    },
    CmdInfo {
        name: "update",
        oneline: "小説を更新します",
    },
    CmdInfo {
        name: "list",
        oneline: "現在管理している小説の一覧を表示します",
    },
    CmdInfo {
        name: "convert",
        oneline: "小説を変換します。管理小説以外にテキストファイルも変換可能",
    },
    CmdInfo {
        name: "diff",
        oneline: "更新された小説の差分を表示します",
    },
    CmdInfo {
        name: "setting",
        oneline: "各コマンドの設定を変更します",
    },
    CmdInfo {
        name: "alias",
        oneline: "小説のIDに紐付けた別名を作成します",
    },
    CmdInfo {
        name: "inspect",
        oneline: "小説状態の調査状況ログを表示します",
    },
    CmdInfo {
        name: "send",
        oneline: "変換したEPUB/MOBIを電子書籍端末に送信します",
    },
    CmdInfo {
        name: "folder",
        oneline: "小説の保存フォルダを開きます",
    },
    CmdInfo {
        name: "browser",
        oneline: "小説の掲載ページをブラウザで開きます",
    },
    CmdInfo {
        name: "remove",
        oneline: "小説を削除します",
    },
    CmdInfo {
        name: "freeze",
        oneline: "小説の凍結設定を行います",
    },
    CmdInfo {
        name: "tag",
        oneline: "各小説にタグを設定及び閲覧が出来ます",
    },
    CmdInfo {
        name: "web",
        oneline: "WEBアプリケーション用サーバを起動します",
    },
    CmdInfo {
        name: "mail",
        oneline: "変換したEPUB/MOBIをメールで送信します",
    },
    CmdInfo {
        name: "backup",
        oneline: "小説のバックアップを作成します",
    },
    CmdInfo {
        name: "csv",
        oneline: "小説リストをCSV形式で出力したりインポートしたりします",
    },
    CmdInfo {
        name: "clean",
        oneline: "ゴミファイルを削除します",
    },
    CmdInfo {
        name: "log",
        oneline: "保存したログを表示します",
    },
    CmdInfo {
        name: "trace",
        oneline: "直前のバックトレースを表示します",
    },
    CmdInfo {
        name: "help",
        oneline: "このヘルプを表示します",
    },
    CmdInfo {
        name: "version",
        oneline: "バージョンを表示します",
    },
    CmdInfo {
        name: "init",
        oneline: "現在のフォルダを小説用に初期化します",
    },
    CmdInfo {
        name: "illust",
        oneline: "挿絵ストアの運用補助 (orphan/migrate/fix-ext/rebuild/s3-push/s3-verify/s3-dedup)",
    },
    CmdInfo {
        name: "author",
        oneline: "追跡する作者の管理と確認 (add/list/remove/check)",
    },
    CmdInfo {
        name: "login",
        oneline: "ログイン情報の取り込み・書き出し・管理 (list/import/export/rename/order/clear)",
    },
    CmdInfo {
        name: "api",
        oneline: "外部公開 API の Bearer トークン管理 (create/list/delete/info)",
    },
    CmdInfo {
        name: "epub-order",
        oneline: "EPUB 出力時の話順を保存・表示・解除します",
    },
    CmdInfo {
        name: "db",
        oneline: "SQLite 管理データベースの保守・検証 (verify/export-yaml/vacuum/repair-freeze/repair-sections)",
    },
    CmdInfo {
        name: "hidden",
        oneline: "作品・タグ・作者・サイトの非表示設定を管理します (add/remove/list/clear)",
    },
    CmdInfo {
        name: "virtual",
        oneline: "複数作品をまとめたバーチャル小説を管理します (add/list/order/append/attribute/remove)",
    },
    CmdInfo {
        name: "export",
        oneline: "指定した小説を移植用 ZIP アーカイブへ書き出します",
    },
    CmdInfo {
        name: "import",
        oneline: "移植用 ZIP アーカイブから小説を取り込みます",
    },
];

const HEADER: &str = "Narou.rb ― 小説家になろうダウンローダ＆縦書き用整形スクリプト";

fn use_color() -> bool {
    std::env::var("NO_COLOR").is_err()
}

struct Style;

impl Style {
    fn bold(s: &str) -> String {
        if use_color() {
            format!("\x1b[1m{}\x1b[0m", s)
        } else {
            s.to_string()
        }
    }
    fn underline(s: &str) -> String {
        if use_color() {
            format!("\x1b[4m{}\x1b[0m", s)
        } else {
            s.to_string()
        }
    }
    fn bold_green(s: &str) -> String {
        if use_color() {
            format!("\x1b[1;32m{}\x1b[0m", s)
        } else {
            s.to_string()
        }
    }
    fn bold_yellow(s: &str) -> String {
        if use_color() {
            format!("\x1b[1;33m{}\x1b[0m", s)
        } else {
            s.to_string()
        }
    }
}

fn is_initialized() -> bool {
    let cwd = match std::env::current_dir() {
        Ok(c) => c,
        Err(_) => return false,
    };
    cwd.join(".narou").is_dir()
}

pub fn cmd_help() {
    logger::without_logging(|| {
        let stdout = io::stdout();
        let mut out = stdout.lock();

        if is_initialized() {
            display_help(&mut out);
        } else {
            display_help_first_time(&mut out);
        }
    });
}

fn display_help(out: &mut dyn Write) {
    let _ = writeln!(out, "{}", HEADER);
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        " {}",
        Style::bold_green("Usage: narou <command> [arguments...] [options...]")
    );
    let _ = writeln!(
        out,
        "              [--no-color] [--multiple] [--time] [--backtrace]"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, " コマンドの簡単な説明:");

    for cmd in COMMANDS {
        let padded = format!("{:<12}", cmd.name);
        let _ = writeln!(out, "   {} {}", Style::bold_green(&padded), cmd.oneline);
    }

    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "  各コマンドの詳細は narou <command> -h を参照してください。"
    );
    let _ = writeln!(out, "  各コマンドは先頭の一文字か二文字でも指定できます。");
    let _ = writeln!(
        out,
        "  (e.g. `narou {} n4259s', `narou {} musyoku')",
        Style::bold_yellow("d"),
        Style::bold_yellow("fr")
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "  {}",
        Style::underline(&Style::bold("Global Options:"))
    );
    let _ = writeln!(out, "    --no-color   カラー表示を無効にする");
    let _ = writeln!(
        out,
        "    --multiple   引数の区切りにスペースの他に\",\"も使えるようにする"
    );
    let _ = writeln!(out, "    --time       実行時間表示");
    let _ = writeln!(out, "    --backtrace  エラー発生時詳細情報を表示");
}

fn display_help_first_time(out: &mut dyn Write) {
    let _ = writeln!(out, "{}", HEADER);
    let _ = writeln!(out);
    let _ = writeln!(out, " {}", Style::bold_green("Usage: narou init"));
    let _ = writeln!(out);
    let _ = writeln!(out, "   まだこのフォルダは初期化されていません。");
    let _ = writeln!(
        out,
        "   {} コマンドを実行して初期化を行いましょう。",
        Style::bold_yellow("narou init")
    );
}

struct CmdHelp {
    banner: &'static str,
    description: &'static str,
    options: &'static [CmdOption],
}

struct CmdOption {
    short: Option<&'static str>,
    long: &'static str,
    arg: Option<&'static str>,
    help: &'static str,
}

const fn opt(
    short: Option<&'static str>,
    long: &'static str,
    arg: Option<&'static str>,
    help: &'static str,
) -> CmdOption {
    CmdOption {
        short,
        long,
        arg,
        help,
    }
}

const DOWNLOAD_HELP: CmdHelp = CmdHelp {
    banner: "[<target> <target2> ...] [options]",
    description: "\
  ・ダウンロードしたい小説のNコードもしくはURLを指定して下さい。
  ・対応サイトは小説家になろう(小説を読もう)、ノクターンノベルズ、ムーンライトノベルズ、Arcadia、ハーメルン、暁、カクヨムです。
  ・ArcadiaのURLを入力するときは\" \"で囲って下さい。
  ・ダウンロード終了後に変換処理を行います。ダウンロードのみする場合は-nオプションを指定して下さい。
  ・すでにダウンロード済みの小説の場合は何もしません。
  ・--remove オプションをつけてダウンロードすると、ダウンロード（とその後の変換、送信）が終わったあと削除します。データベースのインデックスを外すだけなので、変換した書籍データは残ったままになります。ファイルを全て消す場合は手動で削除する必要があります。
  ・--mail オプションをつけてダウンロードすると、ダウンロード後にメールで送信します。
  ・NコードもURLも指定しなかった場合、対話モード移行します。

  Examples:
    narou download n9669bk
    narou download http://ncode.syosetu.com/n9669bk/
    narou download n9669bk http://ncode.syosetu.com/n4259s/
    narou download 0 1 -f
    narou download n9669bk -n
    narou download n6864bt --remove",
    options: &[
        opt(Some("-f"), "--force",         None, "全話を強制再ダウンロードする"),
        opt(Some("-n"), "--no-convert",    None, "変換をせずダウンロードのみ実行する"),
        opt(Some("-z"), "--freeze",        None, "ダウンロードが終了したあと凍結する"),
        opt(Some("-r"), "--remove",        None, "ダウンロードが終了したあと削除する"),
        opt(Some("-m"), "--mail",          None, "ダウンロードが終了したあとメールで送信する"),
    ],
};

const UPDATE_HELP: CmdHelp = CmdHelp {
    banner: "[<target> ...] [options]",
    description: "\
  ・管理対象の小説を更新します。
    更新したい小説のNコード、URL、タイトル、IDもしくは別名を指定して下さい。
    IDは narou list を参照して下さい。
  ・対象を指定しなかった場合、すべての小説の更新をチェックします。
  ・一度に複数の小説を指定する場合は空白で区切って下さい。
  ・標準入力から渡されたID/URL/Nコード/タイトル/別名も対象として解釈します。
  ・全て更新する場合、convert.no-openが設定されていなくても保存フォルダは開きません。

  Examples:
    narou update               # 全て更新
    narou u                    # 短縮コマンド
    narou update 0 1 2 4
    narou update n9669bk 異世界迷宮で奴隷ハーレムを
    narou update http://ncode.syosetu.com/n9669bk/

    # foo タグが付いた小説と bar タグが付いた小説を更新(タグのOR指定)
    narou u foo bar

    # foo タグ及び bar タグが両方付いた小説のみ更新(タグのAND指定)
    narou tag foo bar | narou u
    narou l -t \"foo bar\" | narou u   # こっちでも同じ(覚えやすい方を使う)",
    options: &[
        opt(
            Some("-n"),
            "--no-convert",
            None,
            "変換をせずアップデートのみ実行する",
        ),
        opt(
            Some("-a"),
            "--convert-only-new-arrival",
            None,
            "新着がある場合のみ変換を実行する",
        ),
        opt(
            None,
            "--gl",
            Some("[OPT]"),
            "データベースに最新話掲載日を反映させる\n                             |    OPT   |          概要\n                             | 指定なし | 全ての小説を対象にする\n                             |   narou  | なろうAPIを使える小説のみ対象\n                             |   other  | なろうAPIが使えない小説のみ対象",
        ),
        opt(Some("-f"), "--force", None, "凍結済みも更新する"),
        opt(
            Some("-s"),
            "--sort-by",
            Some("KEY"),
            "更新順を指定したキーでソートする",
        ),
        opt(
            Some("-i"),
            "--ignore-all",
            None,
            "引数なし時の全更新を無効化する",
        ),
    ],
};

const CONVERT_HELP: CmdHelp = CmdHelp {
    banner: "<target> [<target2> ...] [options]",
    description: "\
  ・指定した小説を縦書き用に整形及びEPUB、MOBIに変換します。
  ・変換したい小説のNコード、URL、タイトルもしくはIDを指定して下さい。
    IDは narou list を参照して下さい。
  ・一度に複数の小説を指定する場合は空白で区切って下さい。
  ※-oオプションがない場合、[作者名] 小説名.txtが小説の保存フォルダに出力されます
  ・管理小説以外にもテキストファイルを変換出来ます。
    テキストファイルのファイルパスを指定します。
  ※複数指定した場合に-oオプションがあった場合、ファイル名に連番がつきます。
  ・MOBI化する場合は narou setting device=kindle をして下さい。
  ・device=kobo の場合、.kepub.epub を出力します。

  Examples:
    narou convert n9669bk
    narou convert http://ncode.syosetu.com/n9669bk/
    narou convert 異世界迷宮で奴隷ハーレムを
    narou convert 1 -o \"ハーレム -変換済み-.txt\"
    narou convert mynovel.txt --enc sjis",
    options: &[
        opt(
            Some("-o"),
            "--output",
            Some("FILE"),
            "出力ファイル名を指定する。フォルダパス部分は無視される",
        ),
        opt(None, "--make-zip", None, "i文庫用のzipファイルを作る"),
        opt(
            Some("-e"),
            "--enc",
            Some("ENCODING"),
            "テキストファイル指定時の文字コードを指定する。デフォルトはUTF-8",
        ),
        opt(None, "--no-epub", None, "EPUB書き出しを行わない"),
        opt(None, "--no-mobi", None, "MOBI変換を行わない"),
        opt(None, "--no-strip", None, "MOBIのstripを行わない"),
        opt(None, "--no-zip", None, "i文庫用zipファイルを作らない"),
        opt(
            None,
            "--no-open",
            None,
            "変換終了後に保存フォルダを開かない",
        ),
        opt(Some("-i"), "--inspect", None, "小説状態調査ログを表示する"),
        opt(
            Some("-v"),
            "--verbose",
            None,
            "AozoraEpub3・kindlegenの出力を表示する",
        ),
        opt(None, "--ignore-default", None, "default.* 設定を無視する"),
        opt(None, "--ignore-force", None, "force.* 設定を無視する"),
    ],
};

const LIST_HELP: CmdHelp = CmdHelp {
    banner: "[<limit>] [options]",
    description: "\
  ・現在管理している小説の一覧を表示します
  ・表示されるIDは各コマンドで指定することで小説名等を入力する手間を省けます
  ・個数を与えることで、最大表示数を制限できます(デフォルトは全て表示)
  ・narou listのデフォルト動作を narou s default_arg.list= で設定すると便利です
  ・パイプで他のnarouコマンドに繋ぐとID入力の代わりにできます

  Examples:
    narou list             # IDの小さい順に全て表示
    narou list 10 -r       # IDの大きい順に10件表示
    narou list 5 -l        # 最近更新のあった5件表示
    narou list 10 -rl      # 古い順に10件表示
    narou list -f ss       # 短編小説だけ表示
    narou list --sort-by length         # 文字数でソート

    # 小説家になろうの小説のみを表示
    narou list --site --grep 小説家になろう
    narou l -sg 小説家になろう    # 上記と同じ意味",
    options: &[
        opt(
            Some("-l"),
            "--latest",
            None,
            "最近更新のあった順に小説を表示する",
        ),
        opt(None, "--gl", None, "更新日ではなく最新話掲載日を使用する"),
        opt(Some("-r"), "--reverse", None, "逆順に表示する"),
        opt(Some("-u"), "--url", None, "小説の掲載ページも表示する"),
        opt(
            Some("-k"),
            "--kind",
            None,
            "小説の種別（短編／連載）も表示する",
        ),
        opt(Some("-s"), "--site", None, "掲載サイトも表示する"),
        opt(Some("-a"), "--author", None, "作者名も表示する"),
        opt(
            Some("-f"),
            "--filter",
            Some("VAL"),
            "フィルターを設定する(series/ss/frozen/nonfrozen)",
        ),
        opt(
            Some("-g"),
            "--grep",
            Some("VAL"),
            "検索文字列を指定する(- prefixでNOT)",
        ),
        opt(Some("-t"), "--tag", Some("[TAGS]"), "タグ表示/フィルタ"),
        opt(Some("-e"), "--echo", None, "パイプ時も人間可読出力"),
        opt(
            None,
            "--sort-by",
            Some("KEY"),
            "ソートキーを指定する(id/title/author/last_update/general_lastup/sitename/novel_type/length/last_check_date/tags/general_all_no/status/toc_url/new_arrivals_date)",
        ),
    ],
};

const SETTING_HELP: CmdHelp = CmdHelp {
    banner: "[<name>=<value> ...] [options]\n       --burn <target> [<target2> ...]",
    description: "\
  ・各コマンドの設定の変更が出来ます。
  ・Global な設定はユーザープロファイルに保存され、すべての narou コマンドで使われます
  ・下の一覧は一部です。すべてを確認するには -a オプションを付けて確認して下さい
  ・default. で始まる設定は、setting.ini で未設定時の項目の挙動を指定することが出来ます
  ・force. で始まる設定は、setting.ini や default.* 等の指定を全て無視して項目の挙動を強制出来ます

  Examples:
    narou setting --list                 # 現在の設置値一覧を表示
    narou setting convert.no-open=true   # 値を設定する
    narou setting convert.no-epub=       # 右辺に何も書かないとその設定を削除出来る
    narou setting device                 # 変数名だけ書くと現在の値を確認出来る",
    options: &[
        opt(Some("-l"), "--list", None, "現在の設定値を確認する"),
        opt(
            Some("-a"),
            "--all",
            None,
            "設定できる全ての変数名を表示する",
        ),
        opt(
            None,
            "--burn",
            None,
            "指定した小説の未設定項目に共通設定を焼き付ける",
        ),
    ],
};

const REMOVE_HELP: CmdHelp = CmdHelp {
    banner: "<target> [<target2> ...] [options]",
    description: "\
  ・削除したい小説のNコード、URL、タイトルもしくはIDを指定して下さい。
    IDは narou list を参照して下さい。
  ・一度に複数の小説を指定する場合は空白で区切って下さい。
  ・削除確認をスキップするには -y オプションを有効にして下さい。
  ・削除するのはデータベースのインデックスだけで、変換済みテキストファイルやMOBIファイル等はそのまま残ります。ファイルをすべて削除する場合は --with-file オプションを指定して下さい。

  Examples:
    narou remove n9669bk
    narou remove http://ncode.syosetu.com/n9669bk/
    narou remove n9669bk http://ncode.syosetu.com/n4259s/
    narou remove 0 1 -y
    narou remove n9669bk --with-file   # ファイルも完全に削除する
    narou remove --all-ss              # 短編小説をすべて削除する
    narou r 0 -wy    # ID:0を確認メッセージなしにファイルも含めて完全に削除する",
    options: &[
        opt(Some("-y"), "--yes",       None, "削除確認メッセージを表示しない"),
        opt(Some("-w"), "--with-file", None, "小説の保存フォルダ・ファイルも全て削除する"),
        opt(None,       "--all-ss",    None, "短編小説をすべて削除する"),
    ],
};

const FREEZE_HELP: CmdHelp = CmdHelp {
    banner: "<target> [<target2> ...] [options]",
    description: "\
  ・指定した小説を凍結し、変更不可属性を付与します。
  ・凍結することでダウンロード、アップデート及び削除が出来なくなります。
  ・凍結済みの小説を指定した場合、凍結が解除されます。

  Examples:
    narou freeze --list
    narou freeze n9669bk
    narou freeze 0 1 musyoku",
    options: &[
        opt(Some("-l"), "--list", None, "凍結中小説の一覧を表示"),
        opt(None, "--on", None, "現在の状態にかかわらず凍結する"),
        opt(None, "--off", None, "現在の状態にかかわらず解除する"),
    ],
};

const TAG_HELP: CmdHelp = CmdHelp {
    banner: "<option> <tagname> <target> [<target2> ...]\n       <tagname> [<tagname2> ...]",
    description: "\
  ・小説にタグを設定します。設定個数の上限はありません
  ・タグ名にはスペース以外の文字が使えます(大文字小文字区別)
  ・タグには自動で色がつきます。自分で指定する場合は--colorを指定して下さい
  ・一部特殊なタグがあります。設定することでlistコマンドに反映されます
      - end: 小説が完結状態
      - 404: 掲載サイトから削除された状態
  ・設定したタグは他のコマンドで指定することで、小説ID指定の代わりにすることができます

  Examples:
    narou tag --add fav 0 2     # ID:0と2の小説にfavタグを設定(追加)
    narou t -a fav 0 2          # もしくはこの様に書けます
    narou t -a \"fav later\" 0 2  # 一度に複数のタグを指定出来ます
    narou t -a fav -c red 0     # favというタグを赤色で設定する
    narou tag --delete fav 2    # ID:2の小説のfavタグを外す
    narou t -d fav 2

    narou tag end               # endタグ(完結)の付いている小説の一覧を表示
    narou tag fav later         # fav,laterタグ両方付いている小説を表示
    narou tag                   # 何も指定しない場合、存在するタグ一覧を表示",
    options: &[
        opt(Some("-a"), "--add", Some("TAGS"), "タグを追加する"),
        opt(Some("-d"), "--delete", Some("TAGS"), "タグを外す"),
        opt(Some("-c"), "--color", Some("COL"), "タグの色を指定する"),
        opt(None, "--clear", None, "全てのタグを削除する"),
    ],
};

const WEB_HELP: CmdHelp = CmdHelp {
    banner: "[options...]",
    description: "\
  ・WEBアプリケーション用サーバを起動します
  ・小説の管理及び設定をブラウザで行うことができます
  ・--port を指定しない場合、ポートは初回起動時にランダムで設定します
    (以降同じ設定を引き継ぎます)
  ・サーバ起動後にブラウザを立ち上げます
  ・サーバの停止はコンソールで Ctrl+C を入力します
  ・Windows では --hide-console でコンソールを出さずにタスクトレイ常駐できます

  Examples:
    narou web   # サーバ起動(ポートはランダム。ポート設定保存)
    narou web -p 4567   # ポート4567で起動(保存はされない)
    narou web --hide-console   # Windows のタスクトレイに常駐

    # 先に決めておく
    narou s server-port=8000
    narou web   # ポート8000で起動",
    options: &[
        opt(Some("-p"), "--port", Some("PORT"), "起動するポートを指定"),
        opt(
            Some("-n"),
            "--no-browser",
            None,
            "起動時にブラウザは開かない",
        ),
        opt(
            None,
            "--hide-console",
            None,
            "Windows でコンソールを隠し、タスクトレイ常駐で起動",
        ),
    ],
};

const INIT_HELP: CmdHelp = CmdHelp {
    banner: "[options]",
    description: "\
  ・現在のフォルダを小説格納用フォルダとして初期化します。
  ・初期化されるまでは他のコマンドは使えません。

  Examples:
    narou init
    narou init -p /opt/narou/aozora    # AozoraEpub3 のフォルダを直接指定
    narou init -p :keep                # 設定済みと同じ場所を指定(既に初期化済の場合)

    # 行の高さの調整
    narou init --line-height 1.8       # 行の高さを1.8emに設定(1.8文字分相当)",
    options: &[
        opt(
            Some("-p"),
            "--path",
            Some("FOLDER"),
            "指定したフォルダの AozoraEpub3 を利用する",
        ),
        opt(
            Some("-l"),
            "--line-height",
            Some("SIZE"),
            "行の高さを変更する(単位em)。オススメは1.8",
        ),
    ],
};

const DIFF_HELP: CmdHelp = CmdHelp {
    banner: "[<target>] [options]",
    description: "\
  ・指定した小説の更新前後の変更点の差分を表示します。
  ・対象小説を指定しなかった場合は直前に更新した小説の差分を表示します。
  ・好きな差分表示プログラムを使いたい場合は difftool を設定して変更できます。

  Examples:
    narou diff          # 直前に更新した小説の差分を表示
    narou diff 6
    narou diff 6 -n 2   # 最新から2番目の差分との比較
    narou diff 6 -2     # -n 2 の省略した記述方法
    narou diff 6 2013.02.21@01.39.46   # 差分を直接指定
    narou diff 6 -l     # 過去にどの話数の差分があるのかを確認
    narou setting difftool=\"C:\\Program Files\\WinMerge\\WinMergeU.exe\"
    narou setting difftool.arg='-u %OLD %NEW'",
    options: &[
        opt(Some("-n"), "--number", Some("NUM"), "差分番号(1=最新)"),
        opt(Some("-l"), "--list", None, "差分一覧を表示"),
        opt(Some("-c"), "--clean", None, "指定小説の差分全削除"),
        opt(None, "--all-clean", None, "凍結以外の全差分削除"),
        opt(None, "--no-tool", None, "外部diffツールを使わない"),
    ],
};

const SEND_HELP: CmdHelp = CmdHelp {
    banner: "[<device>] [<target> ...] [options]",
    description: "\
  ・<target>で指定した小説の電子書籍データを<device>で指定した端末に送信します
  ・<device>には現在 kindle, kobo, epub, ibunko, reader, ibooks が指定出来ます
  ・narou setting device=<device>としておけば、<device>の入力を省略できます
    また、convertコマンドで変換時に(端末がPCに接続されていれば)自動でデータを送信するようになります
  ・送信時はファイルのタイムスタンプを端末のものと比べて新しければ送信します
  ・<target>を省略した場合、管理している小説全てが送信対象になります
  ・<target>にhotentryを指定した場合、最新のhotnetryを送信します

  Examples:
    narou send kindle 6
    narou send kobo 6

    # <device>の省略
    narou setting device=kindle
    narou send 6

    narou send      # 端末のファイルより新しいファイルがあれば送信
    narou send --without-freeze   # 凍結済は対象外に
    narou s send.without-freeze=true   # 常に凍結済みを対象外に設定",
    options: &[
        opt(
            Some("-w"),
            "--without-freeze",
            None,
            "凍結済み小説を送信対象から除外する",
        ),
        opt(
            Some("-f"),
            "--force",
            None,
            "タイムスタンプに関わらず強制送信する",
        ),
        opt(
            Some("-b"),
            "--backup-bookmark",
            None,
            "ブックマークをバックアップする(KindlePW)",
        ),
        opt(
            Some("-r"),
            "--restore-bookmark",
            None,
            "ブックマークを復元する",
        ),
    ],
};

const MAIL_HELP: CmdHelp = CmdHelp {
    banner: "[<target> ...] [options]",
    description: "\
  ・変換したEPUB/MOBIをメールで送信します。
  ・主にSend to Kindleを使うためのコマンドです。
  ・<target>で指定した小説の電子書籍データメールで送信します。
  ・<target>を省略した場合、新着があった小説を全て送信します。
  ・メールの送信設定は、mail_setting.yamlファイルを編集します。
    (初めてコマンドを使うときに自動で作成されます)
  ・添付ファイル名は mail_setting.yaml の attachment_filename_pattern / attachment_filename_replacement、
    または narou setting の mail.attachment-filename-pattern / mail.attachment-filename-replacement で正規表現置換できます。
    置換対象は添付する電子書籍のファイル名だけです。フォルダ名は含みません。
    mail_setting.yaml 側の設定が narou setting 側より優先されます。
    置換結果が空文字になる場合は、元のファイル名をそのまま使います。
    例: [作者名]タイトル.epub -> タイトル.epub
      narou setting mail.attachment-filename-pattern='^\\[[^\\]]+\\](.*)$'
      narou setting mail.attachment-filename-replacement='$1'
  ・<target>にhotentryを指定した場合、最新のhotentryを送信します。

  Examples:
    narou mail 6         # 新着関係なくメール(送信済みフラグは立つ)

    narou update
    narou mail           # updateで新着があった小説を全てメール

    narou mail --force   # 凍結済以外の全ての小説を強制的にメール(使い方に注意)",
    options: &[opt(Some("-f"), "--force", None, "全ての小説を強制的に送信")],
};

const ALIAS_HELP: CmdHelp = CmdHelp {
    banner: "[<alias_name>=<target> ...] [options]",
    description: "\
  ・小説に別名を付けて、<target>の代わりに使えるようにします
  ・別名に使える文字列は半角のアルファベットと数字と_(アンダーバー)だけです
  ・指定した別名が既に存在していた場合は上書きされます
  ・<alias_name>= のように = の右辺を指定しなかった場合は設定した別名を解除します
  ・<target>には、ID、タイトル、NコードもしくはURLが指定出来ます
  ・別名はコマンド用なので、リスト表示に使うタイトルには反映されません
  ・別名はupdateコマンド以外でも、<target>が指定出来る箇所では全て使えます

  Examples:
    narou alias musyoku=0
    narou alias musyoku=無職転生
    narou alias --list
    narou alias musyoku=   # 削除",
    options: &[opt(Some("-l"), "--list", None, "現在の別名一覧を表示")],
};

const INSPECT_HELP: CmdHelp = CmdHelp {
    banner: "[<target> ...]",
    description: "\
  ・引数を指定しなかった場合は直前に変換した小説の状態調査状況ログを表示します。
  ・小説を指定した場合はその小説のログを表示します。
  ・narou setting convert.inspect=true とすれば変換時に常に表示されるようになります。

  Examples:
    narou inspect     # 直前の変換時のログを表示
    narou inspect 6   # ログを表示したい小説を指定する",
    options: &[],
};

const FOLDER_HELP: CmdHelp = CmdHelp {
    banner: "<target> [<target2> ...] [options]",
    description: "\
  ・指定した小説データの保存フォルダを開きます
  ・複数指定した場合は、複数のフォルダが一気に開きます
  ・デフォルトではフォルダを開きますが、--no-open を付けると
    開かずに保存フォルダまでのパスのみを表示します

  Examples:
    narou folder 0
    narou folder n9669bk
    narou folder 0 -n    # パスのみ表示",
    options: &[opt(
        Some("-n"),
        "--no-open",
        None,
        "フォルダを開かずパスのみ表示する",
    )],
};

const BROWSER_HELP: CmdHelp = CmdHelp {
    banner: "<target> [<target2> ...] [options]",
    description: "\
  ・指定した小説データの掲載ページをブラウザで開きます
  ・複数指定した場合は、複数の掲載ページが一気に開きます
  ・--vote オプションが指定された場合、最新の話の感想入力画面が開きます

  Examples:
    narou browser 0
    narou browser n9669bk
    narou browser 0 --vote",
    options: &[opt(
        Some("-v"),
        "--vote",
        None,
        "感想ページを開く(なろうのみ)",
    )],
};

const BACKUP_HELP: CmdHelp = CmdHelp {
    banner: "<target> [<target2> ...]",
    description: "\
  ・指定した小説のバックアップを作成します。
  ・バックアップファイルはZIP圧縮され、小説保存フォルダ直下のbackupフォルダに保存されます。
  ・バックアップ対象は、バックアップファイル以外の小説保存フォルダにあるファイル全てが対象です。

  Examples:
    narou backup 0
    narou backup n9669bk",
    options: &[],
};

const CSV_HELP: CmdHelp = CmdHelp {
    banner: "[options]",
    description: "\
  ・現在管理している小説の情報をCSV形式で出力したり、逆にインポートが出来ます
  ・インポートするCSVファイルには最低限 url というヘッダーが必要です

  Examples:
    narou csv                 # CSV形式でそのまま表示
    narou csv -o novels.csv   # novels.csv というファイル名で保存
    narou csv -i novels.csv   # ファイルからインポート",
    options: &[
        opt(
            Some("-o"),
            "--output",
            Some("FILE"),
            "指定したファイル名で保存",
        ),
        opt(
            Some("-i"),
            "--import",
            Some("FILE"),
            "指定したファイルからインポート",
        ),
    ],
};

const CLEAN_HELP: CmdHelp = CmdHelp {
    banner: "[<target> ...] [options]",
    description: "\
  ・<target>の小説のゴミファイルを削除します
  ・ゴミファイルは、目次内には存在しないraw/*.txt, raw/*.html, 本文/*.yamlが対象になります
  ・<target>を省略した場合、直前に変換した小説が対象になります
  ・未凍結の小説全てのゴミファイルを削除したい場合は --all を使います

  Examples:
    narou clean 0
    narou clean
    narou clean --all
    narou clean --all -f    # 実際に削除",
    options: &[
        opt(Some("-f"), "--force", None, "実際に削除する"),
        opt(Some("-n"), "--dry-run", None, "表示のみ(削除しない)"),
        opt(Some("-a"), "--all", None, "全小説を対象にする"),
    ],
};

const ILLUST_HELP: CmdHelp = CmdHelp {
    banner: "<sub> [<target> ...] [options]",
    description: "\
  ・挿絵ストア (.illustration_cache.yaml) の運用補助コマンドです。
  ・<sub> に次のいずれかを指定します。サブコマンド省略時はこの help を表示します。
      orphan    どの作品からも参照されていない未使用の 挿絵/* を列挙します。-f で実際に削除します。
      migrate   旧形式のファイル名 (<話数>-<連番>.ext や URL 末尾名) を
                ハッシュ名とソースマップへ一括移行します。
      fix-ext   マジックバイト判定で .jpg / .png 等を実体に合わせて改名します。
      rebuild   挿絵/ と raw/*.html から .illustration_cache.yaml を再構築します。
      s3-push   挿絵を S3 互換ストレージ (Wasabi など) へ転送します。既定は件数と
                容量を確認するのみで、-f で実行します。
      s3-verify ローカルの挿絵と S3 の内容をバイト単位で照合します。
      s3-dedup  旧 挿絵/ 配置の S3 オブジェクトを重複排除プールへ移行し、
                残った旧配置を整理します。既定は件数を確認するのみの dry-run です。
  ・s3-push / s3-verify / s3-dedup はライブラリ全体が対象です (s3.asset-backend=s3 と
    S3 の接続情報が必要。<target> は使いません)。
  ・<target> を省略した場合、直前に変換した小説が対象になります。
  ・全小説を対象にしたい場合は --all を使います。
  ・削除・改名・移行はいずれも既定で dry-run です (-f を付けると実行します)。

  Examples:
    narou illust orphan
    narou illust orphan --all
    narou illust orphan 1 -f       # 実際に削除
    narou illust migrate 1
    narou illust fix-ext --all -f
    narou illust rebuild --all
    narou illust s3-push           # 転送対象の件数と容量を確認
    narou illust s3-push -f        # S3 へ転送
    narou illust s3-verify         # ローカルと S3 を照合
    narou illust s3-dedup          # 重複排除プールへの移行対象件数を確認
    narou illust s3-dedup -f       # 移行して旧 挿絵/ 配置を整理",
    options: &[
        opt(
            Some("-f"),
            "--force",
            None,
            "実際に変更する (削除/改名/移行/転送)",
        ),
        opt(Some("-a"), "--all", None, "全小説を対象にする"),
    ],
};

const AUTHOR_HELP: CmdHelp = CmdHelp {
    banner: "<sub> [options]",
    description: "\
  ・追跡する作者ページを管理し、新規作品をまとめて取得します。
  ・登録した作者は `narou update` のたびに確認され、未登録の作品があれば追加されます。
  ・<sub> に次のいずれかを指定します。
      add <URL>            作者ページの URL を追跡対象に追加する
      list                 追跡中の作者を一覧表示する
      remove <URL|番号>    指定した作者の追跡を解除する (URL または list の番号)
      check                登録済みの全作者を今すぐ確認し、新規作品を取得する

  Examples:
    narou author add https://mypage.syosetu.com/2842627/
    narou author list
    narou author check --dry-run   # 追加対象 URL のみ確認
    narou author check
    narou author remove 1",
    options: &[opt(
        None,
        "--dry-run",
        None,
        "追加対象の作品 URL を表示するのみで取得しない (check 用)",
    )],
};

const DB_HELP: CmdHelp = CmdHelp {
    banner: "<sub> [options]",
    description: "\
  ・SQLite 管理データベースの検証・保守コマンドです。
  ・<sub> に次のいずれかを指定します。
      verify           データベースの整合性 (SQLite 構造・CRC-32) を検証する
      export-yaml      現在の管理状態を従来互換の YAML / TXT 形式で書き出す
      vacuum           不要な内部データを回収し、データベースファイルを最適化する
      repair-freeze    旧ビルドが残した freeze.yaml.imported-* から凍結状態を復旧する (解除はしない)
      repair-sections  残存する本文ファイルから目次・本文の世代不整合を修復する (対象省略時は全通常作品)

  Examples:
    narou db verify
    narou db vacuum
    narou db export-yaml --out ./backup-yaml
    narou db export-yaml --in-place
    narou db repair-freeze --dry-run
    narou db repair-sections 1 --dry-run",
    options: &[
        opt(
            None,
            "--out",
            Some("DIR"),
            "export-yaml の出力先フォルダ (既定: narou-yaml-export)",
        ),
        opt(
            None,
            "--in-place",
            None,
            "export-yaml を実配置へ書き戻し、YAML モードへ切り替える",
        ),
        opt(
            None,
            "--dry-run",
            None,
            "変更予定の内容のみ表示する (repair-freeze / repair-sections 用)",
        ),
    ],
};

const HIDDEN_HELP: CmdHelp = CmdHelp {
    banner: "<sub> [<target> ...] [options]",
    description: "\
  ・作品・タグ・作者・サイトを通常の一覧表示から隠します。
  ・更新・変換・バックアップなどの内部処理では非表示作品も対象になります。
  ・非表示にした作品は `narou list --show-hidden` で確認できます。
  ・<sub> に次のいずれかを指定します。
      add     指定した対象を非表示にする
      remove  指定した対象の非表示を解除して表示に戻す
      list    現在の非表示設定を一覧表示する
      clear   すべての非表示設定を解除する

  Examples:
    narou hidden add 123 --tag 秘密
    narou hidden add --site kakuyomu.jp
    narou hidden remove --tag 秘密
    narou hidden list
    narou hidden clear
    narou list --show-hidden",
    options: &[
        opt(None, "--tag", Some("TAG"), "対象のタグ名 (複数指定可)"),
        opt(None, "--author", Some("AUTHOR"), "対象の作者名 (複数指定可)"),
        opt(
            None,
            "--site",
            Some("SITE"),
            "対象のサイトドメインまたはサイト名 (複数指定可)",
        ),
    ],
};

const VIRTUAL_HELP: CmdHelp = CmdHelp {
    banner: "<sub> [options]",
    description: "\
  ・複数の実小説を 1 つのバーチャル小説 (ncode: vs_<ID>) としてまとめます。
  ・メンバー作品は通常の一覧から隠れ、変換時に登録順で結合されます。
  ・バーチャル小説にはタグ vs_<ID> が自動付与されるため、`narou hidden` で非表示にもできます。
  ・バーチャル小説を削除してもメンバー作品自体は残ります。
  ・<sub> に次のいずれかを指定します。
      add --title <題名> <member> ...  既存作品をまとめてバーチャル小説を登録する
      list                             登録済みのバーチャル小説とメンバー一覧を表示する
      order <target> <order>           メンバーの並び順を変更する (1 始まり、全件カンマ区切り)
      append <target> <member> ...     既存のバーチャル小説の末尾にメンバーを追加する
      attribute <target> <小説|漫画>   混在するバーチャル小説の属性タグを変更する
      remove <target>                  バーチャル小説の登録を解除する (メンバーは残る)

  Examples:
    narou virtual add --title \"まとめ本\" --author \"作者\" --site カクヨム 1 2 3
    narou virtual list
    narou virtual order vs_1 2,1,3
    narou virtual append vs_1 4
    narou virtual attribute vs_1 漫画
    narou virtual remove vs_1",
    options: &[
        opt(
            None,
            "--title",
            Some("TITLE"),
            "バーチャル小説のタイトル (add 必須)",
        ),
        opt(None, "--author", Some("AUTHOR"), "作者名 (add 用)"),
        opt(None, "--site", Some("SITE"), "表示サイト名 (add 用)"),
        opt(None, "--domain", Some("DOMAIN"), "ドメイン名 (add 用)"),
        opt(None, "--tag", Some("TAG"), "付与するタグ (add 用、複数指定可)"),
        opt(
            None,
            "--attribute",
            Some("ATTR"),
            "混在時の属性タグ: 小説 または 漫画 (add 用)",
        ),
    ],
};

const LOGIN_HELP: CmdHelp = CmdHelp {
    banner: "<sub> [options]",
    description: "\
  ・ログインが必要なサイトの Cookie を、ブラウザのある端末から受け取ります。
  ・Cookie の取得は別実行ファイル narou_rs_login が担当します。
      narou_rs_login <サイト>                # ブラウザを開いてログインし保存
      narou_rs_login <サイト> --list         # 保存済みの確認
      narou_rs_login <サイト> --export FILE  # 別端末へ持ち込む書き出し (YAML)
      narou_rs_login <サイト> --clear        # 削除
  ・このコマンドは取得済みの Cookie を本ライブラリへ取り込み・管理します。
      保存時は暗号化され (.narou/login.key または NAROU_RS_LOGIN_KEY の鍵)、
      書き出しファイルも --passphrase 指定時は暗号化されます。
      Web UI の「環境設定」→「ログイン」タブからも取り込みや Cookie ヘッダーの貼り付け登録が行えます。
  ・<sub> に次のいずれかを指定します。
      list                                   保存済みのサイトとログイン一覧 (値は伏せて表示)
      import <ファイル>                      書き出しファイル (YAML) を取り込む
      export <ファイル>                      保存済みの情報を書き出しファイルへ出力
      rename <サイト> <番号> <新しい名前>    保存済みログインの表示名を変更する (空文字で解除)
      order <サイト> <並び順>                1 サイト分の試行順を変更する (1 始まり・カンマ区切り)
      clear [<サイト>] [--index <番号>]      1 サイト分、--index で 1 件だけ、引数なしですべて削除

  Examples:
    narou login list
    narou login import login.yaml --passphrase correct-horse-battery
    narou login import login.yaml --name サブ垢
    narou login import login.yaml --replace
    narou login export login.yaml --passphrase correct-horse-battery
    narou login rename www.pixiv.net 2 サブ垢
    narou login order ncode.syosetu.com 2,1
    narou login clear ncode.syosetu.com --index 2
    narou login clear ncode.syosetu.com
    narou login clear

  Notes:
    書き出し時の --passphrase は 8 文字以上にしてください (空文字・短い値は拒否されます)。",
    options: &[
        opt(
            None,
            "--passphrase",
            Some("<pass>"),
            "書き出し/取り込みの暗号化パスフレーズ",
        ),
        opt(
            None,
            "--replace",
            None,
            "取り込みに含まれないサイトの情報を削除する (import 用)",
        ),
        opt(
            None,
            "--name",
            Some("<name>"),
            "取り込むログインに付ける表示名 (import 用)",
        ),
        opt(
            None,
            "--clear-text",
            None,
            "パスフレーズ指定時でも平文で書き出す (export 用)",
        ),
        opt(
            None,
            "--index",
            Some("<n>"),
            "削除する 1 始まりの位置 (clear 用)",
        ),
    ],
};

const API_HELP: CmdHelp = CmdHelp {
    banner: "<sub> [options]",
    description: "\
  ・外部公開 API (/api/v1 および /api/v2) に入るための Bearer トークンを管理します。
  ・トークンは「Authorization: Bearer <トークン>」または「x-narou-api-token」ヘッダーで送ります。
  ・作成・確認・削除は設定ページの「外部API」タブからも行えます。
  ・仕様は docs/external-api.md を参照してください。

  Examples:
    narou api create 表生成
    narou api list
    narou api delete <ID>
    narou api info",
    options: &[],
};

const EXPORT_HELP: CmdHelp = CmdHelp {
    banner: "<target> [<target2> ...] [options]",
    description: "\
  ・指定した小説を別のライブラリへ移行できる ZIP アーカイブに書き出します。
  ・<target> には ID、URL、タイトル、Nコード、別名、またはバーチャル小説 (vs_<ID>) を指定できます。
  ・本文セクションの世代に不整合がある場合は警告を表示しますが、書き出し自体は続行します。

  Examples:
    narou export 1 2 -o novels.zip
    narou export n9669bk",
    options: &[opt(
        Some("-o"),
        "--output",
        Some("FILE"),
        "出力 ZIP パス (既定: カレントフォルダに narou-export-<日時>.zip)",
    )],
};

const IMPORT_HELP: CmdHelp = CmdHelp {
    banner: "<archive> [options]",
    description: "\
  ・`narou export` で作成した ZIP アーカイブから小説を取り込みます。
  ・同じ小説が既に存在する場合は、既定でスキップします。

  Examples:
    narou import novels.zip
    narou import novels.zip --overwrite",
    options: &[
        opt(
            None,
            "--overwrite",
            None,
            "既存の小説を上書きする (--skip とは併用不可)",
        ),
        opt(
            None,
            "--skip",
            None,
            "既存の小説をスキップして残す (既定、--overwrite とは併用不可)",
        ),
    ],
};

const EPUB_ORDER_HELP: CmdHelp = CmdHelp {
    banner: "<target> [<order>] [--reset]",
    description: "\
  ・EPUB に変換するときの話の並びだけを変更します。保存済みの目次 (取得順) は変わりません。
  ・<target> は小説のID、Nコード、URL、タイトル、別名、またはバーチャル小説 (vs_<ID>) です。
  ・<order> は元の位置 (1 始まり) をカンマ区切りで全件列挙します。
    新しく取得された話はカスタム順の末尾へ自動で追加されます。
  ・<order> と --reset の両方を省略すると現在の並びを表示します。
  ・バーチャル小説では全メンバーの話をまとめて 1 つの並びとして扱います。

  Examples:
    narou epub-order 1             # 現在の並びを表示
    narou epub-order 1 3,1,2       # 元の 3 話→1 話→2 話の順に並べ替え
    narou epub-order 1 --reset     # カスタム順を解除して取得順に戻す
    narou epub-order vs_1 4,1,2,3  # バーチャル小説を並べ替え",
    options: &[
        opt(None, "--reset", None, "カスタム順を解除して取得順に戻す"),
    ],
};

const LOG_HELP: CmdHelp = CmdHelp {
    banner: "[options] [<path>]",
    description: "\
  ・{{LOG_DIR}} に保存されたログを表示します。
  ・logging 設定が有効な場合のみ、ログは保存されます。
  ・<path> を指定しない場合、最新のログが表示されます。
  ・デフォルトでは末尾20行のログを表示します。

  Examples:
    narou s logging=true # ログの保存を有効にする

    narou log
    narou log -n 100     # 100行分のログを表示
    narou log -t         # tail -f オプションのようにログを流し続ける

    narou log log/narou.txt # 直接ファイルを指定可能

    # concurrency 設定（更新・変換同時実行）が有効時は変換ログが別ファイルに
    # 分かれるので、変換ログを表示したい場合は -c オプションを付ける
    # （指定しなかった場合は通常ログの方を表示）
    narou log -c         # 変換ログを表示",
    options: &[
        opt(Some("-n"), "--num", Some("NUM"), "表示する行数を指定する"),
        opt(Some("-t"), "--tail", None, "ログを流し続ける"),
        opt(
            Some("-c"),
            "--source-convert",
            None,
            "変換ログを表示する。<path> を直接指定した場合は無視",
        ),
    ],
};

const TRACE_HELP: CmdHelp = CmdHelp {
    banner: "",
    description: "\
  ・エラーが発生した際に保存されたバックトレースログを表示します。
  ・ログテキスト自体は {{TRACE_LOG_PATH}} に保存されています。",
    options: &[],
};

const VERSION_HELP: CmdHelp = CmdHelp {
    banner: "[options]",
    description: "  ・バージョンを表示します",
    options: &[opt(
        Some("-m"),
        "--more",
        None,
        "Java と AozoraEpub3 のバージョンも表示する",
    )],
};

struct CommandHelpEntry {
    name: &'static str,
    help: &'static CmdHelp,
}

const ALL_COMMAND_HELP: &[CommandHelpEntry] = &[
    CommandHelpEntry {
        name: "download",
        help: &DOWNLOAD_HELP,
    },
    CommandHelpEntry {
        name: "update",
        help: &UPDATE_HELP,
    },
    CommandHelpEntry {
        name: "list",
        help: &LIST_HELP,
    },
    CommandHelpEntry {
        name: "convert",
        help: &CONVERT_HELP,
    },
    CommandHelpEntry {
        name: "diff",
        help: &DIFF_HELP,
    },
    CommandHelpEntry {
        name: "setting",
        help: &SETTING_HELP,
    },
    CommandHelpEntry {
        name: "alias",
        help: &ALIAS_HELP,
    },
    CommandHelpEntry {
        name: "inspect",
        help: &INSPECT_HELP,
    },
    CommandHelpEntry {
        name: "send",
        help: &SEND_HELP,
    },
    CommandHelpEntry {
        name: "folder",
        help: &FOLDER_HELP,
    },
    CommandHelpEntry {
        name: "browser",
        help: &BROWSER_HELP,
    },
    CommandHelpEntry {
        name: "remove",
        help: &REMOVE_HELP,
    },
    CommandHelpEntry {
        name: "freeze",
        help: &FREEZE_HELP,
    },
    CommandHelpEntry {
        name: "tag",
        help: &TAG_HELP,
    },
    CommandHelpEntry {
        name: "web",
        help: &WEB_HELP,
    },
    CommandHelpEntry {
        name: "mail",
        help: &MAIL_HELP,
    },
    CommandHelpEntry {
        name: "backup",
        help: &BACKUP_HELP,
    },
    CommandHelpEntry {
        name: "csv",
        help: &CSV_HELP,
    },
    CommandHelpEntry {
        name: "clean",
        help: &CLEAN_HELP,
    },
    CommandHelpEntry {
        name: "illust",
        help: &ILLUST_HELP,
    },
    CommandHelpEntry {
        name: "author",
        help: &AUTHOR_HELP,
    },
    CommandHelpEntry {
        name: "db",
        help: &DB_HELP,
    },
    CommandHelpEntry {
        name: "hidden",
        help: &HIDDEN_HELP,
    },
    CommandHelpEntry {
        name: "virtual",
        help: &VIRTUAL_HELP,
    },
    CommandHelpEntry {
        name: "login",
        help: &LOGIN_HELP,
    },
    CommandHelpEntry {
        name: "api",
        help: &API_HELP,
    },
    CommandHelpEntry {
        name: "export",
        help: &EXPORT_HELP,
    },
    CommandHelpEntry {
        name: "import",
        help: &IMPORT_HELP,
    },
    CommandHelpEntry {
        name: "epub-order",
        help: &EPUB_ORDER_HELP,
    },
    CommandHelpEntry {
        name: "log",
        help: &LOG_HELP,
    },
    CommandHelpEntry {
        name: "trace",
        help: &TRACE_HELP,
    },
    CommandHelpEntry {
        name: "help",
        help: &CmdHelp {
            banner: "",
            description: "  このヘルプを表示します。",
            options: &[],
        },
    },
    CommandHelpEntry {
        name: "version",
        help: &VERSION_HELP,
    },
    CommandHelpEntry {
        name: "init",
        help: &INIT_HELP,
    },
];

fn find_command_help(name: &str) -> Option<&'static CmdHelp> {
    ALL_COMMAND_HELP
        .iter()
        .find(|e| e.name == name)
        .map(|e| e.help)
}

pub fn display_command_help(cmd_name: &str) -> bool {
    if cmd_name == "setting" {
        setting::display_help();
        return true;
    }
    let Some(help) = find_command_help(cmd_name) else {
        return false;
    };
    let stdout = io::stdout();
    let mut out = stdout.lock();
    render_command_help(&mut out, cmd_name, help);
    true
}

fn render_command_help(out: &mut dyn Write, cmd_name: &str, help: &CmdHelp) {
    for line in help.banner.lines() {
        if line.is_empty() {
            let _ = writeln!(
                out,
                " {}",
                Style::bold_green(&format!("Usage: narou {}", cmd_name))
            );
        } else {
            let _ = writeln!(
                out,
                " {}",
                Style::bold_green(&format!("Usage: narou {} {}", cmd_name, line))
            );
        }
    }
    if help.banner.is_empty() {
        let _ = writeln!(
            out,
            " {}",
            Style::bold_green(&format!("Usage: narou {}", cmd_name))
        );
    }

    let _ = writeln!(out);
    let description = match cmd_name {
        "log" => {
            let log_dir = logger::log_dir()
                .map(|path| path.display().to_string())
                .unwrap_or_default();
            help.description.replace("{{LOG_DIR}}", &log_dir)
        }
        "trace" => help.description.replace(
            "{{TRACE_LOG_PATH}}",
            &backtracer::log_path().display().to_string(),
        ),
        _ => help.description.to_string(),
    };
    for line in description.lines() {
        if line.is_empty() {
            let _ = writeln!(out);
        } else if line.starts_with(' ') || line.starts_with('\t') {
            let _ = writeln!(out, "{}", line);
        } else {
            let _ = writeln!(out, "  {}", line);
        }
    }

    if !help.options.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "  {}", Style::underline(&Style::bold("Options:")));
        for opt_item in help.options {
            let switches = match (opt_item.short, opt_item.arg) {
                (Some(s), Some(a)) => format!("{}, {}={}", s, opt_item.long, a),
                (Some(s), None) => format!("{}, {}", s, opt_item.long),
                (None, Some(a)) => format!("    {}={}", opt_item.long, a),
                (None, None) => format!("    {}", opt_item.long),
            };
            let mut help_lines = opt_item.help.lines();
            if let Some(first_line) = help_lines.next() {
                let _ = writeln!(out, "    {:30} {}", switches, first_line);
            }
            for line in help_lines {
                let _ = writeln!(out, "    {:30} {}", "", line);
            }
        }
    }

    if let Some(footer) = command_footer(cmd_name) {
        let _ = writeln!(out);
        for line in footer.lines() {
            if line.is_empty() {
                let _ = writeln!(out);
            } else {
                let _ = writeln!(out, "{}", line);
            }
        }
    }
}

fn command_footer(cmd_name: &str) -> Option<String> {
    match cmd_name {
        "convert" => Some(
            "  Configuration:\n    --make-zip, --no-epub, --no-mobi, --no-strip, --no-zip, --no-open , --inspect は narou setting コマンドで恒常的な設定にすることが可能です。\n    convert.copy-to を設定すれば変換したEPUB/MOBIを指定のフォルダに自動でコピー出来ます。\n    device で設定した端末が接続されていた場合、対応するデータを自動送信します。\n    詳しくは narou setting --help を参照して下さい。".to_string(),
        ),
        _ => None,
    }
}
