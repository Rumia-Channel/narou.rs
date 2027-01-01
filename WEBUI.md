# WEBUI.md — Narou.rs Web UI 互換性トラッキング

narou.rb Web UI と Rust 版 Web UI の要素・動作・レイアウトの互換性を追跡する。
配色やアイコンはモダン/オリジナルで可、要素と動作とレイアウトは COMMANDS.md 並みの厳しさで管理。

---

## 1. ページ一覧

| # | パス | 説明 | Rust | 状態 |
|---|------|------|------|------|
| 1 | `/` | メインページ (小説リスト) | `index.html` | ✅ |
| 2 | `/settings` | 環境設定ページ | `settings.html` + `settings.js` | ✅ |
| 3 | `/novels/:id/setting` | 個別小説設定 | `settings.js` 内で動的切替 | ✅ |
| 4 | `/help` | ヘルプページ | `window.open` で外部/内部 | ✅ |
| 5 | `/about` | バージョン情報 | `about.html` + `#about-modal` | ✅ |
| 6 | `/notepad` | メモ帳 (別ページ) | `notepad.html` | ✅ |
| 7 | `/novels/:id/author_comments` | 前書き/後書き | `author_comments.html` + API | ✅ |
| 8 | `/novels/:id/download` | ebook ダウンロード | `novels.rs` download_ebook | ✅ |
| 9 | `/_rebooting` | 再起動中表示 | `rebooting.html` | ✅ |
| 10 | `/bookmarklet` | ブックマークレット案内 | `bookmarklet.html` | ✅ |
| 11 | `/edit_menu` | 編集メニュー | `edit_menu.html` | ✅ |

---

## 2. メインページ要素

### 2.1 ナビバー

#### 2.1.1 ブランド

| 要素 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| ブランドロゴ/テキスト | "Narou.rb MOD" + ロゴ画像 | "Narou.rs WEB UI" テキスト | ✅ |
| ブランドリンク | `/` | `/` | ✅ |

#### 2.1.2 表示(View)メニュー (左ドロップダウン1)

| # | ID | ラベル | Rust |
|---|-----|--------|------|
| 1 | `#action-view-all` | 全ての項目を表示 | ✅ (凍結/非凍結ともに表示) |
| 2 | `#action-view-setting` | 表示する項目を設定 | ✅ (列可視性モーダル `#colvis-modal`) |
| — | divider | — | ✅ |
| 3 | `#action-view-novel-list-wide` | 小説リストの幅を広げる [W] (チェック) | ✅ |
| — | divider | — | ✅ |
| 4 | `#action-view-nonfrozen` | 凍結中以外を表示 [Shift+F] (チェック) | ✅ |
| 5 | `#action-view-frozen` | 凍結中を表示 [F] (チェック) | ✅ (localStorage永続化) |
| — | divider | — | ✅ |
| 6 | `#action-view-toggle-setting-new-tab` | 変換設定ページは新規タブで開く (チェック) | ✅ |
| — | divider | — | ✅ |
| 7 | `#action-view-toggle-buttons-top` | ボタンをページ上部に表示 (チェック) | ✅ |
| 8 | `#action-view-toggle-buttons-footer` | ボタンを画面下部に表示 (チェック) | ✅ |
| — | divider | — | ✅ |
| 9 | `#action-view-link-to-edit-menu` | 個別メニューを編集... | ✅ (`/edit_menu` を別タブで開く) |
| 10 | `#action-view-select-menu-style` | 個別メニューの表示スタイルを選択 | ✅ (表示スタイルモーダル) |
| — | divider | — | ✅ |
| 11 | `#action-view-feature-tour` | 新機能ツアーを表示 | ✅ (feature_tour モーダルを全エントリで開く) |
| — | divider | — | ✅ |
| 12 | `#action-view-reset-console-size` | コンソールサイズをリセット | ✅ (コンソールの高さを初期値へ) |
| 13 | `#action-view-reset` | 表示設定を全てリセット | ✅ (localStorage の表示系設定を初期値へ) |

#### 2.1.3 選択(Select)メニュー (左ドロップダウン2)

| # | ID | ラベル | Rust |
|---|-----|--------|------|
| 1 | `#action-select-view` | 表示されている小説を選択 (Ctrl+A) | ✅ |
| 2 | `#action-select-all` | 全ての小説を選択 (Shift+A) | ✅ |
| 3 | `#action-select-clear` | 選択を全て解除 (ESC) | ✅ |
| — | divider | — | ✅ |
| 4 | `#action-select-mode-single` | シングル選択モード [S] (チェック) | ✅ |
| 5 | `#action-select-mode-multi` | 範囲選択モード [R] (チェック) | ✅ |
| 6 | `#action-select-mode-hybrid` | ハイブリッド選択モード [H] (チェック) | ✅ |

#### 2.1.4 タグ(Tag)メニュー (左ドロップダウン3)

| # | ID | ラベル | Rust |
|---|-----|--------|------|
| 1 | `#tag-sort-order-select` | 並び順 | ✅ (お気に入り優先 / アルファベット順 / タグの使用件数順 / 登録順) |
| 2 | `#tag-list-canvas` | 既存タグ一覧 (クリックでフィルタ) | ✅ (API: `/api/tag_list`) |
| — | divider | — | ✅ |
| 3 | `#action-tag-edit` | 選択した小説のタグを編集 [T] | ✅ (タグ編集モーダル起動) |
| 4 | `#enable-attribute-tags` | 属性タグ機能を使う (チェック) | ✅ (属性タグの表示・検索を有効化。既定 OFF) |
| 5 | `#show-novel-attribute` | 小説 (チェック) | ✅ (属性タグ ON 時の表示切替。既定 OFF) |
| 6 | `#show-manga-attribute` | 漫画 (チェック) | ✅ (属性タグ ON 時の表示切替。既定 ON) |

#### 2.1.5 ツールメニュー (左ドロップダウン4)

| # | ID | ラベル | Rust |
|---|-----|--------|------|
| 1 | `#action-tool-dnd-window` | D&Dウィンドウを開く | ✅ (`/widget/drag_and_drop` 別ウィンドウ) |
| — | divider | — | ✅ |
| 2 | `#action-tool-csv-download` | CSV形式でリストをダウンロード | ✅ |
| 3 | `#action-tool-csv-import` | CSVファイルからインポート | ✅ (ファイルピッカー+API呼出) |
| — | divider | — | ✅ |
| 4 | `#action-tool-notepad` | メモ帳（別ページ） | ✅ (`/notepad` へ遷移) |
| 5 | `#action-tool-notepad-popup` | メモ帳（ポップアップ） | ✅ |

#### 2.1.6 オプションメニュー (右ドロップダウン ⚙)

| # | ID | ラベル | Rust |
|---|-----|--------|------|
| 1 | `#action-option-settings` | 環境設定... | ✅ |
| 2 | `#action-option-hidden` | 非表示設定... | ✅ |
| 3 | `#action-option-export` | 選択した作品をダウンロード... | ✅ |
| 4 | `#action-option-import` | 小説データをアップロード... | ✅ |
| 5 | `#action-option-virtual-add` | 選択した作品をバーチャル小説にまとめる... | ✅ |
| 6 | `#action-option-virtual-attribute` | バーチャル小説の属性を変更... | ✅ (混在バーチャル小説の属性タグを小説 / 漫画から変更) |
| 7 | `#action-option-virtual-append` | 選択した作品をバーチャル小説に追加... | ✅ |
| 8 | `#action-option-virtual-order` | バーチャル小説の順序を変更... | ✅ |
| 9 | `#action-option-epub-order` | 選択した作品のEPUB話順を変更...（1 作品を選択し、ドラッグ・上下ボタン・移動先番号で並べ替えて保存。メンバーをまたいで移動可。新着は末尾。「掲載順に戻す」で解除。既存の EPUB は再生成が必要） | ✅ |
| 10 | `#action-option-virtual-convert` | バーチャル小説を変換... | ✅ |
| 11 | `#action-option-virtual-remove` | バーチャル小説を削除... | ✅ |
| — | divider | — | ✅ |
| 12 | `#action-option-help` | ヘルプ... | ✅ |
| 13 | `#action-option-about` | Narou.rs について | ✅ (バージョン表示モーダル) |
| — | divider | — | ✅ |
| 14 | `#action-lang-toggle` | Language切替 (日本語 ↔ English) | ✅ (Rust独自) |
| — | divider | — | ✅ |
| 15 | `#theme-select` | テーマ選択 (Cerulean/Darkly/Readable/Slate/Superhero/United) | ✅ (セレクトボックス、localStorage永続化) |
| — | divider | — | ✅ |
| 16 | `#action-option-server-reboot` | サーバーを再起動 | ✅ (確認ダイアログ付き) |
| 17 | `#action-option-shutdown` | サーバーをシャットダウン | ✅ (確認ダイアログ付き) |

非表示設定のタグ・作者・サイトは、非表示中も含む一覧対象の作品から入力候補を表示する（バーチャル小説のメンバー行は一覧対象外）。候補は入力で絞り込み、クリックまたは矢印キーと Enter で選択できる。手入力も可能。

#### 2.1.7 キュー表示 (右ナビバー)

| 要素 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| アイコン | `.glyphicon-inbox` | material icon `move_to_inbox` | ✅ |
| サイズバッジ | `.queue__sizes` (default + convert分割) | `#queue-sizes` (`#queue-count` + 区切り + `#queue-count-convert`)。concurrency 有効時だけ convert 側を表示 | ✅ |
| クリックでモーダル表示 | キューマネージャー | キューマネージャーモーダル | ✅ |
| ツールチップ | "クリックでキュー一覧を表示" | "クリックでキュー一覧を表示" | ✅ |
| アクティブ状態 (色変化) | `.queue.active` | `queue-size-active` | ✅ |

#### 2.1.8 フィルター入力 (右ナビバー)

| 要素 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| 検索アイコン | `#myFilter-search-icon` (.glyphicon-search) | `#filter-search-icon` (🔍) | ✅ |
| テキスト入力 | `#myFilter` | `#filter-input` | ✅ |
| クリアボタン | `#myFilter-clear` (.glyphicon-remove-circle) | `#filter-clear` (×) | ✅ |
| placeholder | "Filter" | "Filter" | ✅ |
| タグフィルタ構文 | `tag:xxx` | `tag:xxx` | ✅ |
| URL / Nコード / 数値ID 検索 | — | 貼り付けた URL (`https://ncode.syosetu.com/n0421du/`)、Nコード (`n0421du`)、URL 末尾の数値 ID (`16818093093698047858`)、レコード ID (`3`)。バーチャル小説の行は所属メンバーの Nコードにも一致 | ✅ |

一致規則はサーバー側の検索 (`/api/list` の `search[value]`) と同じで、URL は
レコードの `toc_url` に対する部分一致（末尾 `/` は無視）、Nコードは
`ncode` の部分一致または `toc_url` 最終セグメントとの完全一致、数値 ID は
レコード ID との完全一致。`-`/`^`/`!` の否定、`|` の OR、`tag:` / `author:` /
`site:` / `title:` / `status:` / `id:` のフィールド指定も同じ入力欄で使える。
バーチャル小説の行は、自身のタイトル等に加えて構成メンバーの `ncode` の
部分一致でも検索できる（`/api/list` の各バーチャル小説の行が `virtual_member_ncodes` を返し、
クライアント側フィルターとサーバー側 `search[value]` の両方で同じ規則を使う）。

---

### 2.2 コンソール

| 要素 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| コンテナ | `#console-container` | `#console-container` | ✅ |
| 表示エリア | `#console.console` (dark bg) | `#console.console` | ✅ |
| キュー中断ボタン | `.queue-cancel` | `#console-cancel` | ✅ |
| 全履歴取得ボタン | `.console-history` | `#console-history` (☁) | ✅ |
| ゴミ箱ボタン | `.console-trash` | `#console-trash` (🗑) | ✅ |
| 拡大/縮小ボタン | `.console-expand` (full/small切替) | `#console-expand` (⤢/⤣) | ✅ |
| サブプロセス出力ストリーミング | `StreamingLogger`で$stdoutをキャプチャ→echo WS | `Stdio::piped()`+BufRead→echo WS | ✅ |
| デュアルコンソール | `concurrency`設定時に`$stdout2`で左右分割 | 外部通信あり(download/update/auto_update)は`#console`、その他(convert/send/backup/mail)は`#console-stdout2` | ✅ |

---

### 2.3 コントロールパネル

| # | ボタン | サブメニュー | Rust | 状態 |
|---|--------|-------------|------|------|
| 1 | **Download** (primary/青) | ドロップダウン: 選択した小説を強制再ダウンロード | ✅ (`#btn-download` モーダル入力 + 強制再DLサブメニュー) | ✅ |
| 2 | **Update** (success/緑) | ドロップダウン: 最新話掲載日を確認/タグを指定して更新/表示されている小説を更新/凍結済みでも更新 | ✅ (`#btn-update` + 全4サブメニュー) | ✅ |
| 3 | **な** (success/緑) | — | ✅ (`#btn-gl-narou`) | ✅ |
| 4 | **他** (success/緑) | — | ✅ (`#btn-gl-other`) | ✅ |
| 5 | **🔄** (success/緑) | — | ✅ (`#btn-gl-modified`、modifiedタグ付き更新) | ✅ |
| 6 | **Send** (warning/橙) | ドロップダウン: 端末の栞データをバックアップ | ✅ (`#btn-send` + backup_bookmark) | ✅ |
| 7 | **Freeze** (info/水色) | ドロップダウン: 選択した小説を凍結/凍結を解除 | ✅ | ✅ |
| 8 | **Remove** (danger/赤) | — | ✅ (`#btn-remove`、確認ダイアログ付き) | ✅ |
| 9 | **Convert** (default/白) | — | ✅ (`#btn-convert`) | ✅ |
| 10 | **Other** (default/白) | ドロップダウン: 差分表示/調査ログ/保存フォルダ/バックアップ/設定焼付/メール送信 | ✅ (全6サブメニュー) | ✅ |
| 11 | **Eject** (default/白, 隠し) | ドロップダウン | なし | ❌ |

#### 2.3.1 enable-selected 制御

| 要素 | Rust | 状態 |
|------|------|------|
| Send, Freeze, Remove, Convert, Other | `enable-selected` クラスでdisabled制御 | ✅ |
| ドロップダウンサブメニューの `enable-selected` リンク | `disabled` クラス切替 | ✅ |

#### 2.3.2 フッターナビバー (ボタン複製)

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| フッター固定表示 | 表示メニューで切替 | `#footer-navbar` | ✅ |
| ボタン複製 | メインコントロールパネルのクローン | cloneNode + click委譲 | ✅ |

---

### 2.4 小説リストテーブル

#### 2.4.1 カラム一覧

`/api/list` の日時系 (`last_update`, `new_arrivals_date`, `general_lastup`, `last_check_date`) は narou.rb と同じく epoch integer を返し、描画側で表示文字列へ変換する。テーブルは全 19 列で、列可視性モーダル (`#colvis-modal`) はそのうちタイトル列以外の 18 列を切り替え対象にする。

| # | カラム | 説明 | Rust | 状態 |
|---|--------|------|------|------|
| 1 | ID | 数値ID (凍結時 ＊ID) | ✅ | ✅ |
| 2 | 更新日 | 日付/時刻の中央寄せ表示 + `新着` ラベル | ✅ (`date-cell` + `new-arrivals`) | ✅ |
| 3 | 最新話掲載日 | general_lastup (日付/時刻 + 時間バッジ、新着ヒント) | ✅ (`date-cell.hint-new-arrival` + `gl-badge`) | ✅ |
| 4 | 更新チェック日 | last_check_date | ✅ | ✅ |
| 5 | タイトル | タイトル表示 | ✅ | ✅ |
| 6 | 作者名 | クリックでフィルタ | ✅ (.filterable) | ✅ |
| 7 | 掲載 | サイト名、クリックでフィルタ | ✅ (.filterable) | ✅ |
| 8 | 種別 | 短編/連載 | ✅ | ✅ |
| 9 | タグ | 色付きバッジ (7色対応)、クリックでフィルタ | ✅ (tag:xxxフィルタ) | ✅ |
| 10 | 話数 | `N話` 形式 | ✅ | ✅ |
| 11 | 文字数 | 万字/千字 表示 (unitizeNumeric) | ✅ | ✅ |
| 12 | 平均文字数 | 文字数÷話数 (narou.rb 相当) | ✅ | ✅ |
| 13 | 状態 | 連載中/完結/中断 | ✅ | ✅ |
| 14 | リンク | ToC URL (🔗相当アイコン) | ✅ | ✅ |
| 15 | ＤＬ | `/novels/:id/download` への ebook ダウンロードリンク | ✅ | ✅ |
| 16 | 保存先 | 保存フォルダを開くボタン (folder API) | ✅ | ✅ |
| 17 | 更新 | 凍結済みでも更新ボタン (update_force) | ✅ | ✅ |
| 18 | あらすじ | ℹ相当ボタンでポップオーバー表示 | ✅ (API: `/api/story`) | ✅ |
| 19 | 個別 | ⋯ メニューボタン (→コンテキストメニュー) | ✅ | ✅ |

#### 2.4.2 行の状態表示

| 状態 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| 選択行ハイライト | 黄色背景 | `.selected` 黄色背景 | ✅ |
| 凍結行 | 青色テキスト + ＊マーク | `.frozen` クラス + ＊マーク | ✅ |
| 新着/更新表示 | 6時間以内は `新着`(マゼンタ) / `更新`(緑) | `.new-arrivals` / `.new-update` | ✅ |
| 更新時間バッジ | 1h(赤)/6h(緑)/24h(青)/3d(灰)/1w(水色) | `.gl-badge.gl-1h/6h/24h/3d/1w` (general_lastup列) | ✅ |
| 新着ヒント (GL > last_update) | マゼンタの ● マーカー | `.hint-new-arrival` | ✅ |
| 奇数/偶数行色 | CSS striping | CSS変数で指定 | ✅ |

#### 2.4.3 テーブル機能

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| ソート (ヘッダークリック) | DataTables server-side | JS クライアントサイドソート（`/api/list` の server-side params は現状未使用） | ✅ |
| ソートインジケータ | ▲▼ アイコン | `.active-sort` + `.sort-asc` | ✅ |
| 列の表示/非表示切替 | DataTables ColVis | 列可視性モーダル (#colvis-modal) | ✅ |
| ページネーション | DataTables paging + length selector | JS クライアントサイド paging + `件分表示` selector | ✅ |
| 列ドラッグ並べ替え | — | なし | ❌ |

---

### 2.5 コンテキストメニュー (右クリック)

**Rust 版: ✅ 実装済み — 全 17 項目 + divider 3 件（`/edit_menu` で `hidden_toggle` を含む全項目の並び・ラベルを編集可）**

| # | ラベル | コマンド | 動作 | Rust |
|---|--------|----------|------|------|
| 1 | 小説の変換設定 | `setting` | `/novels/:id/setting` を開く | ✅ |
| 2 | 差分を表示 | `diff` | diff モーダル表示 | ✅ |
| 3 | タグを編集 | `edit_tag` | タグ編集モーダル | ✅ |
| 4 | 非表示 / 表示に戻す | `hidden_toggle` | 非表示設定を切替 | ✅ |
| — | divider | `divider` | — | ✅ |
| 5 | 凍結 or 解凍 | `freeze_toggle` | freeze toggle (選択中は全件トグル) | ✅ |
| 6 | 更新 | `update` | update API | ✅ |
| 7 | 凍結済みでも更新 | `update_force` | update_force API | ✅ |
| 8 | 送信 | `send` | send API | ✅ |
| — | divider | `divider` | — | ✅ |
| 9 | 削除 | `remove` | remove (確認ダイアログ付き) | ✅ |
| 10 | 変換 | `convert` | convert API | ✅ |
| 11 | EPUB話順を編集 | `epub_order` | EPUB 話順編集モーダル | ✅ |
| 12 | 調査状況ログを表示 | `inspect` | inspect API | ✅ |
| — | divider | `divider` | — | ✅ |
| 13 | 保存フォルダを開く | `folder` | folder API | ✅ |
| 14 | バックアップを作成 | `backup` | backup API | ✅ |
| 15 | 再ダウンロード | `download_force` | download_force API | ✅ |
| 16 | メールで送信 | `mail` | mail API | ✅ |
| 17 | 作者コメント表示 | `author_comments` | author_comments ページ表示 | ✅ |

---

### 2.6 範囲選択メニュー

Ruby版: `#rect-select-menu` — 範囲選択モードでドラッグ後に表示
**Rust版: ✅ 実装済み (ドラッグ選択/矩形選択/ハイブリッド選択)**

---

### 2.7 タグ色選択メニュー

**Rust版: ✅ 実装済み**

`#select-color-menu` — タグを右クリックで色選択コンテキストメニュー表示。
7色: Green, Yellow, Blue, Magenta, Cyan, Red, White
API: POST `/api/tag/change_color` → `tag_colors.yaml` に永続化

---

### 2.7.1 お気に入りタグ

**Rust版: ✅ 実装済み (issue #46 の要望)**

自動付与されるタグは数百個まで増えるため、「タグの編集」画面から検索しないと
よく使うタグを選べない。お気に入りタグを登録すると、タグ編集画面の先頭へ
常設表示して検索なしで選べる。

- 登録: タグ編集画面の入力欄の「★」ボタン、または作品に付いているタグの「☆」ボタン
- 解除: お気に入り一覧の「×」ボタン、または「★」ボタンの切り替え
- お気に入り一覧の「追加」ボタンで、選択中の小説へそのタグを付ける
- 登録順は保持する (登録した順に並ぶ)
- **並べ替え**: お気に入り一覧のタグはドラッグ＆ドロップで並べ替えられる
  (2 件以上のときだけドラッグ可)。ドロップ位置はカーソルがチップの左半分なら
  「前」、右半分なら「後」。並べ替えた順序は保存される
- 保存先: 在庫の `favorite_tags` キー (Native は `.narou/favorite_tags.yaml` /
  SQLite `app_state('inv','favorite_tags')`、Worker は D1 の同じキー)
- タグ色は独立した設定。お気に入りに登録しても色は変わらず、色を変えても
  お気に入りは外れない
- API: GET / POST `/api/favorite_tags` (`action`: `add` / `remove` / `clear` / `reorder`)

### 2.7.2 タグ一覧の並び順

**Rust版: ✅ 実装済み (issue #46 の要望)**

メインメニューの「タグ」と、作品一覧の各行の「タグ」列は同じ並び順を使う。
設定は `webui.tag-sort-order`（Web UI の「環境設定」→「WEB UI」タブ、または `narou setting
webui.tag-sort-order=...` で変更）。

| 値 | 並び | 備考 |
|:---|:---|:---|
| `favorites_first` (既定) | お気に入り優先 | お気に入りタグが先頭。残りは件数降順 → 名前昇順 |
| `alphabetical` | アルファベット順 | タグ名の昇順 |
| `count` | 使用件数順 | 件数の降順、同数は名前昇順 |
| `registered` | 登録順 | タグがライブラリへ入った順 (初めて付いた順) |

- 並べ替えは保存しないと次の起動で元に戻る (設定なので永続化される)
- `webui.tag-sort-order` は Worker 側でも同じ設定名を使う。Native / Worker とも `/api/webui/config` の `tag_sort_order` で現在の選択を返す。
- 設定画面で保存すると、変更通知を受けたメイン画面がタグ一覧を取り直し、メニューと作品行の両方に反映する。
  Native の CLI から変更した場合は、既存の 30 秒間隔の監視で検知した後に反映する。
  メイン画面の再読み込みやサーバーの再起動は不要。作品に保存されたタグの順序、お気に入りの登録内容、タグ色は変えない。
- **登録順の保存先**: 在庫の `tag_sequence` キー（Native は
  `.narou/tag_sequence.yaml`、SQLite 管理と Worker は
  `app_state('inv','tag_sequence')`）。タグごとにグローバルな連番を振り、
  最初にタグが付いたとき順番が決まる。小説 ID の順ではないため、古い
  小説へ後からタグを付けても「タグがライブラリへ入った順」が保たれる。
  既存ライブラリには連番が無いため、最初の書き込みで最小小説 ID → タグ名の
  順にバックフィルする（以後の新しいタグは登録順の末尾に追加される）。
- 連番表の更新は作品と同じ直列化境界の中で行う（Native は同じ
  トランザクション / ファイルロック、Worker は同じ D1 batch）。そのため
  同時に作品へタグを付けても、並んだ順が保存した順と食い違わない。

### 2.7.3 属性タグ

各作品の `小説` / `漫画` の分類は通常タグと別に保存し、手動で追加・削除できない。
「タグ」メニューの「属性タグ機能を使う」、または
`narou setting tag.attributes-enabled=true` で機能を有効にすると表示・検索できる。
既定は OFF。OFF 中も分類は保持されるが、タグ表示・検索・非表示タグの照合には使わない。
ON 時の「小説」「漫画」チェックは表示だけを切り替える (既定は小説 OFF・漫画 ON)。
分類条件と既存データの移行については [コマンド一覧](COMMANDS.md) を参照。

---

### 2.8 アラート・通知

| 種類 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| フェードアウト通知 | `.fadeout-alert` (fixed, z-1000) | `#notification-container` + `.notification-fadeout` | ✅ |
| 初回アクセスウェルカム | `.alert-info` + ヘルプリンク | なし | ❌ |
| パフォーマンスモード警告 | `#performance-info.alert-info.hide` | なし | ❌ |
| 全表示モード警告 | `#show-all-warning.alert-warning.hide` | なし | ❌ |

---

## 3. モーダルウィンドウ

### 3.1 キューマネージャーモーダル

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| モーダル表示 | `#queue-manager-modal` | `#queue-modal` | ✅ |
| 実行中タスク表示 | タスク文字列表示 | `#queue-running-list` | ✅ |
| 待機タスクリスト | ドラッグ並替 | `#queue-pending-list` (詳細+個別削除+上下並替+ドラッグ) | ✅ |
| キュー消去ボタン | あり | `#queue-clear-button` | ✅ |
| 再読み込みボタン | あり | `#queue-reload-button` | ✅ |
| ドラッグ&ドロップ並替 | あり | あり (上下ボタン + ドラッグ) | ✅ |
| 個別タスク取消 | あり | POST `/api/remove_pending_task` + 🗑ボタン | ✅ |
| 実行中タスク中止 | あり | POST `/api/cancel_running_task` + ⏹ボタン | ✅ |

### 3.2 タグ編集モーダル

**Rust版: ✅ 実装済み (`#tag-edit-modal`)**

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| 既存タグ表示 | 色付きバッジ | タグバッジ (×削除ボタン付き) | ✅ |
| タグ追加 | テキスト入力 | `#new-tag-input` + 追加ボタン | ✅ |
| タグ削除 | ×ボタン | `.tag-remove` ×ボタン | ✅ |
| 色の変更 / お気に入り | なし | バッジの 2 段目 (タグ名の下) に `色` と `★ / ☆` のボタン | ✅ |
| 複数小説一括適用 | あり | あり (selectedIds / single ID) | ✅ |
| Enter で追加 | あり | あり | ✅ |

バッジはタグ名の上に文字、下に操作ボタン (色 / ★) を並べる 2 段組みで、ボタンも
1.35em 角を確保して押しやすい大きさにしている。削除の × だけは色・★ と押し間違えない
ようにタグ名のすぐ隣 (同じ段) に置いている。お気に入りタグの一覧も同じ形。

### 3.3 Aboutモーダル

**Rust版: ✅ 実装済み (`#about-modal`)**

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| バージョン表示 | あり | `#about-version` (APIから取得) | ✅ |
| 最新バージョンチェック | `/api/version/latest.json` | あり | ✅ |
| ワンクリック自動アップデート | なし | `#about-update` → `POST /api/update/start` (同梱 `narou_rs_updater(.exe)` がファイル置換+再起動) | ✅ |
| ブックマークレット案内 | あり | `/bookmarklet` | ✅ |
| ライセンス情報 | あり | 簡易テキスト | 🟡 |

### 3.4 差分表示モーダル

**Rust版: ✅ 実装済み (`#diff-modal`)**

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| 差分リスト取得 | あり | POST `/api/diff_list` | ✅ |
| 差分コマンド実行 | あり | POST `/api/diff` | ✅ |
| タイトル表示 | あり | `<h5>` タイトル | ✅ |
| 差分内容表示 | あり | `<pre>` preformatted | ✅ |
| 差分キャッシュ削除ボタン | あり | POST `/api/diff_clean` (エントリ毎の🗑ボタン) | ✅ |

### 3.5 確認ダイアログ

**Rust版: ✅ 実装済み (`js/ui/dialog.js`)**

ブラウザ標準の `alert` / `confirm` / `prompt` は使わず、ページと同じテーマの
モーダルで表示する。`index.html` と `settings.html` の両方から使えるよう、
markup は初回表示時に JS が組み立てる (`#app-dialog`、HTML 側の変更は不要)。

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| 確認 (OK / キャンセル) | bootbox.js カスタム | `confirmDialog()` | ✅ |
| 通知 (OK のみ) | bootbox.js カスタム | `alertDialog()` | ✅ |
| 1 行入力 (必須/任意) | — | `promptDialog()` (空欄は入力欄へフォーカスして閉じない) | ✅ |
| 複数項目の入力 | — | `formDialog()` (候補リスト付きの入力欄も可) | ✅ |
| 一覧からの選択 | — | `selectDialog()` (ラジオ形式、`detail` に補足) | ✅ |
| キャンセル操作 | — | × / キャンセル / Escape / 背景クリック | ✅ |
| サーバー主導モーダル | `ping.modal` WebSocket | なし | ❌ |

置き換え済みの箇所: バーチャル小説の登録・操作対象の選択・削除・追加、
シャットダウン / 再起動 / セルフアップデートの確認、設定ページのデータ管理方式
切替・ログイン名変更・ログイン情報の削除。

### 3.6 メモ帳モーダル

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| モーダル表示 | ポップアップ版 | `#notepad-modal` | ✅ |
| テキスト編集 | あり | `#notepad` textarea | ✅ |
| 保存 | POST `/api/notepad/save` | `#save-notepad-button` | ✅ |
| 保存通知 | あり | showNotification() | ✅ |
| WebSocket 同期 | `notepad.change` イベント | なし | ❌ |
| 別ページ版 | `/notepad` (別ページ) | `notepad.html` | ✅ |

### 3.7 ダウンロードモーダル

**Rust版: ✅ 実装済み (`#download-modal`)**

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| URL/Nコード入力 | あり | `#download-input` textarea | ✅ |
| 複数入力 (スペース/改行区切り) | あり | あり | ✅ |
| D&D リンクドロップ | あり | `#download-link-drop-here` | ✅ |
| メール送信チェックボックス | あり | `#download-mail` checkbox | ✅ |
| ダウンロードボタン | あり | `#download-submit` | ✅ |
| キャンセルボタン | あり | `#download-cancel` | ✅ |

### 3.8 列可視性モーダル

**Rust版: ✅ 実装済み (`#colvis-modal`)**

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| 表示切替可能な列のチェックボックス | DataTables ColVis | 18列のチェックリスト (タイトル列は常時表示で対象外) | ✅ |
| 全て表示/全て隠す/リセット | — | ✅ (3ボタン) | ✅ |
| localStorage永続化 | — | `narou-rs-webui-hidden-cols` | ✅ |

### 3.9 タグ指定アップデートモーダル

**Rust版: ✅ 実装済み (`#update-by-tag-modal`)**

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| タグ一覧取得 | `/api/taginfo.json` | POST `/api/taginfo.json` | ✅ |
| 包含タグチェックボックス | `data-tagname` | `data-tagname` | ✅ |
| 除外タグチェックボックス | `data-exclusion-tagname` | `data-exclusion-tagname` | ✅ |
| タグ色表示 | `tag-label` with background-color | `tag-label` with style | ✅ |
| タグ件数表示 | `TAG(COUNT)` 形式 | `TAG(COUNT)` 形式 | ✅ |
| 更新実行 | POST `/api/update_by_tag` | POST `/api/update_by_tag` | ✅ |

### 3.10 GL確認モーダル

**Rust版: ✅ 実装済み (`#gl-update-modal`)**

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| 説明テキスト表示 | bootbox.dialog | `#gl-update-modal` | ✅ |
| なろう小説チェックボックス | `narou` (デフォルトON) | `#gl-check-narou` | ✅ |
| その他チェックボックス | `other` (デフォルトOFF) | `#gl-check-other` | ✅ |
| modified更新チェックボックス | `updateModified` (デフォルトOFF) | `#gl-check-modified` | ✅ |
| localStorage永続化 | `update_general_lastup_checked` | 同左 | ✅ |
| 確認実行 | POST `/api/update_general_lastup` | 同左 | ✅ |
| 公式サイトリンク | `http://dev.syosetu.com/man/api/` | 同左 | ✅ |

### 3.11 バーチャル小説

**Rust版: ✅ 実装済み (`#action-option-virtual-*` / `#virtual-order-modal`)**

| 機能 | Rust版 | 状態 |
|------|--------|------|
| 選択した作品をバーチャル小説にまとめる | `#action-option-virtual-add` → `formDialog` (タイトル / 作者名 / サイト名) | ✅ |
| 混在バーチャル小説の属性を変更 | `#action-option-virtual-attribute` → `POST /api/virtual_novels/{id}/attribute` (`小説` / `漫画`) | ✅ |
| 選択した作品を既存のバーチャル小説へ追加 | `#action-option-virtual-append` → `POST /api/virtual_novels/{id}/members` | ✅ |
| 登録順の変更 | `#action-option-virtual-order` → `#virtual-order-modal` (↑ / ↓) | ✅ |
| 変換 | `#action-option-virtual-convert` → `POST /api/virtual_novels/{id}/convert` (native) | ✅ |
| 削除 | `#action-option-virtual-remove` → `DELETE /api/virtual_novels/{id}` | ✅ |

- バーチャル小説の作者名・サイト名の入力欄は候補リスト付き (入力で絞り込み、↓ / ↑ で
  候補を動かして Enter またはクリックで入力欄へ入れる)。ブラウザ標準の `datalist` は
  使わず、同じスタイルの一覧を自前で描画する。
- 操作対象の決め方: 一覧で**バーチャル小説をちょうど 1 件選択**しているときは、
  その作品を対象にして ncode の入力を求めない。登録が 1 件だけのときも同様。
  それ以外は `selectDialog` で一覧から選ぶ (以前の ncode 手入力は廃止)。
- 追加した作品はメンバーとして通常の一覧から隠れ、EPUB には登録順の末尾へ結合
  される。バーチャル小説のタグ・話数 (`general_all_no`)・最新話掲載日も再計算される。
- API: `POST /api/virtual_novels/{id}/members` (native / Worker 共通、body は
  `{"members": [id, ...]}`)。既に別のバーチャル小説に属する作品、バーチャル小説自身、
  重複は 400 で拒否する。

---

## 4. キーボードショートカット

**Rust版: ✅ 全12キー実装済み (shortcuts.js)**

| キー | 動作 | Rust |
|------|------|------|
| `Ctrl+A` | 表示されている小説を選択 | ✅ |
| `Shift+A` | 全ての小説を選択 | ✅ |
| `Ctrl+Shift+A` | 選択を全て解除 | ✅ |
| `ESC` | モーダル/コンテキストメニュー閉じ → 選択解除 | ✅ |
| `F5` | テーブルリフレッシュ | ✅ |
| `W` | 小説リストの幅を広げる切替 | ✅ |
| `F` | 凍結中を表示 | ✅ |
| `Shift+F` | 凍結中以外を表示 | ✅ |
| `S` | シングル選択モード | ✅ |
| `R` | 範囲選択モード | ✅ |
| `H` | ハイブリッド選択モード | ✅ |
| `T` | タグ編集 (選択時のみ) | ✅ |

---

## 5. テーマシステム

### 5.1 利用可能テーマ

**Rust版: ✅ 6テーマ全て実装 (theme.css, CSS変数)**

| テーマ | Rust | 状態 |
|--------|------|------|
| **Cerulean** (デフォルト) | `[data-theme=""]` | ✅ |
| **Darkly** | `[data-theme="Darkly"]` | ✅ |
| **Readable** | `[data-theme="Readable"]` | ✅ |
| **Slate** | `[data-theme="Slate"]` | ✅ |
| **Superhero** | `[data-theme="Superhero"]` | ✅ |
| **United** | `[data-theme="United"]` | ✅ |

### 5.2 テーマ切替

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| テーマ選択UI | ⚙メニューにテーマリスト | `#theme-select` セレクトボックス | ✅ |
| テーマ永続化 | `webui.theme` 設定値 | localStorage 優先、未保存時は `webui.theme` を初期値に使用 | ✅ |
| サーバー側テーマ反映 | 設定値で初期テーマ決定 | `/api/webui/config` → `config.theme` | ✅ |

---

## 6. API エンドポイント

### 6.1 小説データ

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/list` | GET | ✅ |
| `/api/novels/count` | GET | ✅ |
| `/api/novels/all_ids` | GET | ✅ |
| `/api/novels/{id}` | GET | ✅ |
| `/api/novels/{id}` | DELETE | ✅ |
| `/api/webui/config` | GET | ✅ |

### 6.1b クライアント主体の小説データ転送

v0.6.7 以降で統合・公開済みの現行仕様。ZIP の生成・検証・展開は端末内の Dedicated Worker + WASM で行い、Native / Workers との通信は `/api/transfer/v2` の生バイトと制御 JSON に限定する。ZIP 全体 POST・サーバー ZIP・Base64 応答へのフォールバックはない。

| エンドポイント (`/api/transfer/v2` 配下) | 用途 |
|---|---|
| `GET /capabilities` | 宛先・role・codec / ABI・上限を確認 |
| `POST /imports` / `/exports` | セッション作成 |
| `GET /{direction}/{id}` / `catalog` / `files` / `plan` | 状態・選別・計画・再開位置の確認 |
| `PUT /imports/{id}/manifest/chunks/{n}` / `chunks` | 選別済み manifest / ファイルを有界フレームで送信 |
| `GET /exports/{id}/manifest/chunks/{n}` / `batches/{n}` | 固定 snapshot のメタデータ / 生バイトを受信 |
| `POST /{direction}/{id}/advance` | 準備・作品単位の公開・回復を進める |
| `GET /sessions` / `DELETE /sessions/{id}` | 残ったセッションの確認・削除 |

#### 選別と保存

- 既定の `runtime` は現行本文・目次・作品情報・設定・挿絵・挿絵索引・未知の利用者ファイルを保持する。raw・任意の履歴・アプリ生成と証明できた出力は既定で送らない。
- `complete` は保存可能な追加データも含める。Worker は raw を新規保存しない。本文 YAML や挿絵索引は SQLite / D1 でも必要で、DB 管理だけを理由に除外しない。
- 取り込みは端末内で ZIP **全体を検証し、選別した後**にセッションを作成する。書き出しはサーバーの列挙から選別した後だけ snapshot を作る。不要な raw を送ってから捨てる方式ではない。
- ZIP と本文は全量を `Blob` / `ArrayBuffer` にしない。File System Access または Service Worker の pull 型保存へ逐次書き出す。両方使えない場合はエラーにし、全量メモリ保存へ戻さない。Service Worker 経路の最終保存結果はブラウザのダウンロード一覧で確認する。

#### 再開・失敗

- 1 HTTP バイナリ本文はフレーミング込み 8 MiB / 100 レコード以下。ZIP 合計の旧 512 MiB 制限とは別で、ZIP64 の大きなファイルも分割する。
- UUID と秘密値をセッション作成前に端末へ保存する。通信断では受領済み offset / SHA を照会し、同じ operation ID と revision で重複実行を防ぐ。取り込み再開では同じ ZIP を選び直し、確認済み prefix を再検証する。
- 公開は作品単位。中断しても完了済み作品は保持し、公開中の作品は元の epoch と保存済み journal に従って回復する。HTTP 切断・容量不足・保存失敗を完了表示にしない。
- codec の欠落、ABI / build ID 不一致は開始前にエラーにする。Worker の重い処理枠不足 (`503 memory_capacity`) も成功ではない。

ZIP 書式・用途別ファイル表は [`docs/transfer-archive-format.md`](docs/transfer-archive-format.md)、通信・認証・有界処理・公開境界は [`docs/client-transfer-design.md`](docs/client-transfer-design.md) を参照。

### 6.2 ダウンロード・更新・変換

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/download` | POST | ✅ (targets + force + mail) |
| `/api/update` | POST | ✅ (targets + force + --gl/--tag) |
| `/api/convert` | POST | ✅ |
| `/api/send` | POST | ✅ |
| `/api/mail` | POST | ✅ |
| `/api/backup` | POST | ✅ |
| `/api/backup_bookmark` | POST | ✅ (栞バックアップ) |
| `/api/inspect` | POST | ✅ |
| `/api/folder` | POST | ✅ |
| `/api/setting_burn` | POST | ✅ |
| `/api/diff_list` | POST | ✅ |
| `/api/diff` | POST | ✅ (差分コマンド実行) |
| `/api/diff_clean` | POST | ✅ (差分キャッシュ削除) |
| `/api/update_by_tag` | POST | ✅ (タグ指定更新) |
| `/api/update_general_lastup` | POST | ✅ (GL確認更新) |
| `/api/cancel` | POST | ✅ (実行中タスクkillのみ、キュー消去なし) |
| `/api/download_force` | POST | ✅ (強制再DL) |

### 6.2b ログイン

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/login` | GET | ✅ (サイト別・試行順つき一覧 + 利用可能サイト候補。値はマスク) |
| `/api/login` | DELETE | ✅ (全削除) |
| `/api/login/import` | POST | ✅ (書き出しファイル取り込み、replace 対応) |
| `/api/login/cookie` | POST | ✅ (開発者ツールからコピーした Cookie ヘッダーの直接登録) |
| `/api/login/rename` | POST | ✅ (保存済みログインの表示名変更) |
| `/api/login/order` | POST | ✅ (試行順の並替) |
| `/api/login/{site}` | DELETE | ✅ (サイト単位で削除) |
| `/api/login/{site}/{index}` | DELETE | ✅ (1 件だけ削除) |

### 6.3 凍結・削除 (バッチ)

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/novels/freeze` | POST | ✅ (BatchIdsBody) |
| `/api/novels/unfreeze` | POST | ✅ |
| `/api/freeze` | POST | ✅ (トグル) |
| `/api/freeze_on` | POST | ✅ |
| `/api/freeze_off` | POST | ✅ |
| `/api/novels/remove` | POST | ✅ (with_file: falseがデフォルト、削除ログをconsoleへ出力) |
| `/api/remove` | POST | ✅ (with_file パラメータ対応、削除ログをconsoleへ出力) |
| `/api/remove_with_file` | POST | ✅ (常にファイル削除、削除ログをconsoleへ出力) |
| `/api/novels/{id}/freeze` | POST | ✅ (個別) |
| `/api/novels/{id}/unfreeze` | POST | ✅ |

### 6.4 タグ

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/tag_list` | GET | ✅ (tags + colors) |
| `/api/tag/change_color` | POST | ✅ |
| `/api/novels/{id}/tag` | POST | ✅ (単一タグ追加) |
| `/api/novels/{id}/tag` | DELETE | ✅ (単一タグ削除) |
| `/api/novels/{id}/tags` | POST | ✅ (複数タグ追加) |
| `/api/novels/{id}/tags` | PUT | ✅ (タグ置換) |
| `/api/novels/{id}/tags/remove` | POST | ✅ (複数タグ削除) |
| `/api/novels/tag` | POST | ✅ (バッチタグ追加) |
| `/api/novels/tag` | DELETE | ✅ (バッチタグ削除) |
| `/api/edit_tag` | POST | ✅ (三状態バルク編集: 0=削除, 1=維持, 2=追加) |

### 6.5 キュー

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/queue/status` | GET | ✅ |
| `/api/queue/clear` | POST | ✅ |
| `/api/queue/cancel` | POST | ✅ (プロセスkill + pending消去) |
| `/api/cancel_running_task` | POST | ✅ (特定タスク取消) |
| `/api/get_pending_tasks` | GET | ✅ (待機タスク詳細) |
| `/api/remove_pending_task` | POST | ✅ (タスク個別削除) |
| `/api/reorder_pending_tasks` | POST | ✅ (タスク並替) |
| `/api/get_queue_size` | GET | ✅ (キューサイズ取得) |

### 6.6 設定

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/settings/{id}` | GET | ✅ (個別小説設定) |
| `/api/settings/{id}` | POST | ✅ |
| `/api/devices` | GET | ✅ |
| `/api/global_setting` | GET | ✅ |
| `/api/global_setting` | POST | ✅ |

`GET /api/global_setting` の各項目は、実行構成 (コンテナ / サーバープロファイル、S3 / ローカルバックエンド、SQLite / YAML、組込み / ブラウザ EPUB エンジン、環境変数による上書き、`download.parallel` など他設定による遮蔽) に応じて `ineffective` / `ineffective_note` / `ineffective_label` が付き、Web UI では無効表示になります。無効な設定は `POST /api/global_setting` でも保存を拒否します。S3 環境変数はコンテナ / サーバープロファイルで保存済み `s3.*` 設定より優先されます。設定は `SettingFamily` ごとに分類され、系統の代表環境変数が 1 つでも指定されると個別の環境変数が未設定の兄弟設定も「環境変数で固定」として無効化されます (例: `S3_ENDPOINT` → `s3.timeout-seconds`、`NAROU_RS_CACHE_DIR` → `cache.max-bytes`)。

### 6.7 ユーティリティ

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/csv/download` | GET | ✅ |
| `/api/csv/import` | POST | ✅ |
| `/api/notepad/read` | GET | ✅ |
| `/api/notepad/save` | POST | ✅ |
| `/api/log/recent` | GET | ✅ |
| `/api/history` | GET | ✅ (コンソール全履歴) |
| `/api/clear_history` | POST | ✅ (履歴消去) |
| `/api/sort_state` | GET | ✅ (ソート状態取得) |
| `/api/sort_state` | POST | ✅ (ソート状態保存) |
| `/api/story` | GET | ✅ (あらすじ取得) |
| `/api/taginfo.json` | POST | ✅ (タグ情報+HTML) |
| `/api/validate_url_regexp_list` | GET | ✅ (URL正規表現一覧) |
| `/api/diff_history` | GET | ✅ (小説本文のバージョン履歴。SQLite 管理時) |
| `/api/diff_show` | GET | ✅ (保存済み差分の表示) |
| `/api/diff_restore` | POST | ✅ (指定バージョンへ復元) |
| `/api/diff_merge` | POST | ✅ (指定バージョンを作業セットへマージ) |
| `/api/novels/{id}/author_comments` | GET | ✅ (前書き/後書き取得) |

### 6.8 外部公開 API (`/api/v1`・`/api/v2`)

外部のツール (表の生成・自動化・MCP) 向けの API。`/api/v1` は従来の読み取り専用
エンドポイント (サポート継続) と MCP を提供し、v0.7.0 で追加された `/api/v2` は
v1 と同一の読み取りエンドポイントに加えて、取得・更新ジョブの投入・状態確認と MCP を
提供する。いずれもブラウザの UI トークンとも Basic 認証とも独立しており、Bearer トークン
だけでアクセスする。仕様は [`docs/external-api.md`](docs/external-api.md) を参照。

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/v1` | GET | ✅ (案内) |
| `/api/v1/novels` | GET | ✅ (一覧。`format=json\|jsonl\|xml`) |
| `/api/v1/novels/{id}` | GET | ✅ |
| `/api/v1/novels/{id}/toc` | GET | ✅ (バーチャル小説は連結) |
| `/api/v1/novels/{id}/sections` | GET | ✅ (全話) |
| `/api/v1/novels/{id}/sections/{key}` | GET | ✅ (1 話の本文) |
| `/api/v1/novels/{id}/epub` | GET | ✅ (EPUB) |
| `/api/v1/tags` | GET | ✅ |
| `/api/v1/mcp` | POST | ✅ (MCP / JSON-RPC 2.0) |
| `/api/v2` | GET | ✅ (v2 案内) |
| `/api/v2/novels` | GET | ✅ (v1 と同じ一覧。`format=json\|jsonl\|xml`) |
| `/api/v2/novels/{id}` | GET | ✅ (v1 と同じ) |
| `/api/v2/novels/{id}/toc` | GET | ✅ (v1 と同じ。バーチャル小説は連結) |
| `/api/v2/novels/{id}/sections` | GET | ✅ (v1 と同じ。全話) |
| `/api/v2/novels/{id}/sections/{key}` | GET | ✅ (v1 と同じ。1 話の本文) |
| `/api/v2/novels/{id}/epub` | GET | ✅ (v1 と同じ。EPUB) |
| `/api/v2/tags` | GET | ✅ (v1 と同じ) |
| `/api/v2/mcp` | POST | ✅ (MCP / JSON-RPC 2.0) |
| `/api/v2/jobs` | POST | ✅ (取得・更新ジョブの投入) |
| `/api/v2/jobs/{id}` | GET | ✅ (ジョブの状態・進捗・結果) |

### 6.8b 外部 API の設定 (トークン管理)

Web UI の「環境設定」→「外部API」タブが使う。ブラウザの UI トークン (または Worker
の管理トークン) で保護される。

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/external_api` | GET | ✅ (接続情報・トークン一覧・Access 資格情報) |
| `/api/external_api/token` | POST | ✅ (トークン作成) |
| `/api/external_api/token/{id}` | DELETE | ✅ (トークン削除) |

### 6.9 タスク復元

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/restore_pending_tasks` | POST | ✅ (保留タスク数報告) |
| `/api/defer_restore_pending_tasks` | POST | ✅ (保留タスク消去) |
| `/api/confirm_running_tasks` | POST | ✅ (再実行/延期判定) |

### 6.9b 新機能ツアー / ストレージ

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/feature_tour/pending` | GET | ✅ (未表示ツアー項目) |
| `/api/feature_tour/all` | GET | ✅ (現在バージョンまでの全項目) |
| `/api/feature_tour/seen` | POST | ✅ (表示済み version を記録) |
| `/api/feature_tour/config` | POST | ✅ (自動表示の有効/無効) |
| `/api/storage/mode` | GET/POST | ✅ (管理バックエンド yaml/sqlite の取得・切替。native-runtime のみ) |

### 6.9c システム

| エンドポイント | メソッド | Rust |
|-------------|--------|------|
| `/api/version/current.json` | GET | ✅ (現在のバージョン) |
| `/api/version/latest.json` | GET | ✅ (最新版と更新可否) |
| `/api/downloadable.gif` | GET | 🟡 透明 GIF を返すが、対象の登録状態に応じた画像の切替は未実装 |
| `/api/shutdown` | POST | ✅ |
| `/api/reboot` | POST | ✅ |
| `/api/update/start` | POST | ✅ (Rust拡張: 同梱 updater による自動アップデート) |
| `/api/library_backup` | GET/POST | ✅ (ライブラリ全体バックアップの状態確認/作成) |

### 6.10 未実装 / 廃止した API

| エンドポイント | 説明 |
|-------------|------|
| `/api/eject` | 端末取出し (未実装。実機検証必要) |
| `/api/download4ssl` | **削除済み** (旧ブックマークレットのクロスオリジン POST 用。CSRF ガード導入により使用不可となり、`/?register=<url>` same-origin 方式へ移行) |
| `/api/download_request` | **削除済み** (同上。旧 D&D ウィジェット互換の名残。`/?register=<url>` 経由で代替可能) |

### 6.11 ブックマークレット (same-origin 登録フロー)

旧ブックマークレットはクロスオリジンで `POST /api/download_request` を叩く方式だったが、`request_guard_middleware` の Origin チェックにより常に 403 となっていた (BUG-17)。

Rust版では以下のように CSRF ガードと両立する same-origin 方式を採用:

1. **`/bookmarklet` ページのブックマークレット** は現在表示中の URL を取得し、`window.open(<webui-origin> + '/?register=' + encodeURIComponent(location.href))` で Web UI を別ウィンドウで開く
2. Web UI 側 (`main.js` の `handleBookmarkletRegisterParam`) が `?register=` パラメータを検出
3. 確認ダイアログ (`#register-modal`) を表示し、対象 URL を明示
4. 承認時に既存の same-origin エンドポイント `POST /api/download` を JS から呼ぶ (`postJson('/api/download', { targets: [url] })`)
5. ブラウザは `Origin: <webui-origin>` を付与するため、`request_guard_middleware` の Origin チェックを通過する
6. 承認後に `history.replaceState` で URL から `register` パラメータを除去 (リロード時の再プロンプト防止)

| 要素 | 役割 |
|------|------|
| `/bookmarklet` | ブックマークレット取得ページ。`src/web/assets/bookmarklet.html` |
| `#register-modal` | 確認ダイアログ。URL表示 + キャンセル/登録ボタン |
| `handleRegisterParam(url)` (actions.js) | URL を検証してモーダルに表示 (http(s) のみ, 2048 文字以内) |
| `handleBookmarkletRegisterParam()` (main.js) | 起動時に `?register=` を検出して `handleRegisterParam` へ引き渡し |
| `POST /api/download` | 既存の same-origin DL キュー投入エンドポイントを流用 |

---

## 7. WebSocket

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| WebSocket接続 | port + 1 | port + 1 (config.ws_port) | ✅ |
| `echo` (コンソール出力) | S→C | ✅ (appendConsole, HTML span色付き対応) | ✅ |
| `log` / `console` | S→C | ✅ (appendConsole) | ✅ |
| `table.reload` / `refresh` / `list_updated` | S→C | ✅ (refreshList+refreshTags) | ✅ |
| `tag.updateCanvas` | S→C | ✅ (refreshTags) | ✅ |
| `status` / `queue` / `notification.queue` | S→C | ✅ (refreshQueue) | ✅ |
| `queue_start` / `queue_complete` / `queue_failed` / `queue_retry` | S→C | ✅ (`queue_retry` は失敗 job が `queue.max-retries` / `queue.retry-backoff` に従い `available_at` 付きで `active_pending` へ自動再投入されたタイミングで送出) | ✅ |
| `error` | S→C | ✅ (appendConsole) | ✅ |
| 再接続 | 5秒リトライ | ✅ (5s setTimeout) | ✅ |
| 接続時履歴送信 | 直近60件を接続時にプッシュ | ✅ (history_on_connect) | ✅ |
| 接続時コンソールクリア | 接続時にconsole.clear | ✅ (ws.onopen → console.clear) | ✅ |
| `shutdown` | S→C | ✅ (メッセージ表示) | ✅ |
| `reboot` | S→C | ✅ (/_rebooting へリダイレクト) | ✅ |
| `console.clear` | S→C | ✅ (コンソール内容クリア) | ✅ |
| TermColorLight色付き出力 | `<span>` HTML色付き | ✅ (termcolor.rs + innerHTML) | ✅ |
| `progressbar.init/step/clear` | S→C | ✅ (WebProgress + main.js、`stdout` / `stdout2` 各コンソール下端に表示して完了時に消去) | ✅ |
| `queue_partial` / `queue_cancelled` | — (Rust拡張) | ✅ (部分成功/取消の通知でキュー表示を更新) | ✅ |
| `ping.modal` (サーバー主導モーダル) | S→C | なし | ❌ |
| `notepad.change` (メモ帳同期) | S→C | なし | ❌ |
| `device.ejectable` | S→C | なし | ❌ |

---

## 8. 設定ページ (`/settings`)

**Rust版: ✅ 実装済み (settings.js + settings.html、保存した local/detail 設定の runtime 反映に加え、Ruby版相当の選択肢ラベル・help HTML・未設定時の主要既定値表示にも対応)**

| 機能 | Ruby版 | Rust版 | 状態 |
|------|--------|--------|------|
| グローバル設定表示 | あり | GET `/api/global_setting` | ✅ |
| グローバル設定保存 | あり | POST `/api/global_setting` | ✅ |
| 個別小説設定ページ | `/novels/:id/setting` | GET/POST `/api/settings/{id}` | ✅ |
| デバイス一覧 | あり | GET `/api/devices` | ✅ |

### 8.1 リバースプロキシ / 追加ホスト

外部公開や別ドメインからの `Host` ヘッダを許可するために、以下の設定キーを併用する。`s` は `setting` サブコマンドの短縮である（`web` は `w` / `we` で呼べる）。

- `server-bind` — LAN 公開時は `0.0.0.0` か LAN IP を指定（既定 `127.0.0.1`）。
- `server-basic-auth.require-for-external-bind` — `0.0.0.0` など外部 bind 時に Basic 認証必須にする narou.rs 独自ガード（既定 `true`）。
- `server-reverse-proxy.enable` — nginx 等の前段 proxy 経由のアクセスを有効化（既定 `false`）。`true` の間も Host の許可リストは維持されるため、公開ホストを `server-add-accepted-hosts` に、WebSocket を使う場合は `server-ws-add-accepted-domains` に明示する。Origin は Host と照合され、proxy が付与する外側ホスト名で判定される。
- `server-ws-add-accepted-domains` が空の場合、WebSocket の許可ドメインは loopback 既定（`127.0.0.1` / `localhost` / `::1`）になる。外部ホスト経由で WebSocket を使う場合は明示する。
- 外部 bind + Basic 認証は HTTP 平文である。LAN 外へ公開する場合は TLS 終端つきリバースプロキシを使用する（起動時に警告が出る）。
- `server-add-accepted-hosts` — HTTP `Host` ヘッダに追加で許可するホストのリスト（カンマ区切り）。`*.example.com` のような安全なワイルドカードに対応。unsafe なパターン（`*` 単独、`*.com`、末尾ワイルドなど）は警告ログを出して無視。既定の許可集合は bind host + loopback + 自ホスト名のまま据え置き、追加ホストだけを opt-in で広げる。

Web UI 設定画面に出る関連項目: `server-bind` / `server-basic-auth.*` / `server-ws-add-accepted-domains` / `server-add-accepted-hosts` / `over18`。`server-reverse-proxy.enable` と `server-basic-auth.require-for-external-bind` は hidden のため CLI からのみ変更する。

### 8.1.1 loopback UI トークン

`127.0.0.1` / `localhost` / `::1` に bind し、Basic 認証を使わない構成では、`narou web` が起動ごとに一度きりのブートストラップ URL をブラウザへ渡す。リバースプロキシモードでも loopback なら同じ要求を行う（同じ端末の別プロセスは `Host` / `Origin` ヘッダを自由に書けるため、これらは認証の代替にならない）。

- 初回の `GET /?narou_ui_token=<ticket>` だけが受け付けられ、サーバーは HttpOnly / SameSite=Strict / 30 日有効の `narou_ui_token` Cookie を設定してトークン無しの `/` へリダイレクトする。チケットは使う origin（`Host`）ごとに一度使うと無効になる（reverse proxy 経由の公開ホストと直接アクセスの両方から開ける）。
- Cookie の値は `.narou/ui_token`（0600）に永続化されるため、サーバー再起動やセルフアップデート後もブラウザのセッションは維持される。
- `/api/*`、`/ws`、`/novels/{id}/download` は Cookie または `x-narou-internal-token` ヘッダを要求する。静的なページと `/assets/*` はトークン不要。
- 起動時には「ブラウザで開く URL」（チケット付き）を常設表示する。reverse proxy 経由の公開ホストで開く場合は、同じ URL の `narou_ui_token` パラメータを付けた公開 URL を開く。
- `--no-browser` のときは、起動時に表示される「ブラウザで開く URL」をそのまま開く。ベース URL を直接開いた場合、API は 401 を返す。
- CLI や外部ツールから API を叩く場合は、`.narou/server.pid`（0600）に書かれた制御トークンを `x-narou-internal-token` ヘッダで送れる。
- `server-bind` が外部公開、または Basic 認証ありの構成では従来どおり Basic 認証に認証を委ね、UI トークンは要求しない。

### 8.2 セルフアップデートの variant

Web UI の「環境設定」→「Global」タブの `self-update.variant` セレクトで、アップデート時に取得するリリースを選ぶ。

| 選択肢 | 保存値 | 取得するファイル |
|--------|--------|------------------|
| GPL 版（AozoraEpub3_Lite 組み込み） | `gpl` | `narou_rs_<platform>_<arch>-GPL.zip` (例: `narou_rs_win_x64-GPL.zip`) |
| 通常版（外部 AozoraEpub3） | `standard` | `narou_rs_<platform>_<arch>.zip` (例: `narou_rs_win_x64.zip`) |
| 未設定 | （設定を削除） | 実行中のビルドと同じ variant |

- CLI からも同じ設定を扱える: `narou_rs setting self-update.variant=gpl` / `narou_rs setting self-update.variant`（読み取り）/ `narou_rs setting self-update.variant=`（削除）。
- 0.4.0 以下から更新するときの variant 選択モーダルは、この設定が未設定のときだけ表示される。設定済みならモーダルは出ず、保存値の variant を取得する。
- 更新 API（`POST /api/update/start`）に `variant` を付けた場合は、その指定が最優先され、以後の更新のために保存される。
- 更新ファイルの取得先は GitHub Releases API が返す `browser_download_url` に固定され、リクエストで任意 URL を指定することはできない。ダウンロード後は Release asset の `sha256` digest とサイズを照合し、一致しない場合はインストールせず中止する。

### 8.3 ログインタブ

Web UI の「環境設定」→「ログイン」タブ（settings.js `renderLoginTab`）は `narou_rs_login` が書き出したファイルや、ブラウザからコピーした Cookie 文字列を取り込む受け口である。設定保存フォームとは独立して動き、Cookie 値は暗号化して保存される。

| 機能 | 実装 | 状態 |
|------|------|------|
| 保存済みサイトの一覧 | GET `/api/login` → `#login-hosts`。値はマスク表示、暗号化状態を併記 | ✅ |
| 試行順の変更・名前変更 | 各行の ↑↓ ボタン → POST `/api/login/order`、「名前を変更」→ POST `/api/login/rename` | ✅ |
| 1 件ずつ/サイト単位/全削除 | DELETE `/api/login/{site}/{index}`、`/api/login/{site}`、DELETE `/api/login` | ✅ |
| Cookie ヘッダー直接登録 | サイト（ドメイン・URL・サイト名、候補補完つき）+ Cookie ヘッダー (+任意ラベル) → POST `/api/login/cookie`。先頭の `Cookie:` 除去・形式検証のうえ暗号化保存 | ✅ |
| 書き出しファイル取り込み | ファイル選択またはテキスト貼付 + パスフレーズ → POST `/api/login/import`。「取り込みに含まれないサイトを削除」は `--replace` 相当 | ✅ |

### 8.4 新機能ツアー / ストレージ選択

| 機能 | 実装 | 状態 |
|------|------|------|
| 未読分のツアー自動表示 | 起動時 GET `/api/feature_tour/pending` → `#feature-tour-modal` | ✅ (0.2.3〜) |
| 全ツアー再表示 | 表示メニュー「新機能ツアーを表示」→ GET `/api/feature_tour/all` | ✅ |
| 既読記録 | POST `/api/feature_tour/seen` → ローカル設定の `webui.feature-tour.seen-version` | ✅ |
| 自動表示の無効化 | モーダル内「以降新機能ツアーは表示しない」→ POST `/api/feature_tour/config` (`webui.feature-tour.disabled`) | ✅ |
| SQLite 移行プロンプト | 0.4.0 ツアー内で GET/POST `/api/storage/mode`（YAML→SQLite 選択、`.narou/storage-backend` マーカー） | ✅ (native-runtime のみ) |

ライブラリの管理方式は既定で YAML のまま。SQLite はこのツアー（または `.narou/storage-backend`）で明示的に選んだ場合のみ有効で、CLI では `narou_rs db verify` / `export-yaml` / `vacuum` が保守用に使える。

0.4.13 の機能ツアーには「アルファポリスの小説・作者一覧に対応」「カクヨムネクストに対応」を追加している。無料分の取得、レンタル・契約に応じたログイン Cookie の利用、保存済み本文の保護を案内する。既読になった版のツアーは起動時に再表示せず、表示メニューから全ツアーを確認できる。

---

## 9. JP/EN 言語切替

**Rust版独自: ✅ 実装済み (i18n.js)**

| 機能 | 状態 |
|------|------|
| `data-i18n` 属性による翻訳 | ✅ |
| localStorage 永続化 (`narou-rs-webui-language`) | ✅ |
| ナビバーメニュー切替ボタン | ✅ |
| 動的に全テキスト切替 | ✅ |

---

## 10. レスポンシブ対応

| 機能 | Rust版 | 状態 |
|------|--------|------|
| ハンバーガーメニュー (モバイル) | `#navbar-toggle-btn` | ✅ |
| 相対単位ベース (em, rem, %) | CSS変数 + responsive.css | ✅ |
| テーブル横スクロール | `overflow-x: auto` | ✅ |
| コンテキストメニュー位置補正 | viewport 端で補正 | ✅ |

---

## 11. localStorage 永続化

| キー | 内容 | 状態 |
|------|------|------|
| `narou-rs-webui-theme` | テーマ名 | ✅ |
| `narou-rs-webui-language` | ja / en | ✅ |
| `narou-rs-webui-view-frozen` | 凍結表示 | ✅ |
| `narou-rs-webui-view-nonfrozen` | 非凍結表示 | ✅ |
| `narou-rs-webui-wide-mode` | ワイドモード | ✅ |
| `narou-rs-webui-setting-new-tab` | 変換設定ページを新規タブで開く | ✅ |
| `narou-rs-webui-buttons-top` | ボタン上部 | ✅ |
| `narou-rs-webui-buttons-footer` | ボタンフッター | ✅ |
| `narou-rs-webui-select-mode` | 選択モード | ✅ |
| `narou-rs-webui-hidden-cols` | 非表示列 | ✅ |
| `narou-rs-webui-page-length` | 1 ページの表示件数 | ✅ |
| `narou-rs-webui-list-state` | ソート列・方向・現在ページ (TTL 6時間) | ✅ |
| `narou_settings_active_tab` | 設定ページのアクティブタブ | ✅ (settings.js 独自のキー) |

---

## 12. 実装サマリ

**ページ**: 11/11 ✅ (メイン, 設定, ヘルプ, About, 個別設定, メモ帳, 作者コメント, ebook DL, 再起動, ブックマークレット, 編集メニュー)
**ナビバー要素**: 全メニュー ✅ (表示/選択/タグ/ツール/オプション。表示メニューに新機能ツアー・表示リセット・個別メニュー編集を含む)
**コントロールパネル**: 実装済み 10 ボタン群 (Download/Update/な/他/🔄/Send/Freeze/Remove/Convert/Other)。Eject は未実装
**コンテキストメニュー**: 17 項目 + divider 3 件 ✅ (非表示切替・EPUB話順・作者コメント表示含む。`/edit_menu` で項目編集可)
**モーダル**: タグ編集, About, 差分, 確認, メモ帳, ダウンロード, キュー, 列可視性, タグ指定アップデート, GL確認, 新機能ツアー等 ✅
**キーボードショートカット**: 12 キー ✅ (shortcuts.js)
**テーマ**: 6 テーマ ✅ (theme.css の CSS 変数で切替。フォールバック値など一部の hardcoded 色・px 値は残る)
**API**: 主要エンドポイントは実装済み (§6 参照)。未実装/廃止は §6.10 に列挙 (eject, download4ssl, download_request 等)
**WebSocket**: 基本イベント ✅, echo出力ストリーミング ✅, TermColorLight色付き出力 ✅, 進捗バー ✅, DB自動更新+table.reload+tag.updateCanvas ✅, 履歴on-connect ✅, console.clear ✅, shutdown/reboot ✅, 起動時バージョン表示+未完了タスク警告 ✅, モーダル/メモ帳同期 ❌
**設定ページ**: ✅ (`webui.performance-mode` / `webui.table.reload-timing` に加え、`download.interval` / `download.wait-steps` / `user-agent` / `guard-spoiler` / 各種 length-limit を runtime 反映。Ruby版相当の `select_summaries` 表示と help HTML 表示にも対応。`queue.max-retries` / `queue.retry-backoff` も詳細タブに表示され、夜間更新で一時的なネットワーク失敗があった場合に指数バックオフで自動リトライする。「Global」タブに `self-update.variant`、「ログイン」タブに Cookie 取り込み・直接登録 UI あり)
**言語切替**: ✅ (Rust独自)
**レスポンシブ**: ✅ (狭い画面では列可視性の既定表示を絞る)
**i18n 監査**: ✅ (JOB_TYPE_LABELS を Ruby版と完全一致に修正済み)
