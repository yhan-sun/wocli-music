use crate::{
    ipc, lyrics,
    model::{clock, mode_label, Result, Track, MODES, QUALITIES},
    provider::Provider,
    service::{DownloadsSnapshot, LightStatus, LyricsSnapshot, QueueSnapshot, Status},
    store::{Paths, Store},
};
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyModifiers, MediaKeyCode, MouseEventKind,
};
use ratatui::{
    prelude::*,
    widgets::{
        Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Row, Table,
        TableState, Wrap,
    },
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

mod transfer;

const HELP_LINES: &[&str] = &[
    "/ 搜索",
    "Enter 播放所选歌曲",
    "Space 暂停 / 继续",
    "媒体键 控制播放",
    "j / k 上下移动",
    "g / G 列表首 / 尾",
    "[ / ] 上 / 下一首",
    "Ctrl+U / D 搜索翻页",
    "← → 跳转 5 秒",
    "+ / - 音量调节",
    "c 收藏到…",
    "f 喜欢 / 取消喜欢",
    "x 歌曲操作",
    "d 下载歌曲",
    "D 下载任务",
    "日推 r 刷新推荐",
    "日推 u 管理已排除",
    "a 加入播放队列",
    "m 切换播放方式",
    "t / T 切换主题 (Theme)",
    "v 展开 / 收起歌词",
    "V 频谱动效",
    "l 刷新歌词",
    "Ctrl+R 重试歌曲",
    "Tab 侧栏 / 音乐库",
    "b 打开音乐库",
    "I 导入歌单",
    "E 导出当前歌单",
    "老板模式：",
    "Shift+B / Ctrl+B / F12",
    "Esc 返回",
    "q 退出界面",
];
#[derive(Clone, Debug, PartialEq)]
enum View {
    Likes,
    Queue,
    History,
    Daily,
    Folder(String),
    Search,
}
#[derive(Clone)]
enum Action {
    View(View),
    Library,
    Search,
    SearchGo,
    DailyRefresh,
    DailyExclude(Track),
    DailyExcluded,
    DailyRestore(String),
    DailyAdd,
    Visualizer,
    Page(i32),
    Lyrics,
    Jobs,
    Help,
    Play(usize),
    Select(usize),
    Control(Value),
    Toggle,
    Mode,
    Quality(bool),
    Collect(Track),
    Collected(String, Track),
    Song(Track),
    Download(Track),
    DownloadGo,
    DownloadCurrent,
    DownloadField(u8),
    NewFolder(Option<Track>),
    Rename(String),
    DeleteFolder(String),
    FolderMenu(String),
    Remove(Track),
    Volume(i16),
    Close,
    Seek,
    ConfirmDelete(String),
    SubmitInput,
    JobSelect(usize),
    Boss,
    ImportPlaylist,
    InspectPlaylist(String),
    ExportPlaylist(String),
    TransferGo,
    TransferField(u8),
    TransferChoose(usize),
    ThemeMenu,
    ThemeSelect(String),
}
#[derive(Clone)]
struct Menu {
    title: String,
    caption: String,
    items: Vec<(String, Action)>,
    selected: usize,
}
#[derive(Clone)]
enum InputKind {
    Folder(Option<Track>),
    Rename(String),
}
#[derive(Clone)]
enum Popup {
    Menu(Menu),
    Input {
        title: String,
        value: String,
        kind: InputKind,
    },
    Download {
        track: Track,
        directory: String,
        quality: usize,
        lyrics: bool,
        focus: u8,
    },
    Jobs(usize),
    Help(usize),
    Transfer(transfer::Dialog),
}
#[derive(Clone)]
struct Hit {
    rect: Rect,
    action: Action,
}
enum Message {
    Transfer(u64, transfer::Update),
    DailyRefreshed(std::result::Result<(usize, Vec<String>), String>),
    State(Box<Status>),
    Light(Box<LightStatus>),
    QueueSnapshot(std::result::Result<QueueSnapshot, String>),
    LyricsSnapshot(std::result::Result<LyricsSnapshot, String>),
    DownloadsSnapshot(std::result::Result<DownloadsSnapshot, String>),
    Boss(u64, std::result::Result<Box<Status>, String>),
    Offline,
    Error(String),
    Search(u64, std::result::Result<(usize, Vec<Track>), String>),
    Download(u64, std::result::Result<Box<Status>, String>),
}
struct Request {
    value: Value,
    start: bool,
    download_serial: Option<u64>,
    boss_serial: Option<u64>,
}
struct App {
    paths: Paths,
    store: Store,
    library_version: (i64, u64),
    state: Status,
    synced_queue_revision: u64,
    synced_lyrics_revision: u64,
    synced_downloads_revision: u64,
    pending_queue_revision: Option<u64>,
    pending_lyrics_revision: Option<u64>,
    pending_downloads_revision: Option<u64>,
    view: View,
    before_search: View,
    rows: Vec<Track>,
    selected: usize,
    table: TableState,
    nav: ListState,
    folders: Vec<(String, usize)>,
    pending_entries: usize,
    liked: HashSet<String>,
    nav_focus: bool,
    sidebar_visible: bool,
    undersized: bool,
    query: String,
    search_query: String,
    editing: bool,
    search_rows: Vec<Track>,
    total: usize,
    page: usize,
    serial: u64,
    searching: bool,
    search_error: String,
    popup: Option<Popup>,
    popup_area: Rect,
    download_serial: u64,
    download_pending: bool,
    daily_pending: bool,
    daily_view: Option<crate::recommend::Daily>,
    visualizer: bool,
    spectrum_visible: bool,
    visual_bars: [f32; 8],
    visual_peaks: [f32; 8],
    visual_velocity: [f32; 8],
    visual_updated: Instant,
    lyrics_source: String,
    lyrics_parsed: Vec<crate::lyrics::Line>,
    download_error: String,
    full_lyrics: bool,
    hits: Vec<Hit>,
    nav_area: Rect,
    list_area: Rect,
    timeline: Rect,
    seek: Option<(String, f64, f64)>,
    last_click: Option<(usize, Instant)>,
    toast: Option<(String, Instant)>,
    boss_mode: bool,
    boss_serial: u64,
    boss_pending: bool,
    boss_entered: Instant,
    transfer_serial: u64,
    transfer_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    theme: crate::theme::Theme,
    theme_id: String,
    tx: Sender<Request>,
    events: Sender<Message>,
}
impl App {
    fn new(paths: Paths, tx: Sender<Request>, events: Sender<Message>) -> Result<Self> {
        let store = Store::open(&paths)?;
        let settings = paths.settings()?;
        let theme_id = std::env::var("WOCLI_THEME")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| {
                if settings.theme.is_empty() {
                    "default".into()
                } else {
                    settings.theme.clone()
                }
            });
        let theme = crate::theme::Theme::from_id(&theme_id);
        let mut app = Self {
            paths,
            store,
            theme,
            theme_id: crate::theme::Theme::normalize_id(&theme_id).to_string(),
            library_version: (0, 0),
            state: Status {
                volume: settings.volume,
                mode: settings.mode,
                requested_quality: settings.quality.clone(),
                default_quality: settings.quality,
                theme: settings.theme,
                ..Status::default()
            },
            synced_queue_revision: 0,
            synced_lyrics_revision: 0,
            synced_downloads_revision: 0,
            pending_queue_revision: None,
            pending_lyrics_revision: None,
            pending_downloads_revision: None,
            view: View::Likes,
            before_search: View::Likes,
            rows: vec![],
            selected: 0,
            table: TableState::default(),
            nav: ListState::default(),
            folders: vec![],
            pending_entries: 0,
            liked: HashSet::new(),
            nav_focus: false,
            sidebar_visible: false,
            undersized: false,
            query: String::new(),
            search_query: String::new(),
            editing: false,
            search_rows: vec![],
            total: 0,
            page: 1,
            serial: 0,
            searching: false,
            search_error: String::new(),
            popup: None,
            popup_area: Rect::default(),
            download_serial: 0,
            download_pending: false,
            daily_pending: false,
            daily_view: None,
            visualizer: false,
            spectrum_visible: false,
            visual_bars: [0.; 8],
            visual_peaks: [0.; 8],
            visual_velocity: [0.; 8],
            visual_updated: Instant::now(),
            lyrics_source: String::new(),
            lyrics_parsed: Vec::new(),
            download_error: String::new(),
            full_lyrics: false,
            hits: vec![],
            nav_area: Rect::default(),
            list_area: Rect::default(),
            timeline: Rect::default(),
            seek: None,
            last_click: None,
            toast: None,
            boss_mode: false,
            boss_serial: 0,
            boss_pending: false,
            boss_entered: Instant::now(),
            transfer_serial: 0,
            transfer_cancel: None,
            tx,
            events,
        };
        if let Some(name) = app.store.load::<String>("rust.ui.folder")? {
            if app.store.folder(&name).is_ok() {
                app.view = View::Folder(name);
            }
        }
        app.state.queue = app.store.load_queue()?.0;
        app.reload()?;
        Ok(app)
    }
    fn library_version(&self) -> Result<(i64, u64)> {
        // data_version observes other connections, total_changes observes ours.
        Ok((
            self.store
                .db
                .query_row("PRAGMA data_version", [], |row| row.get(0))?,
            self.store.db.total_changes(),
        ))
    }
    fn sync_lyrics(&mut self) {
        if self.lyrics_source != self.state.lyrics {
            self.lyrics_source.clone_from(&self.state.lyrics);
            self.lyrics_parsed = lyrics::parse(&self.lyrics_source);
        }
    }
    fn spectrum_animating(&self) -> bool {
        if !self.visualizer || !self.spectrum_visible || self.boss_mode {
            return false;
        }
        let playing = self.state.phase == "playing" && !self.state.buffering;
        playing
            || self
                .visual_bars
                .iter()
                .chain(self.visual_peaks.iter())
                .any(|value| *value > 0.001)
    }
    fn status_poll_interval(&self) -> Duration {
        if self.spectrum_animating() && self.state.phase == "playing" && !self.state.buffering {
            Duration::from_millis(120)
        } else {
            Duration::from_millis(350)
        }
    }
    fn awaiting_background_message(&self) -> bool {
        self.searching
            || self.daily_pending
            || self.download_pending
            || self.boss_pending
            || self.pending_queue_revision.is_some()
            || self.pending_lyrics_revision.is_some()
            || self.pending_downloads_revision.is_some()
            || matches!(
                &self.popup,
                Some(Popup::Transfer(dialog))
                    if matches!(dialog.stage, transfer::Stage::Working(_))
            )
    }
    fn sync_heavy_snapshots(&mut self) {
        if self.synced_queue_revision != self.state.queue_revision
            && self.pending_queue_revision != Some(self.state.queue_revision)
        {
            self.pending_queue_revision = Some(self.state.queue_revision);
            self.send(json!({"op":"queue_snapshot"}));
        }
        if self.synced_lyrics_revision != self.state.lyrics_revision
            && self.pending_lyrics_revision != Some(self.state.lyrics_revision)
        {
            self.pending_lyrics_revision = Some(self.state.lyrics_revision);
            self.send(json!({"op":"lyrics_snapshot_full"}));
        }
        // Download snapshots can be large and change on every received chunk.
        // Keep only the scalar counters from polling until the Jobs panel is
        // actually visible; opening it requests the current revision.
        if matches!(self.popup, Some(Popup::Jobs(_)))
            && self.synced_downloads_revision != self.state.downloads_revision
            && self.pending_downloads_revision != Some(self.state.downloads_revision)
        {
            self.pending_downloads_revision = Some(self.state.downloads_revision);
            self.send(json!({"op":"downloads_snapshot"}));
        }
    }
    fn receive_full_state(&mut self, state: Status) -> Result<()> {
        if !self.boss_pending {
            self.boss_mode = state.boss;
        }
        if !state.theme.is_empty()
            && state.theme != self.theme_id
            && std::env::var("WOCLI_THEME").is_err()
        {
            self.theme_id = state.theme.clone();
            self.theme = crate::theme::Theme::from_id(&self.theme_id);
        }
        let refresh = self.library_version != self.library_version()?
            || (self.view == View::Queue && self.rows != state.queue);
        self.synced_queue_revision = state.queue_revision;
        self.synced_lyrics_revision = state.lyrics_revision;
        self.synced_downloads_revision = state.downloads_revision;
        self.pending_queue_revision = None;
        self.pending_lyrics_revision = None;
        self.pending_downloads_revision = None;
        self.state = state;
        if refresh {
            self.reload()?;
        }
        Ok(())
    }
    fn receive_light_state(&mut self, light: LightStatus) -> Result<()> {
        if !self.boss_pending {
            self.boss_mode = light.boss;
        }
        if !light.theme.is_empty()
            && light.theme != self.theme_id
            && std::env::var("WOCLI_THEME").is_err()
        {
            self.theme_id = light.theme.clone();
            self.theme = crate::theme::Theme::from_id(&self.theme_id);
        }
        if self.state.session != light.session {
            self.synced_queue_revision = 0;
            self.synced_lyrics_revision = 0;
            self.synced_downloads_revision = 0;
            self.pending_queue_revision = None;
            self.pending_lyrics_revision = None;
            self.pending_downloads_revision = None;
        }
        let track_changed = self.state.track.as_ref().map(|track| &track.id)
            != light.track.as_ref().map(|track| &track.id);
        let library_changed = self.library_version != self.library_version()?;
        light.apply_to(&mut self.state);
        if track_changed && self.synced_lyrics_revision != self.state.lyrics_revision {
            // Never show the previous track's cached lyrics while the new
            // revision is being fetched; concealment/empty states stay honest.
            self.state.lyrics.clear();
        }
        if library_changed {
            self.reload()?;
        }
        self.sync_heavy_snapshots();
        Ok(())
    }
    fn receive_queue_snapshot(
        &mut self,
        result: std::result::Result<QueueSnapshot, String>,
    ) -> Result<()> {
        match result {
            Ok(snapshot) if snapshot.session == self.state.session => {
                if snapshot.revision >= self.synced_queue_revision {
                    let changed = self.state.queue != snapshot.tracks;
                    self.state.queue = snapshot.tracks;
                    self.state.queue_revision = self.state.queue_revision.max(snapshot.revision);
                    self.synced_queue_revision = snapshot.revision;
                    if self
                        .pending_queue_revision
                        .is_some_and(|pending| snapshot.revision >= pending)
                    {
                        self.pending_queue_revision = None;
                    }
                    if changed && self.view == View::Queue {
                        self.reload()?;
                    }
                }
                self.sync_heavy_snapshots();
            }
            Ok(_) => {}
            Err(error) => {
                self.pending_queue_revision = None;
                self.synced_queue_revision = self.state.queue_revision;
                self.notice(format!("同步播放队列失败：{error}"));
            }
        }
        Ok(())
    }
    fn receive_lyrics_snapshot(&mut self, result: std::result::Result<LyricsSnapshot, String>) {
        match result {
            Ok(snapshot) if snapshot.session == self.state.session => {
                if snapshot.revision >= self.synced_lyrics_revision {
                    self.state.lyrics = snapshot.text;
                    self.state.lyrics_revision = self.state.lyrics_revision.max(snapshot.revision);
                    self.synced_lyrics_revision = snapshot.revision;
                    if self
                        .pending_lyrics_revision
                        .is_some_and(|pending| snapshot.revision >= pending)
                    {
                        self.pending_lyrics_revision = None;
                    }
                }
                self.sync_heavy_snapshots();
            }
            Ok(_) => {}
            Err(error) => {
                self.pending_lyrics_revision = None;
                self.synced_lyrics_revision = self.state.lyrics_revision;
                self.notice(format!("同步歌词失败：{error}"));
            }
        }
    }
    fn receive_downloads_snapshot(
        &mut self,
        result: std::result::Result<DownloadsSnapshot, String>,
    ) {
        match result {
            Ok(snapshot) if snapshot.session == self.state.session => {
                if snapshot.revision >= self.synced_downloads_revision {
                    self.state.downloads = snapshot.jobs;
                    self.state.downloads_revision =
                        self.state.downloads_revision.max(snapshot.revision);
                    self.synced_downloads_revision = snapshot.revision;
                    if self
                        .pending_downloads_revision
                        .is_some_and(|pending| snapshot.revision >= pending)
                    {
                        self.pending_downloads_revision = None;
                    }
                }
                self.sync_heavy_snapshots();
            }
            Ok(_) => {}
            Err(error) => {
                self.pending_downloads_revision = None;
                self.synced_downloads_revision = self.state.downloads_revision;
                self.notice(format!("同步下载任务失败：{error}"));
            }
        }
    }
    fn reload(&mut self) -> Result<()> {
        self.library_version = self.library_version()?;
        self.daily_view = None;
        let selected_id = self.rows.get(self.selected).map(|t| t.id.clone());
        self.pending_entries = if let View::Folder(name) = &self.view {
            self.store.db.query_row("SELECT COUNT(*) FROM playlist_imports p,json_each(p.data,'$.entries') e WHERE p.name=? AND json_extract(e.value,'$.status')!='matched' AND COALESCE(json_extract(e.value,'$.duplicate'),0)=0", [name], |r|r.get(0))?
        } else {
            0
        };
        self.folders = self.store.folders()?;
        let likes = self.store.favorites()?;
        self.liked = likes.iter().map(|t| t.id.clone()).collect();
        self.rows = match &self.view {
            View::Likes => likes,
            View::Queue => self.state.queue.clone(),
            View::History => self.store.history()?,
            View::Daily => {
                let daily =
                    crate::recommend::daily(&self.store, &Provider::new(false), true, false)?;
                self.daily_view = Some(daily.clone());
                daily.items.into_iter().map(|item| item.track).collect()
            }
            View::Folder(name) => self.store.folder(name).unwrap_or_default(),
            View::Search => self.search_rows.clone(),
        };
        if let Some(index) = selected_id.and_then(|id| {
            if self.rows.get(self.selected).is_some_and(|t| t.id == id) {
                Some(self.selected)
            } else {
                self.rows.iter().position(|t| t.id == id)
            }
        }) {
            self.selected = index;
        }
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.table
            .select((!self.rows.is_empty()).then_some(self.selected));
        Ok(())
    }
    fn notice(&mut self, value: impl Into<String>) {
        self.toast = Some((value.into(), Instant::now()));
    }
    fn send(&self, mut value: Value) {
        if value.get("reply").is_none() {
            value["reply"] = json!("light");
        }
        let _ = self.tx.send(Request {
            value,
            start: true,
            download_serial: None,
            boss_serial: None,
        });
    }
    fn current(&self) -> Option<Track> {
        if self.full_lyrics {
            self.state.track.clone()
        } else {
            self.rows.get(self.selected).cloned()
        }
    }
    fn navigate(&mut self, view: View) -> Result<()> {
        if let View::Folder(name) = &view {
            self.store.save("rust.ui.folder", name)?;
        }
        self.view = view;
        self.selected = 0;
        self.rows.clear();
        self.full_lyrics = false;
        self.editing = false;
        self.nav_focus = false;
        self.table = TableState::default();
        self.last_click = None;
        self.reload()
    }
    fn search(&mut self) {
        if self.search_query.is_empty() {
            return;
        }
        self.serial += 1;
        self.searching = true;
        self.search_error.clear();
        self.editing = false;
        // Results belong to one submitted query/page. Do not leave old songs
        // playable under the next page's label while its request is pending.
        self.search_rows.clear();
        self.rows.clear();
        self.selected = 0;
        self.table = TableState::default();
        self.last_click = None;
        let (serial, query, page, tx, direct) = (
            self.serial,
            self.search_query.clone(),
            self.page,
            self.events.clone(),
            self.paths.settings().map(|s| s.direct).unwrap_or(false),
        );
        thread::spawn(move || {
            let result = Provider::new(direct)
                .search(&query, page - 1, 20)
                .map_err(|e| e.to_string());
            let _ = tx.send(Message::Search(serial, result));
        });
    }
    fn menu(&mut self, title: &str, caption: String, items: Vec<(String, Action)>) {
        self.popup = Some(Popup::Menu(Menu {
            title: title.into(),
            caption,
            items,
            selected: 0,
        }));
    }
    fn collect(&mut self, track: Track) -> Result<()> {
        let mut items = vec![];
        for (name, count) in &self.folders {
            let present = self.store.folder(name)?.iter().any(|t| t.id == track.id);
            items.push((
                format!("{name}  ·  {count}{}", if present { "  ✓" } else { "" }),
                Action::Collected(name.clone(), track.clone()),
            ));
        }
        items.push((
            "＋ 新建收藏夹…".into(),
            Action::NewFolder(Some(track.clone())),
        ));
        self.menu("收藏到", track.title, items);
        Ok(())
    }
    fn act(&mut self, action: Action) -> Result<()> {
        if !matches!(action, Action::Search) {
            self.editing = false;
        }
        match action {
            Action::View(view) => {
                self.popup = None;
                self.navigate(view)?;
            }
            Action::Library => {
                let mut items: Vec<_> = self
                    .navigation()
                    .into_iter()
                    .map(|(label, view)| (label, Action::View(view)))
                    .collect();
                items.push(("导入歌单… (I)".into(), Action::ImportPlaylist));
                if let View::Folder(name) = &self.view {
                    items.push((
                        "导出当前歌单… (E)".into(),
                        Action::ExportPlaylist(name.clone()),
                    ));
                }
                items.push(("切换主题… (T)".into(), Action::ThemeMenu));
                self.menu("音乐库", String::new(), items);
            }
            Action::Search => {
                if self.view != View::Search {
                    self.before_search = self.view.clone();
                }
                self.view = View::Search;
                self.full_lyrics = false;
                self.editing = true;
                self.nav_focus = false;
                self.last_click = None;
                self.reload()?;
            }
            Action::Visualizer => {
                self.visualizer = !self.visualizer;
                self.visual_bars = [0.; 8];
                self.visual_peaks = [0.; 8];
                self.visual_velocity = [0.; 8];
                self.visual_updated = Instant::now();
                self.notice(if self.visualizer {
                    "频谱已开启 · V 关闭"
                } else {
                    "频谱已关闭"
                });
            }
            Action::DailyRefresh => {
                if !self.daily_pending {
                    self.daily_pending = true;
                    self.notice("正在在线刷新每日推荐…");
                    let paths = self.paths.clone();
                    let events = self.events.clone();
                    thread::spawn(move || {
                        let result = (|| {
                            let direct = paths.settings()?.direct;
                            let store = Store::open(&paths)?;
                            let daily = crate::recommend::daily(
                                &store,
                                &Provider::new(direct),
                                false,
                                true,
                            )?;
                            Ok::<_, crate::model::Error>((daily.items.len(), daily.warnings))
                        })()
                        .map_err(|e| e.to_string());
                        let _ = events.send(Message::DailyRefreshed(result));
                    });
                }
            }
            Action::DailyExclude(track) => {
                crate::recommend::set_blocked(&self.store, &track.id, true)?;
                self.popup = None;
                self.reload()?;
                self.notice("已从日推排除；按 u 管理已排除歌曲");
            }
            Action::DailyExcluded => {
                let mut ids: Vec<_> = crate::recommend::blocked(&self.store)?
                    .into_iter()
                    .collect();
                ids.sort();
                let mut items = Vec::new();
                for id in ids {
                    let label = self
                        .store
                        .track(&id)?
                        .map(|t| format!("{} · {}", t.title, t.artist))
                        .unwrap_or_else(|| id.clone());
                    items.push((label, Action::DailyRestore(id)));
                }
                if items.is_empty() {
                    self.notice("没有排除的歌曲");
                } else {
                    self.menu("已排除歌曲", "选择歌曲以恢复推荐资格".into(), items);
                }
            }
            Action::DailyRestore(id) => {
                crate::recommend::set_blocked(&self.store, &id, false)?;
                self.popup = None;
                self.reload()?;
                self.notice("已恢复推荐资格；如未出现，请按 r 刷新");
            }
            Action::DailyAdd => {
                if self.rows.is_empty() {
                    self.notice("每日推荐为空");
                } else {
                    self.send(json!({"op":"queue_add","tracks":self.rows,"next":false}));
                    self.notice("已加入播放队列");
                }
            }
            Action::SearchGo => {
                if self.query.trim().is_empty() {
                    self.editing = true;
                    self.notice("请输入搜索内容");
                    return Ok(());
                }
                self.editing = false;
                self.search_query = self.query.trim().to_string();
                self.page = 1;
                self.total = 0;
                self.search();
            }
            Action::Page(delta) => {
                if self.view != View::Search || self.searching || self.search_query.is_empty() {
                    return Ok(());
                }
                if self.query.trim() != self.search_query {
                    self.editing = true;
                    self.notice("搜索内容已更改，请按 Enter 重新搜索");
                    return Ok(());
                }
                let next = self.page.saturating_add_signed(delta as isize).max(1);
                if next <= self.total.div_ceil(20).max(1) && next != self.page {
                    self.page = next;
                    self.search();
                }
            }
            Action::Lyrics => {
                self.editing = false;
                self.popup = None;
                self.full_lyrics = !self.full_lyrics;
                self.nav_focus = false;
                self.last_click = None;
            }
            Action::Jobs => {
                self.popup = Some(Popup::Jobs(0));
                self.sync_heavy_snapshots();
            }
            Action::Help => self.popup = Some(Popup::Help(0)),
            Action::ThemeMenu => {
                let items: Vec<_> = crate::theme::THEMES
                    .iter()
                    .map(|def| {
                        let active = self.theme_id == def.id;
                        let prefix = if active { "● " } else { "  " };
                        (
                            format!("{prefix}{}", def.name),
                            Action::ThemeSelect(def.id.to_string()),
                        )
                    })
                    .collect();
                let selected = crate::theme::THEMES
                    .iter()
                    .position(|def| def.id == self.theme_id)
                    .unwrap_or(0);
                self.popup = Some(Popup::Menu(Menu {
                    title: "主题选择 (Theme)".into(),
                    caption: "Enter 应用 · Esc 关闭 · t 快捷键".into(),
                    items,
                    selected,
                }));
            }
            Action::ThemeSelect(id) => {
                self.popup = None;
                self.theme_id = crate::theme::Theme::normalize_id(&id).to_string();
                self.theme = crate::theme::Theme::from_id(&self.theme_id);
                let name = crate::theme::Theme::name_of(&self.theme_id);
                self.notice(format!("已切换主题：{name}"));
                // The daemon is the single runtime settings writer. TUI paints
                // optimistically and any full-status response reflects the
                // committed value; this avoids lost updates to concurrent keys.
                self.send(json!({"op":"config","key":"theme","value":&self.theme_id}));
            }
            Action::Play(index) => {
                self.editing = false;
                if index < self.rows.len() {
                    if self.view == View::Queue {
                        // The daemon already owns this queue; send only the
                        // position and an identity guard instead of rewriting
                        // every track and the whole queue on each Enter.
                        self.send(json!({
                            "op":"play",
                            "index":index,
                            "track_id":self.rows[index].id,
                        }));
                    } else {
                        self.send(json!({"op":"play","tracks":self.rows,"index":index}));
                    }
                }
            }
            Action::Select(index) => {
                self.editing = false;
                self.selected = index.min(self.rows.len().saturating_sub(1));
                self.table.select(Some(self.selected));
                self.nav_focus = false;
                if self
                    .last_click
                    .is_some_and(|(i, at)| i == index && at.elapsed() < Duration::from_millis(350))
                {
                    self.act(Action::Play(index))?;
                    self.last_click = None;
                } else {
                    self.last_click = Some((index, Instant::now()));
                }
            }
            Action::Control(value) => {
                self.editing = false;
                if !matches!(
                    value["op"].as_str(),
                    Some("download_retry" | "download_cancel")
                ) {
                    self.popup = None;
                }
                self.send(value);
            }
            Action::Toggle => {
                self.editing = false;
                if ["stopped", "error", ""].contains(&self.state.phase.as_str()) {
                    if self.state.track.is_some() {
                        self.send(json!({"op":"retry"}));
                    } else if !self.rows.is_empty() {
                        self.act(Action::Play(self.selected))?;
                    } else {
                        self.send(json!({"op":"toggle"}));
                    }
                } else {
                    self.send(json!({"op":"toggle"}));
                }
            }
            Action::Mode => self.menu(
                "播放方式",
                String::new(),
                MODES
                    .iter()
                    .map(|m| {
                        (
                            format!(
                                "{}{}",
                                mode_label(m),
                                if self.state.mode == *m { "  ✓" } else { "" }
                            ),
                            Action::Control(json!({"op":"mode","value":m})),
                        )
                    })
                    .collect(),
            ),
            Action::Quality(retry) => self.menu(
                if retry {
                    "切换音质并重试"
                } else {
                    "默认音质"
                },
                String::new(),
                QUALITIES
                    .iter()
                    .map(|q| {
                        (
                            format!(
                                "{}{}",
                                q,
                                if (if retry {
                                    &self.state.requested_quality
                                } else {
                                    &self.state.default_quality
                                }) == *q
                                {
                                    "  ✓"
                                } else {
                                    ""
                                }
                            ),
                            Action::Control(if retry {
                                json!({"op":"retry","quality":q})
                            } else {
                                json!({"op":"config","key":"quality","value":q})
                            }),
                        )
                    })
                    .collect(),
            ),
            Action::Collect(track) => self.collect(track)?,
            Action::Collected(name, track) => {
                self.store.collect(&name, &track)?;
                self.store.save("rust.ui.last_collection", &name)?;
                self.popup = None;
                self.reload()?;
                self.notice(format!("已收藏到 {name}"));
            }
            Action::NewFolder(track) => {
                self.popup = Some(Popup::Input {
                    title: "新建收藏夹".into(),
                    value: String::new(),
                    kind: InputKind::Folder(track),
                })
            }
            Action::Rename(name) => {
                self.popup = Some(Popup::Input {
                    title: "重命名收藏夹".into(),
                    value: name.clone(),
                    kind: InputKind::Rename(name),
                })
            }
            Action::FolderMenu(name) => self.menu(
                "收藏夹",
                name.clone(),
                vec![
                    ("重命名…".into(), Action::Rename(name.clone())),
                    ("导出歌单…".into(), Action::ExportPlaylist(name.clone())),
                    (
                        "导入条目 / 重试匹配…".into(),
                        Action::InspectPlaylist(name.clone()),
                    ),
                    ("删除收藏夹…".into(), Action::ConfirmDelete(name)),
                ],
            ),
            Action::ConfirmDelete(name) => self.menu(
                "删除收藏夹？",
                name.clone(),
                vec![
                    ("取消".into(), Action::Close),
                    ("删除收藏夹".into(), Action::DeleteFolder(name)),
                ],
            ),
            Action::DeleteFolder(name) => {
                self.store.delete(&name)?;
                self.popup = None;
                self.navigate(View::Likes)?;
                self.notice("收藏夹已删除");
            }
            Action::Remove(track) => {
                match &self.view {
                    View::Folder(name) => self.store.remove(name, &track.id)?,
                    View::Likes => {
                        if self.store.is_favorite(&track.id) {
                            self.store.favorite(&track)?;
                        }
                    }
                    View::Queue => self.send(
                        json!({"op":"queue_remove","index":self.selected,"track_id":track.id}),
                    ),
                    _ => {}
                }
                self.popup = None;
                self.reload()?;
            }
            Action::Song(track) => {
                let mut items = vec![
                    ("收藏到…".into(), Action::Collect(track.clone())),
                    (
                        if self.liked.contains(&track.id) {
                            "取消喜欢"
                        } else {
                            "喜欢"
                        }
                        .into(),
                        Action::Control(json!({"op":"like","track":track})),
                    ),
                    (
                        "下一首播放".into(),
                        Action::Control(json!({"op":"queue_add","tracks":[track],"next":true})),
                    ),
                    (
                        "加入播放队列".into(),
                        Action::Control(json!({"op":"queue_add","tracks":[track]})),
                    ),
                    ("下载…".into(), Action::Download(track.clone())),
                ];
                if !self.full_lyrics
                    && matches!(self.view, View::Folder(_) | View::Likes | View::Queue)
                {
                    items.push(("从列表移除".into(), Action::Remove(track.clone())));
                }
                if self.view == View::Daily {
                    items.push(("日推不再推荐".into(), Action::DailyExclude(track.clone())));
                }
                self.menu(
                    "歌曲操作",
                    format!("{} · {}", track.title, track.artist),
                    items,
                );
            }
            Action::DownloadCurrent => {
                if let Some(track) = self.current().or_else(|| self.state.track.clone()) {
                    self.act(Action::Download(track))?;
                } else {
                    self.notice("请先在曲库或搜索结果中选择歌曲，再按 d 下载");
                }
            }
            Action::Download(track) => {
                if !track.path.is_empty() {
                    self.popup = None;
                    self.notice(format!("该歌曲已在本地：{}", track.path));
                    return Ok(());
                }
                self.download_serial += 1;
                self.download_pending = false;
                self.download_error.clear();
                let directory = std::env::var("WOCLI_DOWNLOAD_DIR")
                    .ok()
                    .or_else(|| {
                        self.store
                            .load::<String>("rust.ui.download_directory")
                            .ok()
                            .flatten()
                    })
                    .unwrap_or_else(|| "~/Music/wocli".into());
                let quality = QUALITIES
                    .iter()
                    .position(|q| *q == self.state.default_quality)
                    .unwrap_or(0);
                self.popup = Some(Popup::Download {
                    track,
                    directory,
                    quality,
                    lyrics: true,
                    focus: 0,
                });
            }
            Action::DownloadField(field) => {
                if let Some(Popup::Download {
                    quality,
                    lyrics,
                    focus,
                    ..
                }) = &mut self.popup
                {
                    if field <= 2 {
                        *focus = field;
                        if field == 1 {
                            *quality = (*quality + 1) % QUALITIES.len();
                        }
                        if field == 2 {
                            *lyrics = !*lyrics;
                        }
                    }
                }
            }
            Action::DownloadGo => {
                if self.download_pending {
                    return Ok(());
                }
                if let Some(Popup::Download {
                    track,
                    directory,
                    quality,
                    lyrics,
                    ..
                }) = self.popup.clone()
                {
                    if directory.trim().is_empty() {
                        self.download_error = "下载目录不能为空，请填写保存位置".into();
                        return Ok(());
                    }
                    let path = crate::cli::expand_path(directory.trim());
                    let path = if path.is_absolute() {
                        path
                    } else {
                        std::env::current_dir()?.join(path)
                    };
                    self.store.save("rust.ui.download_directory", &directory)?;
                    self.download_pending = true;
                    self.download_error.clear();
                    if self.tx.send(Request { value: json!({"op":"download","track":track,"directory":path,"quality":QUALITIES[quality],"lyrics":lyrics}), start: true, download_serial: Some(self.download_serial), boss_serial: None }).is_err() {
                        self.download_pending = false;
                        self.download_error = "下载服务连接已关闭，请重新打开播放器".into();
                    }
                }
            }
            Action::Volume(delta) => self.send(json!({"op":"volume_delta","delta":delta})),
            Action::Close => self.close_transfer(),
            Action::ImportPlaylist => self.open_transfer(None),
            Action::InspectPlaylist(name) => {
                let list = crate::playlists::stored(&self.store, &name)?;
                self.close_transfer();
                self.popup = Some(Popup::Transfer(transfer::Dialog {
                    existing: true,
                    stage: transfer::Stage::Review(std::sync::Arc::new(list)),
                    ..transfer::Dialog::default()
                }));
            }
            Action::ExportPlaylist(name) => self.open_transfer(Some(name)),
            Action::TransferGo => self.transfer_go()?,
            Action::TransferField(field) => {
                if let Some(Popup::Transfer(dialog)) = &mut self.popup {
                    dialog.focus = field;
                    if field == 3 {
                        dialog.title_first = !dialog.title_first;
                    }
                    if field == 4 {
                        dialog.offline = !dialog.offline;
                    }
                }
            }
            Action::TransferChoose(index) => {
                if let Some(Popup::Transfer(dialog)) = &mut self.popup {
                    dialog.selected = index;
                }
                self.transfer_go()?;
            }
            Action::SubmitInput => self.submit_input()?,
            Action::JobSelect(index) => self.popup = Some(Popup::Jobs(index)),
            Action::Boss => {
                let target = !self.boss_mode;
                self.boss_serial += 1;
                self.boss_pending = true;
                self.boss_mode = target;
                if target {
                    self.boss_entered = Instant::now();
                }
                self.seek = None;
                self.last_click = None;
                if self
                    .tx
                    .send(Request {
                        value: json!({"op":"boss","active":target}),
                        start: true,
                        download_serial: None,
                        boss_serial: Some(self.boss_serial),
                    })
                    .is_err()
                {
                    self.boss_pending = false;
                    self.boss_mode = self.state.boss;
                    self.notice("老板模式切换失败：后台连接已关闭");
                }
            }
            Action::Seek => {}
        }
        Ok(())
    }
    fn submit_input(&mut self) -> Result<()> {
        if let Some(Popup::Input { value, kind, .. }) = self.popup.clone() {
            let name = value.trim();
            match kind {
                InputKind::Folder(track) => {
                    if self.folders.iter().any(|(v, _)| v == name) {
                        return Err(crate::model::Error::new("已存在同名收藏夹"));
                    }
                    self.store.create_folder(name)?;
                    if let Some(track) = track {
                        self.store.collect(name, &track)?;
                        self.notice(format!("已收藏到 {name}"));
                    } else {
                        self.navigate(View::Folder(name.into()))?;
                    }
                }
                InputKind::Rename(old) => {
                    self.store.rename(&old, name)?;
                    self.navigate(View::Folder(name.into()))?;
                }
            }
            self.popup = None;
            self.reload()?;
        }
        Ok(())
    }
    fn key(&mut self, key: KeyEvent) -> Result<bool> {
        let boss_key = key.code == KeyCode::F(12)
            || (key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('b' | 'B')))
            || key.code == KeyCode::Char('B');
        if key.kind == event::KeyEventKind::Repeat && (boss_key || self.boss_mode) {
            return Ok(false);
        }
        if self.boss_mode {
            if key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('q' | 'c'))
            {
                return Ok(true);
            }
            if key.code == KeyCode::Esc
                || key.code == KeyCode::F(12)
                || matches!(key.code, KeyCode::Char('b' | 'B'))
            {
                self.act(Action::Boss)?;
            }
            return Ok(false);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('q' | 'c'))
        {
            return Ok(true);
        }
        if key.code == KeyCode::F(12)
            || (key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('b' | 'B')))
            || (!self.editing
                && !matches!(
                    self.popup,
                    Some(Popup::Input { .. } | Popup::Download { .. } | Popup::Transfer(_))
                )
                && key.code == KeyCode::Char('B'))
        {
            self.act(Action::Boss)?;
            return Ok(false);
        }
        if self.undersized {
            match key.code {
                KeyCode::Char('q') if !self.editing && self.popup.is_none() => return Ok(true),
                KeyCode::Media(MediaKeyCode::Pause) => self.send(json!({"op":"pause"})),
                KeyCode::Media(MediaKeyCode::Stop) => self.send(json!({"op":"stop"})),
                _ => {}
            }
            return Ok(false);
        }
        if let KeyCode::Media(media) = key.code {
            // Hardware controls must not discard a half-written search or dialog.
            let popup = self.popup.clone();
            let editing = self.editing;
            match media {
                MediaKeyCode::PlayPause => {
                    self.act(Action::Toggle)?;
                }
                MediaKeyCode::Play => {
                    if self.state.track.is_none() {
                        self.act(Action::Toggle)?;
                    } else {
                        self.send(json!({"op":"resume"}));
                    }
                }
                MediaKeyCode::Pause => self.send(json!({"op":"pause"})),
                MediaKeyCode::TrackNext => {
                    self.act(Action::Control(json!({"op":"next"})))?;
                }
                MediaKeyCode::TrackPrevious => {
                    self.act(Action::Control(json!({"op":"prev"})))?;
                }
                MediaKeyCode::FastForward => self.send(json!({"op":"seek","seconds":5})),
                MediaKeyCode::Rewind => self.send(json!({"op":"seek","seconds":-5})),
                MediaKeyCode::Stop => {
                    self.act(Action::Control(json!({"op":"stop"})))?;
                }
                MediaKeyCode::LowerVolume => {
                    self.act(Action::Volume(-5))?;
                }
                MediaKeyCode::RaiseVolume => {
                    self.act(Action::Volume(5))?;
                }
                MediaKeyCode::MuteVolume => {
                    self.act(Action::Control(json!({"op":"volume","value":0})))?;
                }
                _ => {}
            }
            self.popup = popup;
            self.editing = editing;
            return Ok(false);
        }
        if matches!(self.popup, Some(Popup::Transfer(_))) {
            self.transfer_key(key)?;
            return Ok(false);
        }
        if let Some(popup) = &mut self.popup {
            if key.code == KeyCode::Esc {
                self.popup = None;
                return Ok(false);
            }
            match popup {
                Popup::Menu(menu) => match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        menu.selected = menu.selected.saturating_sub(1)
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        menu.selected = (menu.selected + 1).min(menu.items.len().saturating_sub(1))
                    }
                    KeyCode::Enter => {
                        let action = menu.items.get(menu.selected).map(|v| v.1.clone());
                        if let Some(action) = action {
                            self.act(action)?;
                        }
                    }
                    _ => {}
                },
                Popup::Input { value, .. } => match key.code {
                    KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                        value.push(c)
                    }
                    KeyCode::Backspace => {
                        value.pop();
                    }
                    KeyCode::Enter => self.submit_input()?,
                    _ => {}
                },
                Popup::Download {
                    directory,
                    quality,
                    lyrics,
                    focus,
                    ..
                } => match key.code {
                    KeyCode::Tab | KeyCode::Down => *focus = (*focus + 1) % 3,
                    KeyCode::BackTab | KeyCode::Up => *focus = (*focus + 2) % 3,
                    KeyCode::Char(c)
                        if *focus == 0 && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        directory.push(c)
                    }
                    KeyCode::Backspace if *focus == 0 => {
                        directory.pop();
                    }
                    KeyCode::Left if *focus == 1 => {
                        *quality = (*quality + QUALITIES.len() - 1) % QUALITIES.len()
                    }
                    KeyCode::Right | KeyCode::Char(' ') if *focus == 1 => {
                        *quality = (*quality + 1) % QUALITIES.len()
                    }
                    KeyCode::Char(' ') if *focus == 2 => *lyrics = !*lyrics,
                    KeyCode::Enter => {
                        if *focus == 1 {
                            *quality = (*quality + 1) % QUALITIES.len();
                        } else if *focus == 2 {
                            *lyrics = !*lyrics;
                        } else {
                            self.act(Action::DownloadGo)?;
                        }
                    }
                    _ => {}
                },
                Popup::Jobs(index) => {
                    *index = (*index).min(self.state.downloads.len().saturating_sub(1));
                    match key.code {
                        KeyCode::Char('d') => self.act(Action::DownloadCurrent)?,
                        KeyCode::Up | KeyCode::Char('k') => *index = index.saturating_sub(1),
                        KeyCode::Down | KeyCode::Char('j') => {
                            *index = (*index + 1).min(self.state.downloads.len().saturating_sub(1))
                        }
                        KeyCode::Home | KeyCode::Char('g') => *index = 0,
                        KeyCode::End | KeyCode::Char('G') => {
                            *index = self.state.downloads.len().saturating_sub(1)
                        }
                        KeyCode::Char('r') | KeyCode::Char('c') => {
                            if let Some(job) = self.state.downloads.get(*index) {
                                self.send(json!({"op":if key.code==KeyCode::Char('r'){"download_retry"}else{"download_cancel"},"id":job.id}));
                            }
                        }
                        _ => {}
                    }
                }
                Popup::Transfer(_) => unreachable!(),
                Popup::Help(offset) => {
                    let visible = self.popup_area.height.saturating_sub(3).max(1) as usize;
                    let max = HELP_LINES.len().saturating_sub(visible);
                    match key.code {
                        KeyCode::Char('?') => self.popup = None,
                        KeyCode::Up | KeyCode::Char('k') => *offset = offset.saturating_sub(1),
                        KeyCode::Down | KeyCode::Char('j') => *offset = (*offset + 1).min(max),
                        KeyCode::PageUp => *offset = offset.saturating_sub(visible),
                        KeyCode::PageDown => *offset = (*offset + visible).min(max),
                        KeyCode::Home => *offset = 0,
                        KeyCode::End => *offset = max,
                        _ => {}
                    }
                }
            }
            return Ok(false);
        }
        if self.editing {
            match key.code {
                KeyCode::Esc => {
                    self.editing = false;
                    if self.query.is_empty() {
                        self.navigate(self.before_search.clone())?;
                    }
                }
                KeyCode::Enter => self.act(Action::SearchGo)?,
                KeyCode::Tab | KeyCode::Down | KeyCode::Up => {
                    self.editing = false;
                }
                KeyCode::Backspace => {
                    self.query.pop();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.query.push(c)
                }
                _ => {}
            }
            return Ok(false);
        }
        let action = match key.code {
            KeyCode::Char('q') => return Ok(true),
            KeyCode::Char('/') => Some(Action::Search),
            KeyCode::Char('f') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(Action::Search)
            }
            KeyCode::Char('?') => Some(Action::Help),
            KeyCode::Char('t' | 'T') => Some(Action::ThemeMenu),
            KeyCode::Char('v') => Some(Action::Lyrics),
            KeyCode::Char('V') => Some(Action::Visualizer),
            KeyCode::Char('b') => Some(Action::Library),
            KeyCode::Char('m') => {
                let next = match self.state.mode.as_str() {
                    "list" => "repeat",
                    "repeat" => "single",
                    "single" => "shuffle",
                    _ => "list",
                };
                self.notice(format!("播放方式：{}", mode_label(next)));
                Some(Action::Control(json!({"op":"mode","value":next})))
            }
            KeyCode::Char('n') => Some(Action::NewFolder(None)),
            KeyCode::Char('I') => Some(Action::ImportPlaylist),
            KeyCode::Char('E') => {
                if let View::Folder(name) = &self.view {
                    Some(Action::ExportPlaylist(name.clone()))
                } else {
                    self.notice("请先打开需要导出的歌单");
                    None
                }
            }
            KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(Action::Control(json!({"op":"retry"})))
            }
            KeyCode::Char('r') => {
                if self.view == View::Daily {
                    Some(Action::DailyRefresh)
                } else if let View::Folder(name) = &self.view {
                    Some(Action::Rename(name.clone()))
                } else {
                    None
                }
            }
            KeyCode::Char('u')
                if self.view == View::Daily && !key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                Some(Action::DailyExcluded)
            }
            KeyCode::Char('l') => Some(Action::Control(json!({"op":"lyrics_retry"}))),
            KeyCode::Char('c') => self.current().map(Action::Collect),
            KeyCode::Char('x') => self.current().map(Action::Song),
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(Action::Page(1))
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(Action::Page(-1))
            }
            KeyCode::Char('d') => self.current().map(Action::Download),
            KeyCode::Char('D') => Some(Action::Jobs),
            KeyCode::Char('f') => self
                .current()
                .map(|t| Action::Control(json!({"op":"like","track":t}))),
            KeyCode::Char('a') => self
                .current()
                .map(|t| Action::Control(json!({"op":"queue_add","tracks":[t]}))),
            KeyCode::Char(' ') => Some(Action::Toggle),
            KeyCode::Char('+') | KeyCode::Char('=') => Some(Action::Volume(5)),
            KeyCode::Char('-') => Some(Action::Volume(-5)),
            KeyCode::Char('[' | '<') => Some(Action::Control(json!({"op":"prev"}))),
            KeyCode::Char(']' | '>') => Some(Action::Control(json!({"op":"next"}))),
            KeyCode::Left | KeyCode::Right if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(Action::Control(
                    json!({"op":if key.code==KeyCode::Left {"prev"}else{"next"}}),
                ))
            }
            KeyCode::Left | KeyCode::Right => Some(Action::Control(
                json!({"op":"seek","seconds":if key.code==KeyCode::Left {-5}else{5}}),
            )),
            KeyCode::PageUp => Some(Action::Page(-1)),
            KeyCode::PageDown => Some(Action::Page(1)),
            KeyCode::Home | KeyCode::Char('g') if !self.full_lyrics => {
                if self.nav_focus {
                    self.nav.select(Some(0));
                } else {
                    self.selected = 0;
                    self.table.select((!self.rows.is_empty()).then_some(0));
                }
                None
            }
            KeyCode::End | KeyCode::Char('G') if !self.full_lyrics => {
                if self.nav_focus {
                    let len = self.navigation().len();
                    self.nav.select(Some(len.saturating_sub(1)));
                } else {
                    self.selected = self.rows.len().saturating_sub(1);
                    self.table
                        .select((!self.rows.is_empty()).then_some(self.selected));
                }
                None
            }
            KeyCode::Tab | KeyCode::BackTab => {
                if !self.sidebar_visible {
                    Some(Action::Library)
                } else {
                    self.nav_focus = !self.nav_focus;
                    if self.nav_focus {
                        self.nav.select(Some(
                            self.navigation()
                                .iter()
                                .position(|(_, view)| *view == self.view)
                                .unwrap_or(0),
                        ));
                    }
                    None
                }
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k') if !self.full_lyrics => {
                let up = matches!(key.code, KeyCode::Up | KeyCode::Char('k'));
                if self.nav_focus {
                    let len = self.navigation().len();
                    let i = self.nav.selected().unwrap_or(0);
                    self.nav.select(Some(if up {
                        i.saturating_sub(1)
                    } else {
                        (i + 1).min(len.saturating_sub(1))
                    }));
                } else {
                    self.selected = if up {
                        self.selected.saturating_sub(1)
                    } else {
                        (self.selected + 1).min(self.rows.len().saturating_sub(1))
                    };
                    self.table
                        .select((!self.rows.is_empty()).then_some(self.selected));
                }
                None
            }
            KeyCode::Enter if self.nav_focus => self
                .navigation()
                .get(self.nav.selected().unwrap_or(0))
                .map(|(_, v)| Action::View(v.clone())),
            KeyCode::Enter if self.full_lyrics => Some(Action::Toggle),
            KeyCode::Enter => Some(Action::Play(self.selected)),
            KeyCode::Delete | KeyCode::Backspace if !self.full_lyrics && !self.nav_focus => {
                self.current().map(Action::Remove)
            }
            KeyCode::Esc => {
                if self.full_lyrics {
                    self.full_lyrics = false;
                } else if self.view == View::Search {
                    self.navigate(self.before_search.clone())?;
                }
                None
            }
            _ => None,
        };
        if let Some(action) = action {
            self.act(action)?;
        }
        Ok(false)
    }
    fn navigation_entries(&self) -> Vec<(&'static str, String, Option<usize>, View)> {
        let mut items = vec![
            ("♥", "我喜欢".into(), Some(self.liked.len()), View::Likes),
            (
                "≡",
                "播放队列".into(),
                Some(self.state.queue.len()),
                View::Queue,
            ),
            ("◷", "最近播放".into(), None, View::History),
            ("✦", "每日推荐".into(), None, View::Daily),
        ];
        items.extend(
            self.folders
                .iter()
                .map(|(name, count)| ("▸", name.clone(), Some(*count), View::Folder(name.clone()))),
        );
        items
    }
    fn navigation(&self) -> Vec<(String, View)> {
        self.navigation_entries()
            .into_iter()
            .map(|(icon, name, count, view)| {
                let label = match count {
                    Some(count) => format!("{icon} {name}  {count}"),
                    None => format!("{icon} {name}"),
                };
                (label, view)
            })
            .collect()
    }
    fn message(&mut self, message: Message) -> Result<()> {
        match message {
            Message::Transfer(serial, update) => self.transfer_update(serial, update)?,
            Message::DailyRefreshed(result) => {
                self.daily_pending = false;
                match result {
                    Ok((n, warnings)) => {
                        self.reload()?;
                        self.notice(if warnings.is_empty() {
                            format!("每日推荐已刷新：{n} 首")
                        } else {
                            format!("每日推荐已刷新：{n} 首；部分搜索失败")
                        });
                    }
                    Err(error) => self.notice(format!("每日推荐刷新失败：{error}")),
                }
            }
            Message::State(state) => {
                self.receive_full_state(*state)?;
            }
            Message::Light(light) => {
                self.receive_light_state(*light)?;
            }
            Message::QueueSnapshot(result) => {
                self.receive_queue_snapshot(result)?;
            }
            Message::LyricsSnapshot(result) => {
                self.receive_lyrics_snapshot(result);
            }
            Message::DownloadsSnapshot(result) => {
                self.receive_downloads_snapshot(result);
            }
            Message::Boss(serial, result) => {
                if serial == self.boss_serial {
                    self.boss_pending = false;
                    match result {
                        Ok(state) => {
                            self.boss_mode = state.boss;
                            self.synced_queue_revision = state.queue_revision;
                            self.synced_lyrics_revision = state.lyrics_revision;
                            self.synced_downloads_revision = state.downloads_revision;
                            self.pending_queue_revision = None;
                            self.pending_lyrics_revision = None;
                            self.pending_downloads_revision = None;
                            self.state = *state;
                            self.reload()?;
                        }
                        Err(error) => {
                            self.boss_mode = self.state.boss;
                            self.notice(format!("老板模式切换失败：{error}"));
                        }
                    }
                }
            }
            Message::Offline => {
                self.state.phase = "stopped".into();
                self.state.track = None;
            }
            Message::Error(error) => self.notice(error),
            Message::Download(serial, result) => {
                let active = serial == self.download_serial;
                if active {
                    self.download_pending = false;
                }
                match result {
                    Ok(state) => {
                        let track_id = match &self.popup {
                            Some(Popup::Download { track, .. }) => Some(track.id.clone()),
                            _ => None,
                        };
                        self.pending_queue_revision = None;
                        self.pending_lyrics_revision = None;
                        self.pending_downloads_revision = None;
                        self.state = *state;
                        self.synced_queue_revision = self.state.queue_revision;
                        self.synced_lyrics_revision = self.state.lyrics_revision;
                        self.synced_downloads_revision = self.state.downloads_revision;
                        self.reload()?;
                        if active && track_id.is_some() {
                            let index = self
                                .state
                                .downloads
                                .iter()
                                .rposition(|job| Some(&job.track.id) == track_id.as_ref())
                                .unwrap_or(0);
                            self.popup = Some(Popup::Jobs(index));
                        }
                    }
                    Err(error) if active => {
                        self.download_error = error.clone();
                        if !matches!(self.popup, Some(Popup::Download { .. })) {
                            self.notice(error);
                        }
                    }
                    _ => {}
                }
            }
            Message::Search(serial, result) if serial == self.serial => {
                self.searching = false;
                match result {
                    Ok((total, tracks)) => {
                        self.store.remember(&tracks)?;
                        self.search_rows = tracks;
                        self.total = total;
                        if self.view == View::Search {
                            self.selected = 0;
                            self.rows.clear();
                            self.table = TableState::default();
                            self.last_click = None;
                        }
                        self.reload()?;
                    }
                    Err(error) => self.search_error = error,
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn hit(&mut self, rect: Rect, action: Action) {
        if rect.width > 0 && rect.height > 0 {
            self.hits.push(Hit { rect, action });
        }
    }
    fn button(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        label: &str,
        action: Action,
        primary: bool,
    ) {
        if area.width == 0 {
            return;
        }
        let style = if primary {
            Style::default()
                .fg(self.theme.bg)
                .bg(self.theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            // Quiet text actions: only the primary action gets a solid pill.
            // This removes the wall of rectangular buttons from the old UI.
            Style::default().fg(self.theme.dim)
        };
        frame.render_widget(
            Paragraph::new(label)
                .alignment(Alignment::Center)
                .style(style),
            area,
        );
        self.hit(area, action);
    }
    fn mouse(&mut self, kind: MouseEventKind, x: u16, y: u16) -> Result<()> {
        if self.boss_mode || self.undersized {
            return Ok(());
        }
        match kind {
            MouseEventKind::Down(event::MouseButton::Left) => {
                if self.popup.is_some() && !self.popup_area.contains(Position::new(x, y)) {
                    self.close_transfer();
                    return Ok(());
                }
                if self.popup.is_none()
                    && self.timeline.contains(Position::new(x, y))
                    && ["playing", "paused"].contains(&self.state.phase.as_str())
                {
                    self.editing = false;
                    if let Some(track) = &self.state.track {
                        let duration = self.state.duration.max(track.duration);
                        self.seek = Some((
                            track.id.clone(),
                            duration,
                            seek_position(self.timeline, x, duration),
                        ));
                    }
                } else if let Some(hit) = self
                    .hits
                    .iter()
                    .rev()
                    .find(|h| h.rect.contains(Position::new(x, y)))
                    .cloned()
                {
                    self.act(hit.action)?;
                }
            }
            MouseEventKind::Drag(event::MouseButton::Left) => {
                if let Some((_, duration, value)) = &mut self.seek {
                    *value = seek_position(self.timeline, x, *duration);
                }
            }
            MouseEventKind::Up(event::MouseButton::Left) => {
                if let Some((id, _, value)) = self.seek.take() {
                    self.send(json!({"op":"seek_to","track_id":id,"position":value}));
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                if self.popup.is_none() {
                    let point = Position::new(x, y);
                    if self.nav_area.contains(point) {
                        self.nav_focus = true;
                        self.editing = false;
                    } else if self.list_area.contains(point) {
                        self.nav_focus = false;
                        self.editing = false;
                    } else {
                        return Ok(());
                    }
                }
                let code = if kind == MouseEventKind::ScrollUp {
                    KeyCode::Up
                } else {
                    KeyCode::Down
                };
                self.key(KeyEvent::new(code, KeyModifiers::NONE))?;
            }
            _ => {}
        }
        Ok(())
    }
    fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        self.spectrum_visible = false;
        self.hits.clear();
        self.nav_area = Rect::default();
        self.list_area = Rect::default();
        self.popup_area = Rect::default();
        self.undersized = area.width < 30 || area.height < 16;
        if self.undersized {
            self.seek = None;
            self.last_click = None;
        }
        self.sidebar_visible =
            !self.full_lyrics && area.width.saturating_sub(4) >= 70 && area.height >= 16;
        if !self.sidebar_visible && !self.undersized {
            self.nav_focus = false;
        }
        self.timeline = Rect::default();
        if self.boss_mode {
            self.draw_camouflage(frame, area);
            return;
        }
        frame.render_widget(
            Block::default().style(Style::default().bg(self.theme.bg).fg(self.theme.fg)),
            area,
        );
        if self.undersized {
            frame.render_widget(
                Paragraph::new("请将终端调整为至少 30 列 × 16 行\nCtrl+Q 退出 · F12 老板键")
                    .wrap(Wrap { trim: true })
                    .style(Style::default().fg(self.theme.accent)),
                area,
            );
            return;
        }
        let inner = area.inner(Margin::new(2, 1));
        let rows = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(4),
            Constraint::Length(if self.visualizer && inner.height >= 20 {
                5
            } else {
                0
            }),
            Constraint::Length(1),
            Constraint::Length(3),
        ])
        .split(inner);
        let header = rows[0];
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("wocli", Style::default().fg(self.theme.accent).bold()),
                Span::styled(" / music", Style::default().fg(self.theme.dim)),
            ])),
            header,
        );
        let mut right = header.right();
        let compact = header.width < 60;
        let action_y = header.y + u16::from(compact);
        let lyrics_label = if self.full_lyrics {
            if compact {
                "收起"
            } else {
                "关闭歌词"
            }
        } else {
            "歌词"
        };
        // Fixed hit widths keep the right-edge rhythm stable when labels toggle
        // between states (e.g. 歌词 ↔ 关闭歌词); Paragraph centers by cell width.
        for (label, width, action) in [
            ("?", 3, Action::Help),
            (
                if compact { "下载" } else { "下载任务" },
                if compact { 4 } else { 8 },
                Action::Jobs,
            ),
            (lyrics_label, if compact { 4 } else { 8 }, Action::Lyrics),
            ("搜索 /", 6, Action::Search),
        ] {
            right = right.saturating_sub(width);
            self.button(
                frame,
                Rect::new(right, action_y, width, 1),
                label,
                action,
                false,
            );
            right = right.saturating_sub(1);
        }
        if header.width >= 95 {
            let width = 8;
            right = right.saturating_sub(width);
            let quality = if self.state.default_quality.is_empty() {
                "音质"
            } else {
                &self.state.default_quality
            };
            self.button(
                frame,
                Rect::new(right, header.y, width, 1),
                &format!("{quality} ▾"),
                Action::Quality(false),
                false,
            );
            right = right.saturating_sub(1);
        }
        if header.width >= 110 {
            right = right.saturating_sub(8);
            self.button(
                frame,
                Rect::new(right, header.y, 8, 1),
                if self.visualizer {
                    "● 频谱 V"
                } else {
                    "○ 频谱 V"
                },
                Action::Visualizer,
                false,
            );
            right = right.saturating_sub(1);
        }
        if header.width >= 125 {
            right = right.saturating_sub(8);
            self.button(
                frame,
                Rect::new(right, header.y, 8, 1),
                "主题 T",
                Action::ThemeMenu,
                false,
            );
        }
        let body = rows[1];
        if self.full_lyrics {
            self.draw_lyrics(frame, body, true);
        } else {
            let sidebar = if body.width >= 70 { 19 } else { 0 };
            let cols =
                Layout::horizontal([Constraint::Length(sidebar), Constraint::Min(10)]).split(body);
            if sidebar > 0 {
                self.draw_nav(frame, cols[0]);
            }
            let music = cols[1].inner(Margin::new(u16::from(sidebar > 0), 0));
            if body.width >= 110 && self.state.track.is_some() {
                let cols =
                    Layout::horizontal([Constraint::Percentage(63), Constraint::Percentage(37)])
                        .split(music);
                self.draw_list(frame, cols[0].inner(Margin::new(0, 0)));
                self.draw_lyrics(frame, cols[1].inner(Margin::new(1, 0)), false);
            } else {
                self.draw_list(frame, music);
            }
        }
        if rows[2].height > 0 {
            self.draw_spectrum(frame, rows[2]);
        }
        if rows[3].height > 0 {
            frame.render_widget(
                Paragraph::new("─".repeat(rows[3].width as usize))
                    .style(Style::default().fg(self.theme.border)),
                rows[3],
            );
        }
        self.draw_transport(frame, rows[4]);
        if let Some(popup) = self.popup.clone() {
            self.hits.clear();
            self.draw_popup(frame, popup);
        }
        if let Some((value, at)) = &self.toast {
            if at.elapsed() < Duration::from_secs(5) {
                let area = if self.popup.is_some() {
                    Rect::new(
                        area.x + 1,
                        area.bottom().saturating_sub(1),
                        area.width.saturating_sub(2),
                        1,
                    )
                } else {
                    rows[3]
                };
                frame.render_widget(
                    Paragraph::new(value.as_str())
                        .style(Style::default().fg(self.theme.accent).bg(self.theme.bg)),
                    area,
                );
            }
        }
    }
    fn draw_camouflage(&mut self, frame: &mut Frame, area: Rect) {
        let bg = Color::Rgb(18, 21, 28);
        crate::tui_camouflage::draw(
            frame,
            area,
            self.boss_entered.elapsed().as_millis() % 1000 < 500,
        );
        if self.toast.as_ref().is_some_and(|(text, at)| {
            text.starts_with("老板模式切换失败") && at.elapsed() < Duration::from_secs(5)
        }) && area.height > 0
        {
            frame.render_widget(
                Paragraph::new("状态切换失败，请再次按 Esc 或 F12 重试")
                    .style(Style::default().fg(Color::Red).bg(bg)),
                Rect::new(area.x, area.bottom() - 1, area.width, 1),
            );
        }
    }
    fn draw_nav(&mut self, frame: &mut Frame, area: Rect) {
        frame.render_widget(
            Paragraph::new("音乐库").style(Style::default().fg(self.theme.dim)),
            Rect::new(area.x, area.y, area.width, 1),
        );
        self.button(
            frame,
            Rect::new(area.right() - 3, area.y, 3, 1),
            " + ",
            Action::NewFolder(None),
            false,
        );
        let list = Rect::new(
            area.x,
            area.y + 2,
            area.width.saturating_sub(1),
            area.height.saturating_sub(2),
        );
        let nav = self.navigation_entries();
        self.nav_area = list;
        let row_width = list.width as usize;
        let items: Vec<ListItem> = nav
            .iter()
            .map(|(icon, label, count, view)| {
                let active = *view == self.view;
                let count = count.map(|n| n.to_string()).unwrap_or_default();
                let prefix = format!("{icon} ");
                let available = row_width
                    .saturating_sub(prefix.width())
                    .saturating_sub(count.width())
                    .saturating_sub(usize::from(!count.is_empty()));
                let name = ellipsize_display(label, available);
                let used = prefix.width() + name.width() + count.width();
                let gap = " ".repeat(row_width.saturating_sub(used));
                ListItem::new(format!("{prefix}{name}{gap}{count}")).style(
                    Style::default()
                        .fg(if active {
                            self.theme.accent
                        } else {
                            self.theme.dim
                        })
                        .bg(if active {
                            self.theme.selected
                        } else {
                            self.theme.bg
                        }),
                )
            })
            .collect();
        let mut state = self.nav.clone();
        if !self.nav_focus {
            state.select(nav.iter().position(|(_, _, _, view)| *view == self.view));
        }
        frame.render_stateful_widget(
            List::new(items).highlight_style(
                Style::default()
                    .fg(if self.nav_focus {
                        self.theme.fg
                    } else {
                        self.theme.accent
                    })
                    .bg(self.theme.selected),
            ),
            list,
            &mut state,
        );
        let offset = state.offset();
        self.nav = state;
        for (i, (_, _, _, view)) in nav
            .iter()
            .enumerate()
            .skip(offset)
            .take(list.height as usize)
        {
            self.hit(
                Rect::new(list.x, list.y + (i - offset) as u16, list.width, 1),
                Action::View(view.clone()),
            );
        }
    }
    fn draw_list(&mut self, frame: &mut Frame, area: Rect) {
        let compact = area.height < 12;
        let title = match &self.view {
            View::Likes => "我喜欢",
            View::Queue => "播放队列",
            View::History => "最近播放",
            View::Daily => "每日推荐",
            View::Folder(n) => n,
            View::Search => "搜索",
        }
        .to_string();
        let mut top = area.y;
        if self.view == View::Search {
            let entry = Rect::new(area.x, top, area.width.saturating_sub(8), 1);
            frame.render_widget(
                input_paragraph(format!("/ {}", self.query), self.editing, entry.width).style(
                    Style::default()
                        .fg(if self.editing {
                            self.theme.accent
                        } else {
                            self.theme.fg
                        })
                        .bg(self.theme.panel),
                ),
                entry,
            );
            self.hit(entry, Action::Search);
            self.button(
                frame,
                Rect::new(area.right().saturating_sub(7), top, 7, 1),
                "搜索",
                Action::SearchGo,
                true,
            );
            top += if compact { 1 } else { 2 };
        }
        let count = if self.view == View::Search {
            self.total
        } else {
            self.rows.len()
        };
        frame.render_widget(
            Paragraph::new(format!(
                "{title}  {count}{}",
                if self.pending_entries > 0 {
                    format!(" · {} 条待匹配（⋯ 查看）", self.pending_entries)
                } else if self.view == View::Daily {
                    if self.daily_pending {
                        " · 在线刷新中…".into()
                    } else if let Some(daily) = &self.daily_view {
                        format!(
                            " · {}{}",
                            if daily.offline {
                                "本地候选"
                            } else {
                                "在线搜索"
                            },
                            if daily.warnings.is_empty() {
                                ""
                            } else {
                                " · 部分搜索失败，按 r 重试"
                            }
                        )
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                }
            ))
            .style(Style::default().fg(self.theme.accent).bold()),
            Rect::new(area.x, top, area.width, 1),
        );
        if self.view == View::Daily {
            top += 1;
            let hint = self
                .daily_view
                .as_ref()
                .and_then(|daily| {
                    let id = &self.rows.get(self.selected)?.id;
                    daily
                        .items
                        .iter()
                        .find(|item| &item.track.id == id)
                        .map(|item| item.reason.clone())
                })
                .unwrap_or_else(|| "收藏歌曲或导入歌单后，按 r 在线刷新".into());
            if top < area.bottom() {
                frame.render_widget(
                    Paragraph::new(hint).style(Style::default().fg(self.theme.dim)),
                    Rect::new(area.x, top, area.width, 1),
                );
            }
            top += 1;
        } else {
            top += if compact { 1 } else { 2 };
        }
        let mut x = area.x;
        if !self.rows.is_empty() {
            self.button(
                frame,
                Rect::new(x, top, 10.min(area.width), 1),
                "▶ 播放全部",
                Action::Play(0),
                true,
            );
            x += 11;
        }
        if self.view == View::Daily && x + 8 <= area.right() {
            self.button(
                frame,
                Rect::new(x, top, 8, 1),
                if self.daily_pending {
                    "刷新中"
                } else {
                    "刷新 r"
                },
                Action::DailyRefresh,
                false,
            );
            x += 9;
        }
        if let Some(track) = self.rows.get(self.selected).cloned() {
            if x + 9 <= area.right() {
                self.button(
                    frame,
                    Rect::new(x, top, 9, 1),
                    "收藏到…",
                    Action::Collect(track.clone()),
                    false,
                );
                x += 10;
            }
            if x + 6 <= area.right() {
                self.button(
                    frame,
                    Rect::new(x, top, 6, 1),
                    "操作",
                    Action::Song(track),
                    false,
                );
                x += 7;
            }
        }
        if self.view == View::Daily && !self.rows.is_empty() && x + 10 <= area.right() {
            self.button(
                frame,
                Rect::new(x, top, 10, 1),
                "加入队列",
                Action::DailyAdd,
                false,
            );
            x += 11;
        }
        if let View::Folder(name) = &self.view {
            if x + 3 <= area.right() {
                self.button(
                    frame,
                    Rect::new(x, top, 3, 1),
                    " ⋯ ",
                    Action::FolderMenu(name.clone()),
                    false,
                );
            }
        }
        if self.view == View::Daily && x + 10 <= area.right() {
            self.button(
                frame,
                Rect::new(x, top, 10, 1),
                "已排除 u",
                Action::DailyExcluded,
                false,
            );
        }
        top += if compact { 1 } else { 2 };
        let tablearea = Rect::new(
            area.x,
            top,
            area.width,
            area.bottom().saturating_sub(
                top + u16::from(self.view == View::Search) * if compact { 1 } else { 2 },
            ),
        );
        self.list_area = tablearea;
        if self.rows.is_empty() {
            let hint = match &self.view {
                View::Daily if self.daily_pending => "正在搜索，原有推荐会保留在这里。",
                View::Daily => "还没有推荐。先收藏喜欢的歌曲或导入歌单，再按 r 刷新。",
                View::Likes => "按 / 搜索，按 f 标为喜欢。",
                View::Queue => "队列为空。按 / 搜索，按 Enter 播放。",
                View::History => "播放过的歌曲会出现在这里。按 / 搜索。",
                View::Folder(_) => "歌单为空。按 / 搜索，按 c 收藏到歌单。",
                View::Search if self.searching || !self.search_error.is_empty() => "",
                View::Search
                    if self.search_query.is_empty() || self.query.trim() != self.search_query =>
                {
                    "输入歌名或歌手，按 Enter 搜索。"
                }
                View::Search => "没找到歌曲。按 / 换个关键词。",
            };
            frame.render_widget(
                Paragraph::new(hint)
                    .style(Style::default().fg(self.theme.dim))
                    .wrap(Wrap { trim: true }),
                tablearea,
            );
        }
        // On small terminals, preserving the song title is more useful than
        // squeezing both title and artist into a few cells each. The selected
        // song's full metadata remains available in the song menu.
        let show_artist = tablearea.width >= 40;
        let current = self.state.track.as_ref().map(|t| t.id.as_str());
        let visible = usize::from(tablearea.height.saturating_sub(1)).max(1);
        let offset = self
            .table
            .offset()
            .min(self.selected)
            .min(self.rows.len().saturating_sub(visible))
            .max((self.selected + 1).saturating_sub(visible));
        *self.table.offset_mut() = offset;
        let data: Vec<Row> = self
            .rows
            .iter()
            .enumerate()
            .skip(offset)
            .take(visible)
            .map(|(i, t)| {
                let playing = if self.view == View::Queue {
                    current.is_some() && i == self.state.index
                } else {
                    Some(t.id.as_str()) == current
                };
                let marker = if playing {
                    format!("{:>3}", "▶")
                } else {
                    format!(
                        "{:>3}",
                        i + 1
                            + (if self.view == View::Search {
                                (self.page - 1) * 20
                            } else {
                                0
                            })
                    )
                };
                let mut cells = vec![
                    marker,
                    format!(
                        "{}{}",
                        if self.liked.contains(&t.id) {
                            "♥ "
                        } else {
                            "  "
                        },
                        t.title
                    ),
                ];
                if show_artist {
                    cells.push(t.artist.clone());
                }
                cells.push(clock(t.duration));
                Row::new(cells).style(Style::default().fg(if playing {
                    self.theme.accent
                } else {
                    self.theme.fg
                }))
            })
            .collect();
        let widths = if show_artist {
            vec![
                Constraint::Length(3),
                Constraint::Percentage(62),
                Constraint::Percentage(38),
                Constraint::Length(5),
            ]
        } else {
            vec![
                Constraint::Length(3),
                Constraint::Min(1),
                Constraint::Length(5),
            ]
        };
        let headings = if show_artist {
            vec!["", "歌曲", "歌手", "时长"]
        } else {
            vec!["", "歌曲", "时长"]
        };
        let table = Table::new(data, widths)
            .column_spacing(1)
            .header(
                Row::new(headings).style(Style::default().fg(self.theme.dim).bg(self.theme.panel)),
            )
            .row_highlight_style(
                Style::default()
                    .bg(self.theme.selected)
                    .fg(self.theme.accent)
                    .bold(),
            );
        if !self.rows.is_empty() {
            let mut page = TableState::default();
            page.select((!self.rows.is_empty()).then_some(self.selected - offset));
            frame.render_stateful_widget(table, tablearea, &mut page);
        }
        let offset = self.table.offset();
        for i in offset
            ..self
                .rows
                .len()
                .min(offset + tablearea.height.saturating_sub(1) as usize)
        {
            self.hit(
                Rect::new(
                    tablearea.x,
                    tablearea.y + 1 + (i - offset) as u16,
                    tablearea.width,
                    1,
                ),
                Action::Select(i),
            );
        }
        if self.view == View::Search {
            let y = area.bottom().saturating_sub(1);
            if !self.search_error.is_empty() {
                frame.render_widget(
                    Paragraph::new(self.search_error.clone())
                        .style(Style::default().fg(self.theme.bad)),
                    Rect::new(area.x, y, area.width, 1),
                );
            } else if self.searching {
                frame.render_widget(
                    Paragraph::new("搜索中…").style(Style::default().fg(self.theme.dim)),
                    Rect::new(area.x, y, area.width, 1),
                );
            } else if self.total > 20 {
                if self.page > 1 {
                    self.button(
                        frame,
                        Rect::new(area.x, y, 6, 1),
                        "←",
                        Action::Page(-1),
                        false,
                    );
                }
                frame.render_widget(
                    Paragraph::new(format!(
                        "{} / {}",
                        self.page,
                        self.total.div_ceil(20).max(1)
                    ))
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(self.theme.dim)),
                    Rect::new(area.x + 7, y, 12, 1),
                );
                if area.width >= 26 && self.page < self.total.div_ceil(20) {
                    self.button(
                        frame,
                        Rect::new(area.x + 20, y, 6, 1),
                        "→",
                        Action::Page(1),
                        false,
                    );
                }
            }
        }
    }
    fn draw_lyrics(&mut self, frame: &mut Frame, area: Rect, full: bool) {
        frame.render_widget(
            Block::default().style(Style::default().bg(if full {
                self.theme.bg
            } else {
                self.theme.panel
            })),
            area,
        );
        let inner = area.inner(Margin::new(2, 1));
        if inner.height < 5 {
            return;
        }
        frame.render_widget(
            Paragraph::new("歌词").style(Style::default().fg(self.theme.dim)),
            Rect::new(inner.x, inner.y, inner.width, 1),
        );
        if full {
            self.button(
                frame,
                Rect::new(inner.right().saturating_sub(6), inner.y, 6, 1),
                "关闭",
                Action::Lyrics,
                true,
            );
        } else {
            self.button(
                frame,
                Rect::new(inner.right().saturating_sub(10), inner.y, 10, 1),
                "全屏歌词",
                Action::Lyrics,
                false,
            );
        }
        if let Some(track) = self.state.track.clone() {
            frame.render_widget(
                Paragraph::new(track.title.clone())
                    .style(Style::default().fg(self.theme.fg).bold()),
                Rect::new(inner.x, inner.y + 2, inner.width, 1),
            );
            if inner.height >= 8 {
                frame.render_widget(
                    Paragraph::new(track.artist.clone()).style(Style::default().fg(self.theme.dim)),
                    Rect::new(inner.x, inner.y + 3, inner.width, 1),
                );
            }
            let content = Rect::new(
                inner.x,
                inner.y + if inner.height < 8 { 3 } else { 5 },
                inner.width,
                if inner.height < 8 {
                    inner.height - 4
                } else {
                    inner.height - 7
                },
            );
            if self.state.phase == "error" {
                frame.render_widget(
                    Paragraph::new(self.state.error.clone())
                        .wrap(Wrap { trim: true })
                        .style(Style::default().fg(self.theme.bad)),
                    Rect::new(content.x, content.y, content.width, 3.min(content.height)),
                );
                if content.height >= 5 {
                    self.button(
                        frame,
                        Rect::new(content.x, content.y + 4, 6, 1),
                        "重试",
                        Action::Control(json!({"op":"retry"})),
                        true,
                    );
                    self.button(
                        frame,
                        Rect::new(
                            content.x + 7,
                            content.y + 4,
                            10.min(content.width.saturating_sub(7)),
                            1,
                        ),
                        "切换音质",
                        Action::Quality(true),
                        false,
                    );
                }
            } else {
                self.sync_lyrics();
                if self.lyrics_parsed.is_empty() {
                    let label = match self.state.lyrics_status.as_str() {
                        "loading" => "歌词加载中…",
                        "unavailable" | "error" => {
                            if self.state.lyrics_error.is_empty() {
                                "未取得歌词"
                            } else {
                                &self.state.lyrics_error
                            }
                        }
                        _ => "",
                    };
                    frame.render_widget(
                        Paragraph::new(label)
                            .wrap(Wrap { trim: true })
                            .style(Style::default().fg(self.theme.dim)),
                        Rect::new(content.x, content.y, content.width, 3.min(content.height)),
                    );
                    if self.state.lyrics_status != "loading" && content.height >= 5 {
                        self.button(
                            frame,
                            Rect::new(content.x, content.y + 4, 10.min(content.width), 1),
                            "重试歌词",
                            Action::Control(json!({"op":"lyrics_retry"})),
                            false,
                        );
                    }
                } else {
                    let position = self
                        .seek
                        .as_ref()
                        .map(|v| v.2)
                        .unwrap_or(self.state.position)
                        + self.state.lyric_offset as f64 / 1000.;
                    let lines = &self.lyrics_parsed;
                    let index = lyrics::current(lines, position, 0);
                    let budget = content.height as usize;
                    if budget > 0 && !lines.is_empty() {
                        let current = index.unwrap_or(0).min(lines.len() - 1);
                        let current_rows = wrap_display(&lines[current].text, content.width);
                        let current_height = current_rows.len().min(budget);
                        let target_above = budget.saturating_sub(current_height) / 2;
                        let mut above = 0usize;
                        let mut start = current;
                        while start > 0 {
                            let rows = wrap_display(&lines[start - 1].text, content.width).len();
                            let cost = rows + 1;
                            if above + cost > target_above {
                                break;
                            }
                            above += cost;
                            start -= 1;
                        }
                        let pad = target_above
                            .saturating_sub(above)
                            .min(budget.saturating_sub(current_height));
                        let mut y = content.y.saturating_add(pad as u16);
                        let mut remaining = budget.saturating_sub(pad);
                        for (i, line) in lines.iter().enumerate().skip(start) {
                            if remaining == 0 {
                                break;
                            }
                            let current_line = Some(i) == index;
                            let style = Style::default()
                                .fg(if current_line {
                                    self.theme.accent
                                } else {
                                    self.theme.dim
                                })
                                .add_modifier(if current_line {
                                    Modifier::BOLD
                                } else {
                                    Modifier::empty()
                                });
                            let wrapped = wrap_display(&line.text, content.width);
                            for row in wrapped.iter().take(remaining) {
                                frame.render_widget(
                                    Paragraph::new(row.as_str())
                                        .alignment(Alignment::Center)
                                        .style(style),
                                    Rect::new(content.x, y, content.width, 1),
                                );
                                y = y.saturating_add(1);
                                remaining -= 1;
                            }
                            // Keep the established breathing room between
                            // logical lyric lines, including wrapped ones.
                            if remaining > 0 && i + 1 < lines.len() {
                                y = y.saturating_add(1);
                                remaining -= 1;
                            }
                        }
                    }
                }
            }
            let y = inner.bottom().saturating_sub(1);
            self.button(
                frame,
                Rect::new(inner.x, y, 9.min(inner.width), 1),
                "收藏到…",
                Action::Collect(track.clone()),
                false,
            );
            if inner.width >= 17 {
                self.button(
                    frame,
                    Rect::new(inner.x + 10, y, 7, 1),
                    "操作",
                    Action::Song(track),
                    false,
                );
            }
            if inner.width >= 28 {
                self.button(
                    frame,
                    Rect::new(inner.x + 18, y, 10, 1),
                    "刷新歌词",
                    Action::Control(json!({"op":"lyrics_retry"})),
                    false,
                );
            }
        }
    }
    fn draw_spectrum(&mut self, frame: &mut Frame, area: Rect) {
        if area.height < 3 || area.width < 24 {
            self.spectrum_visible = false;
            return;
        }
        self.spectrum_visible = true;
        let dt = self.visual_updated.elapsed().as_secs_f32().clamp(0., 0.15);
        self.visual_updated = Instant::now();
        let active = self.state.phase == "playing" && !self.state.buffering && !self.boss_mode;
        for i in 0..8 {
            let target = if active {
                self.state.spectrum[i].clamp(0., 1.)
            } else {
                0.
            };
            self.visual_bars[i] = target.max(self.visual_bars[i] - dt * 1.8);
            if self.visual_bars[i] >= self.visual_peaks[i] {
                self.visual_peaks[i] = self.visual_bars[i];
                self.visual_velocity[i] = 0.;
            } else {
                self.visual_velocity[i] += dt * 2.4;
                self.visual_peaks[i] =
                    (self.visual_peaks[i] - self.visual_velocity[i] * dt).max(self.visual_bars[i]);
            }
        }
        // A slim, interpolated sparkline replaces the wall of solid blocks.
        let y = area.y + 1;
        let graph = Rect::new(area.x + 6, y, area.width.saturating_sub(16), 1);
        if graph.width > 0 {
            const GLYPHS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
            let cols = graph.width as usize;
            let mut spark = String::with_capacity(cols * 3);
            for col in 0..cols {
                let pos = if cols > 1 {
                    col as f32 / (cols - 1) as f32 * 7.
                } else {
                    0.
                };
                let low = (pos.floor() as usize).min(7);
                let high = (low + 1).min(7);
                let value = self.visual_bars[low] * (1. - pos.fract())
                    + self.visual_bars[high] * pos.fract();
                let index = ((value.clamp(0., 1.).sqrt() * 7.).round() as usize).min(7);
                spark.push(GLYPHS[index]);
            }
            let color = if self.visual_bars.iter().any(|v| *v > 0.01) {
                self.theme.accent
            } else {
                self.theme.border
            };
            frame.render_widget(
                Paragraph::new(spark).style(Style::default().fg(color)),
                graph,
            );
        }
        frame.render_widget(
            Paragraph::new("低频").style(Style::default().fg(self.theme.dim)),
            Rect::new(area.x, y, 4.min(area.width), 1),
        );
        frame.render_widget(
            Paragraph::new("V 收起")
                .alignment(Alignment::Right)
                .style(Style::default().fg(self.theme.dim)),
            Rect::new(area.right().saturating_sub(8), y, 8.min(area.width), 1),
        );
    }
    fn draw_transport(&mut self, frame: &mut Frame, area: Rect) {
        // One cohesive now-playing dock instead of isolated rectangles.
        frame.render_widget(
            Block::default().style(Style::default().bg(self.theme.panel).fg(self.theme.fg)),
            area,
        );
        let (status, status_color) = match self.state.phase.as_str() {
            "error" => ("播放失败 · Ctrl+R 重试", self.theme.bad),
            "playing" if self.state.buffering => ("音频缓冲中", self.theme.accent),
            "loading" => ("正在加载", self.theme.accent),
            "paused" => ("已暂停", self.theme.dim),
            "playing" => ("正在播放", self.theme.accent),
            _ => ("未播放", self.theme.dim),
        };
        let status_width = (status.width() as u16 + 2).min(area.width.saturating_sub(12));
        // Leave a clear breathing gutter before the right-aligned status.
        let title_width = area.width.saturating_sub(status_width + 3);
        let title_rect = Rect::new(area.x, area.y, title_width, 1);
        let title_line = if let Some(track) = &self.state.track {
            Line::from(vec![
                Span::styled(
                    track.title.clone(),
                    Style::default().fg(self.theme.fg).bold(),
                ),
                Span::styled("  ·  ", Style::default().fg(self.theme.border)),
                Span::styled(track.artist.clone(), Style::default().fg(self.theme.dim)),
            ])
        } else {
            Line::from(Span::styled(
                "选择一首歌开始播放",
                Style::default().fg(self.theme.dim),
            ))
        };
        frame.render_widget(Paragraph::new(title_line), title_rect);
        if self.state.track.is_some() {
            self.hit(title_rect, Action::Lyrics);
        }
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("● ", Style::default().fg(status_color)),
                Span::styled(status, Style::default().fg(status_color)),
            ]))
            .alignment(Alignment::Right),
            Rect::new(
                area.right().saturating_sub(status_width),
                area.y,
                status_width,
                1,
            ),
        );

        let y = area.y + 1;
        let mut x = area.x;
        for (label, width, action, primary) in [
            (
                "⏮".to_string(),
                3,
                Action::Control(json!({"op":"prev"})),
                false,
            ),
            (
                (match self.state.phase.as_str() {
                    "playing" => "暂停",
                    "loading" => "取消",
                    "error" => "重试",
                    _ => "播放",
                })
                .into(),
                6,
                Action::Toggle,
                true,
            ),
            ("⏭".into(), 3, Action::Control(json!({"op":"next"})), false),
            (
                if self.full_lyrics { "关闭" } else { "歌词" }.into(),
                6,
                Action::Lyrics,
                false,
            ),
            (
                if self.state.liked { "♥" } else { "♡" }.into(),
                3,
                Action::Control(json!({"op":"like"})),
                false,
            ),
        ] {
            if x + width <= area.right() {
                self.button(frame, Rect::new(x, y, width, 1), &label, action, primary);
                x += width + 1;
            }
        }
        // Secondary controls sit right-aligned on wide terminals, leaving
        // breathing room around the playback pill.
        let cluster = 14 + 1 + 11;
        let mut secondary_x = if area.width >= 56 {
            area.right().saturating_sub(cluster)
        } else {
            x
        };
        let mode = format!("{} ▾", mode_label(&self.state.mode));
        if secondary_x + 14 <= area.right() && (area.width < 56 || secondary_x >= x) {
            self.button(
                frame,
                Rect::new(secondary_x, y, 14, 1),
                &mode,
                Action::Mode,
                false,
            );
            secondary_x += 15;
        }
        // Keep the volume controls together: partial groups look broken and
        // can leave a visible minus button without the matching plus button.
        if secondary_x + 11 <= area.right() && (area.width < 56 || secondary_x >= x) {
            self.button(
                frame,
                Rect::new(secondary_x, y, 3, 1),
                "−",
                Action::Volume(-5),
                false,
            );
            frame.render_widget(
                Paragraph::new(format!("{}%", self.state.volume))
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(self.theme.fg)),
                Rect::new(secondary_x + 3, y, 5, 1),
            );
            self.button(
                frame,
                Rect::new(secondary_x + 8, y, 3, 1),
                "+",
                Action::Volume(5),
                false,
            );
        }

        let position = self
            .seek
            .as_ref()
            .map(|v| v.2)
            .unwrap_or(self.state.position);
        let duration = self
            .state
            .duration
            .max(self.state.track.as_ref().map(|t| t.duration).unwrap_or(0.));
        let y = area.y + 2;
        frame.render_widget(
            Paragraph::new(clock(position)).style(Style::default().fg(self.theme.accent).bold()),
            Rect::new(area.x, y, 5, 1),
        );
        let suffix = if self.state.phase == "loading" {
            if let Some(percent) = progress_percent(self.state.received, self.state.total) {
                format!("缓冲 {percent}%")
            } else {
                "解析中".into()
            }
        } else if self.state.buffering {
            "音频缓冲中".into()
        } else if self.state.phase == "error" {
            match self.state.error_code.as_str() {
                "incomplete_audio" => "仅试听",
                "source_unavailable" => "无音源",
                _ => "播放失败",
            }
            .into()
        } else {
            self.state.quality.clone()
        };
        let tail = if area.width >= 60 {
            let source = if area.width >= 90 && !self.state.source.is_empty() {
                format!(" · {}", self.state.source)
            } else {
                String::new()
            };
            format!("{}  {suffix}{source}", clock(duration))
        } else {
            clock(duration)
        };
        let width = tail.width() as u16;
        frame.render_widget(
            Paragraph::new(tail).style(Style::default().fg(if self.state.phase == "error" {
                self.theme.bad
            } else {
                self.theme.dim
            })),
            Rect::new(
                area.right().saturating_sub(width),
                y,
                width.min(area.width),
                1,
            ),
        );
        self.timeline = Rect::new(area.x + 7, y, area.width.saturating_sub(width + 9), 1);
        let cells = self.timeline.width as usize;
        if cells > 0 {
            let ratio = if duration > 0. {
                (position / duration).clamp(0., 1.)
            } else {
                0.
            };
            let head = ((ratio * cells as f64).floor() as usize).min(cells);
            let line = if head >= cells {
                Line::from(Span::styled(
                    "━".repeat(cells),
                    Style::default().fg(self.theme.accent),
                ))
            } else {
                let dot_color = if self.state.track.is_some() {
                    self.theme.accent
                } else {
                    self.theme.border
                };
                Line::from(vec![
                    Span::styled("━".repeat(head), Style::default().fg(self.theme.accent)),
                    Span::styled("●", Style::default().fg(dot_color)),
                    Span::styled(
                        "─".repeat(cells.saturating_sub(head + 1)),
                        Style::default().fg(self.theme.border),
                    ),
                ])
            };
            frame.render_widget(Paragraph::new(line), self.timeline);
        }
        self.hit(self.timeline, Action::Seek);
    }
    fn draw_popup(&mut self, frame: &mut Frame, popup: Popup) {
        let (title, height) = match &popup {
            Popup::Menu(m) => (m.title.as_str(), m.items.len() as u16 + 6),
            Popup::Input { title, .. } => (title.as_str(), 7),
            Popup::Download { .. } => ("下载歌曲", 15),
            Popup::Jobs(_) => ("下载任务", 18),
            Popup::Help(_) => ("快捷键", 24),
            Popup::Transfer(dialog) => (
                if dialog.export.is_some() {
                    "导出歌单"
                } else {
                    "导入歌单"
                },
                20,
            ),
        };
        let outer = frame.area();
        let width = outer.width.saturating_sub(4).min(66);
        let height = height.min(outer.height.saturating_sub(2));
        let rect = Rect::new(
            outer.x + (outer.width - width) / 2,
            outer.y + (outer.height - height) / 2,
            width,
            height,
        );
        self.popup_area = rect;
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Block::default()
                .title(Line::from(Span::styled(
                    format!("  {title}  "),
                    Style::default().fg(self.theme.accent).bold(),
                )))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(self.theme.border))
                .style(Style::default().bg(self.theme.panel).fg(self.theme.fg)),
            rect,
        );
        let body = rect.inner(Margin::new(2, 1));
        self.button(
            frame,
            Rect::new(rect.right().saturating_sub(4), rect.y, 3, 1),
            " × ",
            Action::Close,
            false,
        );
        match popup {
            Popup::Transfer(dialog) => self.draw_transfer(frame, body, dialog),
            Popup::Menu(menu) => {
                frame.render_widget(
                    Paragraph::new(menu.caption).style(Style::default().fg(self.theme.dim)),
                    Rect::new(body.x, body.y, body.width, 1),
                );
                let list = Rect::new(
                    body.x,
                    body.y + 2,
                    body.width,
                    body.height.saturating_sub(2),
                );
                let items: Vec<ListItem> = menu
                    .items
                    .iter()
                    .map(|(label, _)| ListItem::new(format!(" {label}")))
                    .collect();
                let mut state = ListState::default().with_selected(Some(menu.selected));
                frame.render_stateful_widget(
                    List::new(items).highlight_style(
                        Style::default()
                            .fg(self.theme.accent)
                            .bg(self.theme.selected),
                    ),
                    list,
                    &mut state,
                );
                for (i, (_, action)) in menu
                    .items
                    .iter()
                    .enumerate()
                    .skip(state.offset())
                    .take(list.height as usize)
                {
                    self.hit(
                        Rect::new(list.x, list.y + (i - state.offset()) as u16, list.width, 1),
                        action.clone(),
                    );
                }
            }
            Popup::Input { value, .. } => {
                frame.render_widget(
                    input_paragraph(value, true, body.width)
                        .style(Style::default().fg(self.theme.accent).bg(self.theme.bg)),
                    Rect::new(body.x, body.y + 1, body.width, 1),
                );
                // Mouse and keyboard use the same validation path.
                self.button(
                    frame,
                    Rect::new(body.x, body.bottom().saturating_sub(1), 8, 1),
                    "保存 ↵",
                    Action::Close,
                    true,
                );
                if let Some(hit) = self.hits.last_mut() {
                    hit.action = Action::SubmitInput;
                }
            }
            Popup::Download {
                track,
                directory,
                quality,
                lyrics,
                focus,
            } => {
                frame.render_widget(
                    Paragraph::new(format!("{} · {}", track.title, track.artist))
                        .style(Style::default().fg(self.theme.accent)),
                    Rect::new(body.x, body.y, body.width, 1),
                );
                frame.render_widget(
                    Paragraph::new("目录").style(Style::default().fg(self.theme.dim)),
                    Rect::new(body.x, body.y + 2, body.width, 1),
                );
                frame.render_widget(
                    input_paragraph(directory, focus == 0, body.width).style(
                        Style::default().fg(self.theme.fg).bg(if focus == 0 {
                            self.theme.selected
                        } else {
                            self.theme.bg
                        }),
                    ),
                    Rect::new(body.x, body.y + 3, body.width, 1),
                );
                self.hit(
                    Rect::new(body.x, body.y + 3, body.width, 1),
                    Action::DownloadField(0),
                );
                self.button(
                    frame,
                    Rect::new(body.x, body.y + 5, 20.min(body.width), 1),
                    &format!("音质  {} ▾", QUALITIES[quality]),
                    Action::DownloadField(1),
                    focus == 1,
                );
                self.button(
                    frame,
                    Rect::new(body.x, body.y + 7, 20.min(body.width), 1),
                    if lyrics {
                        "[✓] 保存 LRC 歌词"
                    } else {
                        "[ ] 保存 LRC 歌词"
                    },
                    Action::DownloadField(2),
                    focus == 2,
                );
                if !self.download_error.is_empty() {
                    let error = Rect::new(
                        body.x,
                        body.y + 9,
                        body.width,
                        body.bottom().saturating_sub(body.y + 10).min(2),
                    );
                    frame.render_widget(
                        Paragraph::new(self.download_error.clone())
                            .wrap(Wrap { trim: true })
                            .style(Style::default().fg(self.theme.bad)),
                        error,
                    );
                }
                self.button(
                    frame,
                    Rect::new(
                        body.x,
                        body.bottom().saturating_sub(1),
                        12.min(body.width),
                        1,
                    ),
                    if self.download_pending {
                        "提交中…"
                    } else {
                        "开始下载"
                    },
                    Action::DownloadGo,
                    true,
                );
            }
            Popup::Jobs(index) => {
                let jobs = self.state.downloads.clone();
                let index = index.min(jobs.len().saturating_sub(1));
                if jobs.is_empty() {
                    frame.render_widget(Paragraph::new("暂无下载任务\n\n选中歌曲后，点击“新建 d”或按 d 下载。\n本地歌曲无需重复下载。").wrap(Wrap { trim: true }).style(Style::default().fg(self.theme.dim)), Rect::new(body.x, body.y, body.width, body.height.saturating_sub(4)));
                }
                self.button(
                    frame,
                    Rect::new(
                        body.x,
                        body.bottom().saturating_sub(1),
                        8.min(body.width),
                        1,
                    ),
                    "新建 d",
                    Action::DownloadCurrent,
                    true,
                );
                let list = Rect::new(body.x, body.y, body.width, body.height.saturating_sub(4));
                let items: Vec<ListItem> = jobs
                    .iter()
                    .map(|j| {
                        ListItem::new(format!(
                            "{}  {}{}",
                            job_phase(&j.phase),
                            j.track.title,
                            if let Some(percent) = progress_percent(j.received, j.total) {
                                format!("  {percent}%")
                            } else {
                                String::new()
                            }
                        ))
                    })
                    .collect();
                let mut state = ListState::default().with_selected(Some(index));
                if !jobs.is_empty() {
                    frame.render_stateful_widget(
                        List::new(items).highlight_style(
                            Style::default()
                                .fg(self.theme.accent)
                                .bg(self.theme.selected),
                        ),
                        list,
                        &mut state,
                    );
                }
                for i in state.offset()..jobs.len().min(state.offset() + list.height as usize) {
                    self.hit(
                        Rect::new(list.x, list.y + (i - state.offset()) as u16, list.width, 1),
                        Action::JobSelect(i),
                    );
                }
                if let Some(job) = jobs.get(index) {
                    let detail = if !job.error.is_empty() {
                        &job.error
                    } else if !job.warning.is_empty() {
                        &job.warning
                    } else {
                        &job.path
                    };
                    frame.render_widget(
                        Paragraph::new(detail.clone()).style(Style::default().fg(
                            if job.phase == "error" {
                                self.theme.bad
                            } else {
                                self.theme.dim
                            },
                        )),
                        Rect::new(body.x, body.bottom().saturating_sub(3), body.width, 1),
                    );
                    if ["error", "cancelled"].contains(&job.phase.as_str()) {
                        self.button(
                            frame,
                            Rect::new(
                                body.right().saturating_sub(10),
                                body.bottom().saturating_sub(1),
                                10.min(body.width),
                                1,
                            ),
                            "重试 r",
                            Action::Control(json!({"op":"download_retry","id":job.id})),
                            true,
                        );
                    } else if !["done", "cancelling"].contains(&job.phase.as_str()) {
                        self.button(
                            frame,
                            Rect::new(
                                body.right().saturating_sub(10),
                                body.bottom().saturating_sub(1),
                                10.min(body.width),
                                1,
                            ),
                            "取消 c",
                            Action::Control(json!({"op":"download_cancel","id":job.id})),
                            false,
                        );
                    }
                }
            }
            Popup::Help(offset) => {
                let visible = body.height.saturating_sub(1);
                let offset = offset.min(HELP_LINES.len().saturating_sub(visible as usize));
                self.popup = Some(Popup::Help(offset));
                frame.render_widget(
                    Paragraph::new(HELP_LINES.join("\n"))
                        .scroll((offset as u16, 0))
                        .style(Style::default().fg(self.theme.fg)),
                    Rect::new(body.x, body.y, body.width, visible),
                );
                frame.render_widget(
                    Paragraph::new("↑/↓ 滚动 · Esc 关闭")
                        .style(Style::default().fg(self.theme.dim)),
                    Rect::new(body.x, body.bottom().saturating_sub(1), body.width, 1),
                );
            }
        }
    }
}
fn job_phase(phase: &str) -> &str {
    match phase {
        "queued" => "排队",
        "resolving" => "解析",
        "downloading" => "下载",
        "lyrics" => "歌词",
        "done" => "完成",
        "error" => "失败",
        "cancelled" => "取消",
        "cancelling" => "取消中",
        _ => phase,
    }
}
fn seek_position(rect: Rect, x: u16, duration: f64) -> f64 {
    if rect.width <= 1 {
        0.
    } else {
        f64::from(x.saturating_sub(rect.x).min(rect.width - 1)) / f64::from(rect.width - 1)
            * duration
    }
}
fn progress_percent(received: u64, total: u64) -> Option<u8> {
    (u128::from(received) * 100)
        .checked_div(u128::from(total))
        .map(|percent| percent.min(100) as u8)
}
/// Wrap by terminal cell width without cutting multi-byte UTF-8 or grapheme
/// clusters. CJK text has no spaces to wrap on, so every grapheme is a break
/// opportunity when the next one would overflow the content width.
fn wrap_display(value: &str, width: u16) -> Vec<String> {
    let width = usize::from(width.max(1));
    let span = Span::raw(value);
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0usize;
    for grapheme in span.styled_graphemes(Style::default()) {
        let symbol = grapheme.symbol;
        if matches!(symbol, "\n" | "\r") {
            continue;
        }
        let cells = symbol.width();
        if used > 0 && used + cells > width {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        row.push_str(symbol);
        used += cells;
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}
fn input_paragraph(value: impl Into<String>, focused: bool, width: u16) -> Paragraph<'static> {
    let mut value = value.into();
    if focused {
        value.push('▏');
        // Paragraph's horizontal scroll can stop inside a two-cell grapheme,
        // retaining the whole character and clipping the final cursor. Trim
        // complete graphemes so Chinese text and emoji also keep it visible.
        let mut hidden = value.width().saturating_sub(width as usize);
        let span = Span::raw(value);
        value = span
            .styled_graphemes(Style::default())
            .filter_map(|grapheme| {
                if hidden > 0 {
                    hidden = hidden.saturating_sub(grapheme.symbol.width());
                    None
                } else {
                    Some(grapheme.symbol)
                }
            })
            .collect();
    }
    Paragraph::new(value)
}
/// Truncate by terminal cell width rather than character count so CJK and
/// emoji labels never push right-aligned metadata outside its column.
fn ellipsize_display(value: &str, width: usize) -> String {
    if value.width() <= width {
        return value.to_string();
    }
    if width == 0 {
        return String::new();
    }
    if width == 1 {
        return "…".into();
    }
    let mut output = String::new();
    let mut used = 0usize;
    for ch in value.chars() {
        let cells = ch.width().unwrap_or(0);
        if used + cells + 1 > width {
            break;
        }
        output.push(ch);
        used += cells;
    }
    output.push('…');
    output
}
struct TerminalGuard;
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = crossterm::execute!(
            std::io::stdout(),
            event::DisableMouseCapture,
            event::DisableBracketedPaste
        );
        ratatui::restore();
    }
}
fn request_message(paths: &Paths, request: Request) -> Message {
    let op = request.value["op"].as_str().unwrap_or_default().to_string();
    let want_light = request.value["reply"].as_str() == Some("light");
    let message = match ipc::request(paths, request.value, request.start) {
        Ok(Some(value)) => match op.as_str() {
            "status_light" => serde_json::from_value::<LightStatus>(value)
                .map(|light| Message::Light(Box::new(light)))
                .unwrap_or_else(|error| Message::Error(error.to_string())),
            "queue_snapshot" => Message::QueueSnapshot(
                serde_json::from_value::<QueueSnapshot>(value).map_err(|error| error.to_string()),
            ),
            "lyrics_snapshot_full" => Message::LyricsSnapshot(
                serde_json::from_value::<LyricsSnapshot>(value).map_err(|error| error.to_string()),
            ),
            "downloads_snapshot" => Message::DownloadsSnapshot(
                serde_json::from_value::<DownloadsSnapshot>(value)
                    .map_err(|error| error.to_string()),
            ),
            _ if want_light => serde_json::from_value::<LightStatus>(value)
                .map(|light| Message::Light(Box::new(light)))
                .unwrap_or_else(|error| Message::Error(error.to_string())),
            _ => match serde_json::from_value::<Status>(value) {
                Ok(state) => Message::State(Box::new(state)),
                Err(error) => Message::Error(error.to_string()),
            },
        },
        Ok(None) => Message::Offline,
        Err(error) => Message::Error(error.to_string()),
    };
    if let Some(serial) = request.boss_serial {
        match message {
            Message::State(state) => Message::Boss(serial, Ok(state)),
            Message::Error(error) => Message::Boss(
                serial,
                Err(format!(
                    "{error}；若后台是旧版，请先运行 wocli daemon stop 再重开播放器"
                )),
            ),
            _ => Message::Boss(serial, Err("后台未运行".into())),
        }
    } else if let Some(serial) = request.download_serial {
        match message {
            Message::State(state) => Message::Download(serial, Ok(state)),
            Message::Error(error) => Message::Download(serial, Err(error)),
            _ => Message::Download(serial, Err("下载服务未运行".into())),
        }
    } else {
        message
    }
}
pub fn run(paths: Paths) -> Result<()> {
    let (tx, rx) = mpsc::channel::<Request>();
    let (events, receiver): (Sender<Message>, Receiver<Message>) = mpsc::channel();
    let worker_paths = paths.clone();
    let worker_events = events.clone();
    thread::spawn(move || {
        // A seek can wait for future download data. Keep status, stop and next
        // requests flowing while it waits, with bounded concurrency for seeks.
        let seeks = crate::pool::WorkerPool::new(2);
        for request in rx {
            if matches!(request.value["op"].as_str(), Some("seek" | "seek_to")) {
                let paths = worker_paths.clone();
                let events = worker_events.clone();
                if !seeks.execute(move || {
                    // State is refreshed by the normal poll. A delayed seek
                    // acknowledgement must not overwrite a newer stop/next response.
                    if let Message::Error(error) = request_message(&paths, request) {
                        let _ = events.send(Message::Error(error));
                    }
                }) {
                    let _ = worker_events.send(Message::Error("跳转请求过多，请稍后重试".into()));
                }
            } else {
                let _ = worker_events.send(request_message(&worker_paths, request));
            }
        }
    });
    if paths
        .settings()
        .map(|s| s.tray && s.lyrics_bar)
        .unwrap_or(true)
    {
        let tray_paths = paths.clone();
        thread::spawn(move || {
            let _ = crate::tray::start(&tray_paths);
        });
    }
    let mut app = App::new(paths, tx, events)?;
    let mut terminal = ratatui::init();
    let _guard = TerminalGuard;
    crossterm::execute!(
        std::io::stdout(),
        event::EnableMouseCapture,
        event::EnableBracketedPaste
    )?;
    let mut polled = Instant::now() - Duration::from_secs(1);
    let mut quit = false;
    let mut dirty = true;
    let mut status_inflight = false;
    let mut last_drawn = Instant::now();
    while !quit {
        let interval = app.status_poll_interval();
        if !status_inflight && polled.elapsed() >= interval {
            let _ = app.tx.send(Request {
                value: json!({"op":"status_light", "visualizer": app.visualizer && !app.boss_mode}),
                start: false,
                download_serial: None,
                boss_serial: None,
            });
            polled = Instant::now();
            status_inflight = true;
        }
        while let Ok(message) = receiver.try_recv() {
            if matches!(
                &message,
                Message::State(_) | Message::Light(_) | Message::Offline | Message::Error(_)
            ) {
                status_inflight = false;
            }
            if let Err(e) = app.message(message) {
                app.notice(e.to_string());
            }
            dirty = true;
        }
        if dirty {
            terminal.draw(|f| app.draw(f))?;
            dirty = false;
            last_drawn = Instant::now();
        }
        // Sleep until the next status poll, response wait, animation frame,
        // boss blink or toast expiry. Input wakes crossterm immediately.
        let now = Instant::now();
        let mut wait = (polled + app.status_poll_interval()).saturating_duration_since(now);
        if status_inflight {
            wait = wait.min(Duration::from_millis(10));
        }
        if app.awaiting_background_message() {
            wait = wait.min(Duration::from_millis(20));
        }
        if app.spectrum_animating() {
            wait =
                wait.min((last_drawn + Duration::from_millis(40)).saturating_duration_since(now));
        }
        if app.boss_mode {
            let elapsed = app.boss_entered.elapsed().as_millis() % 1000;
            let next_blink = if elapsed < 500 {
                500 - elapsed
            } else {
                1000 - elapsed
            };
            wait = wait.min(Duration::from_millis(next_blink as u64));
        }
        if let Some((_, at)) = &app.toast {
            let elapsed = at.elapsed();
            if elapsed < Duration::from_secs(5) {
                wait = wait.min(Duration::from_secs(5) - elapsed);
            }
        }
        if event::poll(wait)? {
            let result = match event::read()? {
                Event::Key(key) if key.kind != event::KeyEventKind::Release => {
                    app.key(key).map(|v| quit = v)
                }
                Event::Mouse(mouse) => app.mouse(mouse.kind, mouse.column, mouse.row),
                Event::Paste(text) if !app.boss_mode && !app.undersized => {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    match &mut app.popup {
                        Some(Popup::Input { value, .. }) => value.push_str(&clean),
                        Some(Popup::Transfer(dialog)) => {
                            if matches!(dialog.stage, transfer::Stage::Input) {
                                match dialog.focus {
                                    0 => dialog.path.push_str(&clean),
                                    1 => dialog.name.push_str(&clean),
                                    2 => dialog.list.push_str(&clean),
                                    _ => {}
                                }
                            }
                        }
                        Some(Popup::Download {
                            directory,
                            focus: 0,
                            ..
                        }) => directory.push_str(&clean),
                        None if app.editing => app.query.push_str(&clean),
                        _ => {}
                    }
                    Ok(())
                }
                _ => Ok(()),
            };
            if let Err(e) = result {
                app.notice(e.to_string());
            }
            dirty = true;
        } else if app.boss_mode
            || (app.spectrum_animating() && last_drawn.elapsed() >= Duration::from_millis(40))
        {
            dirty = true;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};
    #[test]
    fn progress_clamps_to_track() {
        let r = Rect::new(10, 0, 101, 1);
        assert_eq!(seek_position(r, 60, 200.), 100.);
        assert_eq!(seek_position(r, 999, 200.), 200.);
        assert_eq!(seek_position(r, 0, 200.), 0.);
    }
    #[test]
    fn download_percent_handles_unknown_totals_and_large_counters() {
        assert_eq!(progress_percent(0, 0), None);
        assert_eq!(progress_percent(5, 10), Some(50));
        assert_eq!(progress_percent(u64::MAX, u64::MAX), Some(100));
        assert_eq!(progress_percent(u64::MAX, 1), Some(100));
    }
    #[test]
    fn layouts_keep_collection_entry_and_render_small_sizes() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: temp.path().into(),
            runtime: temp.path().join("runtime"),
        };
        let (tx, _) = mpsc::channel();
        let (events, _) = mpsc::channel();
        let mut app = App::new(paths, tx, events).unwrap();
        app.store
            .favorite(&Track {
                id: "1".into(),
                title: "晴天".into(),
                artist: "周杰伦".into(),
                duration: 269.,
                ..Track::default()
            })
            .unwrap();
        app.reload().unwrap();
        for (w, h) in [(123, 41), (80, 26), (60, 24), (30, 10)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|f| app.draw(f)).unwrap();
            if w >= 60 {
                assert!(app
                    .hits
                    .iter()
                    .any(|hit| matches!(hit.action, Action::Collect(_))));
            }
        }
    }
}

#[cfg(test)]
mod screenshots {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};
    fn xml(value: &str) -> String {
        value
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }
    fn color(value: Color) -> String {
        match value {
            Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
            _ => "#dce3d2".into(),
        }
    }
    #[test]
    #[ignore = "run through scripts/screenshots_native.py"]
    fn export() {
        let output = std::env::var("WOCLI_SCREENSHOTS").unwrap();
        let root = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: root.path().into(),
            runtime: root.path().join("run"),
        };
        let (tx, _) = mpsc::channel();
        let (events, _) = mpsc::channel();
        let mut app = App::new(paths, tx, events).unwrap();
        let tracks: Vec<Track> = [
            ("夜航", "回声计划", 254.),
            ("雨后的街道", "林间", 218.),
            ("山海之间", "远山", 286.),
            ("Sunday Morning", "Paper Moon", 231.),
            ("散步到月亮升起", "回声计划", 265.),
            ("光の向こう", "青い部屋", 243.),
            ("末班车", "林间", 207.),
            ("A Quiet Place", "Paper Moon", 312.),
        ]
        .iter()
        .enumerate()
        .map(|(i, (title, artist, duration))| Track {
            id: format!("demo:{i}"),
            title: (*title).into(),
            artist: (*artist).into(),
            duration: *duration,
            ..Track::default()
        })
        .collect();
        for t in &tracks {
            app.store.collect("深夜电台", t).unwrap();
        }
        for t in &tracks[1..4] {
            app.store.collect("通勤路上", t).unwrap();
        }
        app.store.create_folder("慢慢听").unwrap();
        app.store.favorite(&tracks[0]).unwrap();
        app.store.favorite(&tracks[2]).unwrap();
        app.navigate(View::Folder("深夜电台".into())).unwrap();
        app.state=Status{track:Some(tracks[0].clone()),queue:tracks.clone(),phase:"playing".into(),position:93.,duration:254.,quality:"320k".into(),requested_quality:"best".into(),volume:60,mode:"repeat".into(),liked:true,lyrics_status:"ready".into(),lyrics:"[00:00]城市的灯，一盏盏亮起\n[00:15]晚风翻过没读完的书\n[00:30]穿过街角，走过长桥\n[00:45]远处的列车驶向星空\n[01:00]让脚步慢一些\n[01:15]让旋律再停留一会\n[01:30]把一整天的喧闹，留在身后\n[01:45]今晚的路还有很长\n[02:00]沿着灯火，慢慢回家\n[02:15]一首歌，陪你走到天亮".into(),..Status::default()};
        app.reload().unwrap();
        std::fs::create_dir_all(&output).unwrap();
        for (name, width, height, collection) in [
            ("lyrics", 84, 26, false),
            ("library", 123, 41, false),
            ("collections", 123, 41, true),
            ("compact", 80, 26, false),
            ("boss", 140, 46, false),
            ("playlist-import", 100, 30, false),
            ("narrow-search", 30, 16, false),
            ("narrow-long-input", 30, 16, false),
            ("narrow-import-error", 30, 16, false),
            ("narrow-help-end", 30, 16, false),
        ] {
            app.popup = None;
            app.full_lyrics = name == "lyrics";
            app.visualizer = app.full_lyrics;
            app.state.spectrum = [0.2, 0.8, 0.3, 0.6, 0.4, 0.9, 0.5, 0.2];
            app.boss_mode = name == "boss";
            if name == "playlist-import" {
                app.open_transfer(None);
                if let Some(Popup::Transfer(dialog)) = &mut app.popup {
                    dialog.path = "/workspaces/playlists/收藏.lxmc".into();
                    dialog.name = "以前的收藏".into();
                }
            }
            if collection {
                app.collect(tracks[0].clone()).unwrap();
            }
            if name == "narrow-search" {
                app.search_rows = tracks.clone();
                app.query = "音乐".into();
                app.search_query = app.query.clone();
                app.total = app.search_rows.len();
                app.navigate(View::Search).unwrap();
            }
            if name == "narrow-long-input" {
                app.act(Action::Search).unwrap();
                app.query = "一首很长的搜索关键词：城市夜晚的回声计划".into();
            }
            if name == "narrow-import-error" {
                app.open_transfer(None);
                if let Some(Popup::Transfer(dialog)) = &mut app.popup {
                    dialog.path = "/workspaces/music/backups/不存在的歌单.lxmc".into();
                }
                app.transfer_go().unwrap();
            }
            if name == "narrow-help-end" {
                app.popup = Some(Popup::Help(HELP_LINES.len()));
            }
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|f| app.draw(f)).unwrap();
            let buffer = terminal.backend().buffer();
            let mut svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="0 0 {} {}"><rect width="100%" height="100%" fill="#111914"/><g font-family="Menlo, monospace, PingFang SC" font-size="14">"##,
                width * 9 + 24,
                height * 19 + 24,
                width * 9 + 24,
                height * 19 + 24
            );
            for y in 0..height {
                let mut skip = false;
                for x in 0..width {
                    if skip {
                        skip = false;
                        continue;
                    }
                    let cell = &buffer[(x, y)];
                    let columns = cell.symbol().width().max(1);
                    skip = columns == 2;
                    if cell.bg != Color::Reset {
                        svg.push_str(&format!(
                            r#"<rect x="{}" y="{}" width="{}" height="19" fill="{}"/>"#,
                            x * 9 + 12,
                            y * 19 + 12,
                            columns * 9,
                            color(cell.bg)
                        ));
                    }
                }
            }
            for y in 0..height {
                for x in 0..width {
                    let cell = &buffer[(x, y)];
                    if !cell.symbol().trim().is_empty() {
                        svg.push_str(&format!(
                            r#"<text x="{}" y="{}" fill="{}"{}>{}</text>"#,
                            x * 9 + 12,
                            y * 19 + 27,
                            color(cell.fg),
                            if cell.modifier.contains(Modifier::BOLD) {
                                " font-weight=\"bold\""
                            } else {
                                ""
                            },
                            xml(cell.symbol())
                        ));
                    }
                }
            }
            svg.push_str("</g></svg>");
            std::fs::write(
                std::path::Path::new(&output).join(format!("{name}.svg")),
                svg,
            )
            .unwrap();
        }
    }
}

#[cfg(test)]
mod interaction_tests {
    use super::*;
    #[test]
    fn empty_lists_and_search_boundaries_only_offer_available_actions() {
        let (_root, mut app, _rx) = setup();
        for (w, h) in [(30, 16), (110, 32)] {
            app.navigate(View::Likes).unwrap();
            assert!(screen(&draw_terminal(&mut app, w, h)).contains("按/搜索，按f标为喜欢"));
            assert!(!app
                .hits
                .iter()
                .any(|hit| matches!(hit.action, Action::Play(_))));
            app.act(Action::Search).unwrap();
            for (total, page, expected) in [
                (0, 1, vec![]),
                (20, 1, vec![]),
                (21, 1, vec![1]),
                (21, 2, vec![-1]),
            ] {
                app.total = total;
                app.page = page;
                draw_terminal(&mut app, w, h);
                assert_eq!(
                    app.hits
                        .iter()
                        .filter_map(|hit| match hit.action {
                            Action::Page(d) => Some(d),
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                    expected
                );
            }
        }
    }
    #[test]
    fn long_inputs_keep_the_cursor_and_tail_visible() {
        let (_root, mut app, _rx) = setup();
        let value = format!("{}END", "中文路径".repeat(30));
        app.act(Action::Search).unwrap();
        app.query = "中文".repeat(30);
        assert!(screen(&draw_terminal(&mut app, 30, 16)).contains('▏'));
        app.query = value.clone();
        assert!(screen(&draw_terminal(&mut app, 30, 16)).contains("END▏"));
        app.popup = Some(Popup::Input {
            title: "新建收藏夹".into(),
            value: value.clone(),
            kind: InputKind::Folder(None),
        });
        assert!(screen(&draw_terminal(&mut app, 30, 16)).contains("END▏"));
        app.popup = Some(Popup::Download {
            track: Track::default(),
            directory: value.clone(),
            quality: 0,
            lyrics: true,
            focus: 0,
        });
        assert!(screen(&draw_terminal(&mut app, 30, 16)).contains("END▏"));
        app.open_transfer(None);
        if let Some(Popup::Transfer(dialog)) = &mut app.popup {
            dialog.path = value;
        }
        assert!(screen(&draw_terminal(&mut app, 30, 16)).contains("END▏"));
    }

    #[test]
    fn transfer_validation_error_is_visible_at_minimum_height() {
        let (_root, mut app, _rx) = setup();
        app.open_transfer(None);
        app.transfer_go().unwrap();
        let rendered = screen(&draw_terminal(&mut app, 30, 16));
        assert!(rendered.contains("请选择本地"), "{rendered}");
        assert!(app
            .hits
            .iter()
            .any(|hit| matches!(hit.action, Action::TransferGo)));
    }

    #[test]
    fn compact_transfer_wraps_errors_and_cycles_only_visible_controls() {
        let (_root, mut app, _rx) = setup();
        app.open_transfer(None);
        app.transfer_go().unwrap();
        let rendered = screen(&draw_terminal(&mut app, 30, 16));
        assert!(
            rendered
                .replace('│', "")
                .contains("请选择本地歌单文件（可粘贴完整路径）"),
            "{rendered}"
        );
        assert!(rendered.contains("离线匹配"), "{rendered}");
        for field in 0..=4 {
            assert!(
                app.hits
                    .iter()
                    .any(|hit| matches!(hit.action, Action::TransferField(f) if f == field)),
                "missing visible transfer field {field}"
            );
        }
        let mut import_focus = Vec::new();
        for _ in 0..5 {
            app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
                .unwrap();
            if let Some(Popup::Transfer(dialog)) = &app.popup {
                import_focus.push(dialog.focus);
            }
        }
        assert_eq!(import_focus, vec![1, 2, 3, 4, 0]);
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE))
            .unwrap();
        assert!(matches!(
            &app.popup,
            Some(Popup::Transfer(dialog)) if dialog.focus == 4
        ));

        app.open_transfer(Some("日常".into()));
        if let Some(Popup::Transfer(dialog)) = &mut app.popup {
            dialog.error = "导出路径不可写，请更换一个拥有写入权限的目录后重试".into();
        }
        let rendered = screen(&draw_terminal(&mut app, 30, 16));
        assert!(
            rendered
                .replace('│', "")
                .contains("导出路径不可写，请更换一个拥有写入权限的目录后重试"),
            "{rendered}"
        );
        let mut export_focus = Vec::new();
        for _ in 0..3 {
            app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
                .unwrap();
            if let Some(Popup::Transfer(dialog)) = &app.popup {
                export_focus.push(dialog.focus);
            }
        }
        assert_eq!(export_focus, vec![1, 0, 1]);
    }

    #[test]
    fn narrow_lyrics_wrap_current_line_without_losing_its_tail() {
        let (_root, mut app, _rx) = setup();
        app.state.track = Some(Track {
            id: "lyrics:wrap".into(),
            title: "窄窗歌词".into(),
            artist: "歌手".into(),
            ..Track::default()
        });
        let long = "这是一段很长的歌词不会在窄窗口里被截断而丢失尾声";
        app.state.lyrics = format!("[00:00]很短上一句\n[00:05]{long}\n[00:10]下一句");
        app.state.position = 6.;
        app.state.phase = "paused".into();
        app.full_lyrics = true;
        let rendered = screen(&draw_terminal(&mut app, 30, 26));
        assert!(rendered.contains(long), "{rendered}");
        assert!(rendered.contains("下一句"), "{rendered}");
        let wide = screen(&draw_terminal(&mut app, 80, 26));
        assert!(wide.contains(long), "{wide}");
    }

    #[test]
    fn help_can_reach_last_shortcuts_in_a_small_terminal() {
        let (_root, mut app, _rx) = setup();
        assert!(HELP_LINES.iter().all(|line| line.width() <= 22));
        app.act(Action::Help).unwrap();
        draw_terminal(&mut app, 30, 16);
        app.key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE))
            .unwrap();
        assert!(screen(&draw_terminal(&mut app, 30, 16)).contains("退出界面"));
        app.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE))
            .unwrap();
        assert!(screen(&draw_terminal(&mut app, 30, 16)).contains("播放所选歌曲"));
    }

    #[test]
    fn keyboard_navigation_and_delete_respect_visible_focus() {
        let (_root, mut app, _rx) = setup();
        for i in 0..3 {
            app.store
                .favorite(&Track {
                    id: format!("liked:{i}"),
                    ..Track::default()
                })
                .unwrap();
        }
        app.reload().unwrap();
        app.selected = 1;
        app.table.select(Some(1));
        app.full_lyrics = true;
        for key in [
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::Char('j'),
            KeyCode::Char('G'),
        ] {
            app.key(KeyEvent::new(key, KeyModifiers::NONE)).unwrap();
            assert_eq!(app.selected, 1);
        }
        app.full_lyrics = false;
        app.nav_focus = true;
        for key in [KeyCode::Delete, KeyCode::Backspace] {
            app.key(KeyEvent::new(key, KeyModifiers::NONE)).unwrap();
        }
        assert_eq!(app.store.favorites().unwrap().len(), 3);
        assert_eq!(app.table.selected(), Some(1));
    }

    #[test]
    fn mouse_wheel_targets_the_panel_under_the_pointer() {
        let (_root, mut app, _rx) = setup();
        app.state.queue = (0..3)
            .map(|i| Track {
                id: format!("queue:{i}"),
                ..Track::default()
            })
            .collect();
        app.navigate(View::Queue).unwrap();
        draw_terminal(&mut app, 80, 26);
        let nav = app
            .hits
            .iter()
            .find(|hit| matches!(hit.action, Action::View(View::Queue)))
            .unwrap()
            .rect;
        app.mouse(MouseEventKind::ScrollDown, nav.x, nav.y).unwrap();
        assert!(app.nav_focus);
        assert_eq!(app.nav.selected(), Some(2));
        assert_eq!(app.selected, 0);
        draw_terminal(&mut app, 80, 26);
        let row = app
            .hits
            .iter()
            .find(|hit| matches!(hit.action, Action::Select(0)))
            .unwrap()
            .rect;
        app.mouse(MouseEventKind::ScrollDown, row.x, row.y).unwrap();
        assert!(!app.nav_focus);
        assert_eq!(app.selected, 1);
    }
    #[test]
    fn modal_blank_space_preserves_input_and_outside_click_cancels_transfer() {
        let (_root, mut app, _rx) = setup();
        app.act(Action::NewFolder(None)).unwrap();
        draw_terminal(&mut app, 80, 26);
        let body = app.popup_area.inner(Margin::new(2, 1));
        // Labels, text fields and padding are part of the dialog even when
        // they do not have an associated button action.
        click(&mut app, Rect::new(body.x, body.y + 1, 1, 1));
        assert!(matches!(app.popup, Some(Popup::Input { .. })));

        app.open_transfer(None);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        app.transfer_cancel = Some(cancel.clone());
        if let Some(Popup::Transfer(dialog)) = &mut app.popup {
            dialog.stage = transfer::Stage::Working("正在匹配".into());
        }
        let serial = app.transfer_serial;
        draw_terminal(&mut app, 80, 26);
        click(&mut app, Rect::new(0, 0, 1, 1));
        assert!(app.popup.is_none());
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
        assert!(app.transfer_serial > serial);
        app.message(Message::Transfer(
            serial,
            transfer::Update::Resolved(Ok(crate::playlists::Playlist::default())),
        ))
        .unwrap();
        assert!(app.popup.is_none());
    }

    #[test]
    fn background_search_preserves_current_list_selection_and_paging_stays_in_search() {
        let (_root, mut app, _rx) = setup();
        let tracks: Vec<_> = (0..3)
            .map(|index| Track {
                id: format!("queue:{index}"),
                title: format!("歌曲 {index}"),
                ..Track::default()
            })
            .collect();
        app.state.queue = tracks.clone();
        app.navigate(View::Queue).unwrap();
        app.selected = 2;
        app.table.select(Some(2));
        app.serial = 7;
        app.searching = true;
        app.search_query = "查询".into();
        app.query = app.search_query.clone();
        app.message(Message::Search(7, Ok((40, vec![tracks[0].clone()]))))
            .unwrap();
        assert_eq!(app.view, View::Queue);
        assert_eq!(app.selected, 2);
        assert_eq!(app.table.selected(), Some(2));
        app.act(Action::Page(1)).unwrap();
        assert_eq!(app.page, 1);
        assert_eq!(app.serial, 7);
        assert!(!app.searching);

        app.navigate(View::Search).unwrap();
        assert_eq!(app.rows[0].id, tracks[0].id);
        app.query = "尚未提交的新查询".into();
        app.act(Action::Page(1)).unwrap();
        assert_eq!(app.page, 1);
        assert_eq!(app.serial, 7);
        assert!(app.editing);
        app.query = app.search_query.clone();
        app.searching = true;
        app.act(Action::Page(1)).unwrap();
        assert_eq!(app.serial, 7);
    }

    #[test]
    fn undersized_terminal_freezes_invisible_actions_and_cancels_drag() {
        let (_root, mut app, rx) = setup();
        let track = Track {
            id: "1".into(),
            ..Track::default()
        };
        app.store.favorite(&track).unwrap();
        app.reload().unwrap();
        app.seek = Some(("1".into(), 180., 30.));
        for (w, h) in [(26, 10), (29, 24), (100, 15)] {
            draw_terminal(&mut app, w, h);
            for code in [
                KeyCode::Delete,
                KeyCode::Backspace,
                KeyCode::Enter,
                KeyCode::Char('d'),
            ] {
                app.key(KeyEvent::new(code, KeyModifiers::NONE)).unwrap();
            }
            app.mouse(MouseEventKind::Up(event::MouseButton::Left), 2, 3)
                .unwrap();
            assert!(app.popup.is_none() && app.seek.is_none());
            assert!(rx.try_recv().is_err());
            assert_eq!(app.store.favorites().unwrap(), std::slice::from_ref(&track));
        }
        app.act(Action::NewFolder(None)).unwrap();
        app.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE))
            .unwrap();
        app.mouse(MouseEventKind::Down(event::MouseButton::Left), 0, 0)
            .unwrap();
        assert!(matches!(&app.popup, Some(Popup::Input{value, ..}) if value.is_empty()));
        draw_terminal(&mut app, 80, 24);
        app.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE))
            .unwrap();
        assert!(matches!(&app.popup, Some(Popup::Input{value, ..}) if value=="a"));
    }
    #[test]
    fn lyrics_view_cannot_delete_a_song_from_the_hidden_list() {
        let (_root, mut app, _rx) = setup();
        let track = Track {
            id: "liked:1".into(),
            ..Track::default()
        };
        app.store.favorite(&track).unwrap();
        app.reload().unwrap();
        app.state.track = Some(track);
        app.full_lyrics = true;
        for key in [KeyCode::Delete, KeyCode::Backspace] {
            app.key(KeyEvent::new(key, KeyModifiers::NONE)).unwrap();
        }
        assert_eq!(app.store.favorites().unwrap().len(), 1);
        app.full_lyrics = false;
        app.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE))
            .unwrap();
        assert!(app.store.favorites().unwrap().is_empty());
    }

    #[test]
    fn narrow_header_keeps_logo_and_each_button_visible_without_overlapping() {
        let (_root, mut app, _rx) = setup();
        for width in [30, 34, 50, 63, 64, 80] {
            for full_lyrics in [false, true] {
                app.full_lyrics = full_lyrics;
                let rendered = screen(&draw_terminal(&mut app, width, 26));
                // screen() normalizes whitespace, including spaces in labels.
                assert!(rendered.contains("wocli/music"), "width {width}");
                let hits: Vec<_> = app.hits.iter().filter(|hit| hit.rect.y < 3).collect();
                assert_eq!(hits.len(), 4);
                for (index, hit) in hits.iter().enumerate() {
                    assert!(hit.rect.x >= 2 && hit.rect.right() <= width - 2);
                    for other in &hits[index + 1..] {
                        assert!(
                            hit.rect.intersection(other.rect).is_empty(),
                            "width {width}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn wide_header_separates_quality_and_spectrum_actions() {
        let (_root, mut app, _rx) = setup();
        app.state.default_quality.clear();
        let rendered = screen(&draw_terminal(&mut app, 123, 41));
        assert!(rendered.contains("音质"), "{rendered}");
        let quality = app
            .hits
            .iter()
            .find(|hit| matches!(hit.action, Action::Quality(false)))
            .unwrap()
            .rect;
        let spectrum = app
            .hits
            .iter()
            .find(|hit| matches!(hit.action, Action::Visualizer))
            .unwrap()
            .rect;
        assert!(spectrum.right() < quality.x);
    }

    #[test]
    fn minimum_terminal_height_still_shows_clickable_search_results() {
        let (_root, mut app, _rx) = setup();
        app.query = "歌曲".into();
        app.search_query = app.query.clone();
        app.search_rows = (0..5)
            .map(|i| Track {
                id: format!("search:{i}"),
                title: format!("结果 {i}"),
                ..Track::default()
            })
            .collect();
        app.total = 5;
        app.navigate(View::Search).unwrap();
        for width in [30, 60, 80, 120] {
            let rendered = screen(&draw_terminal(&mut app, width, 16));
            assert!(rendered.contains("结果0"), "width {width}: {rendered}");
            let hit = app
                .hits
                .iter()
                .find(|hit| matches!(hit.action, Action::Select(0)))
                .unwrap();
            assert!(hit.rect.y < 12);
        }
    }

    #[test]
    fn narrow_track_list_prioritizes_title_and_volume_controls_stay_grouped() {
        let (_root, mut app, _rx) = setup();
        app.store
            .favorite(&Track {
                id: "layout:1".into(),
                title: "城市夜晚的回声计划".into(),
                artist: "测试歌手".into(),
                duration: 254.,
                ..Track::default()
            })
            .unwrap();
        app.reload().unwrap();
        let narrow = screen(&draw_terminal(&mut app, 30, 26));
        assert!(narrow.contains("城市夜晚的回声"), "{narrow}");
        assert!(narrow.contains("04:14"), "{narrow}");
        assert!(!narrow.contains("歌手"), "{narrow}");
        let wide = screen(&draw_terminal(&mut app, 80, 26));
        assert!(wide.contains("测试歌手"), "{wide}");

        for width in 30..90 {
            draw_terminal(&mut app, width, 26);
            let down = app
                .hits
                .iter()
                .any(|hit| matches!(hit.action, Action::Volume(-5)));
            let up = app
                .hits
                .iter()
                .any(|hit| matches!(hit.action, Action::Volume(5)));
            assert_eq!(down, up, "unpaired volume controls at width {width}");
        }
    }

    #[test]
    fn media_play_and_pause_are_explicit_and_keep_unsaved_dialog_text() {
        let (_root, mut app, rx) = setup();
        app.state.track = Some(Track {
            id: "playing:1".into(),
            ..Track::default()
        });
        app.state.phase = "playing".into();
        app.popup = Some(Popup::Input {
            title: "新建收藏夹".into(),
            value: "未保存的名字".into(),
            kind: InputKind::Folder(None),
        });
        for (key, op) in [
            (MediaKeyCode::Play, "resume"),
            (MediaKeyCode::Play, "resume"),
            (MediaKeyCode::Pause, "pause"),
            (MediaKeyCode::Pause, "pause"),
            (MediaKeyCode::TrackNext, "next"),
            (MediaKeyCode::TrackPrevious, "prev"),
        ] {
            app.key(KeyEvent::new(KeyCode::Media(key), KeyModifiers::NONE))
                .unwrap();
            assert_eq!(rx.try_recv().unwrap().value["op"], op);
            assert!(
                matches!(&app.popup, Some(Popup::Input { value, .. }) if value == "未保存的名字")
            );
        }
        app.popup = None;
        app.editing = true;
        app.key(KeyEvent::new(
            KeyCode::Media(MediaKeyCode::TrackNext),
            KeyModifiers::NONE,
        ))
        .unwrap();
        assert!(app.editing);
    }

    #[test]
    fn download_quality_arrows_move_in_opposite_directions() {
        let (_root, mut app, _rx) = setup();
        app.popup = Some(Popup::Download {
            track: Track::default(),
            directory: String::new(),
            quality: 0,
            lyrics: true,
            focus: 1,
        });
        app.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
            .unwrap();
        assert!(
            matches!(app.popup, Some(Popup::Download { quality, .. }) if quality == QUALITIES.len() - 1)
        );
        app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE))
            .unwrap();
        assert!(matches!(
            app.popup,
            Some(Popup::Download { quality: 0, .. })
        ));
    }

    #[test]
    fn download_popup_cycles_three_visible_controls_and_clamps_stale_jobs() {
        let (_root, mut app, rx) = setup();
        app.popup = Some(Popup::Download {
            track: Track::default(),
            directory: String::new(),
            quality: 0,
            lyrics: true,
            focus: 0,
        });
        let mut focus = Vec::new();
        for _ in 0..4 {
            app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
                .unwrap();
            if let Some(Popup::Download { focus: value, .. }) = &app.popup {
                focus.push(*value);
            }
        }
        assert_eq!(focus, vec![1, 2, 0, 1]);
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE))
            .unwrap();
        assert!(matches!(app.popup, Some(Popup::Download { focus: 0, .. })));
        app.act(Action::DownloadField(3)).unwrap();
        assert!(matches!(app.popup, Some(Popup::Download { focus: 0, .. })));

        app.popup = Some(Popup::Jobs(99));
        app.state.downloads = vec![crate::service::Job {
            id: "old-job".into(),
            phase: "cancelled".into(),
            ..crate::service::Job::default()
        }];
        draw_terminal(&mut app, 30, 16);
        app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))
            .unwrap();
        let command = rx.try_recv().unwrap();
        assert_eq!(command.value["op"], "download_cancel");
        assert_eq!(command.value["id"], "old-job");
    }

    #[test]
    fn clicking_same_row_in_a_different_view_is_not_a_double_click() {
        let (_root, mut app, rx) = setup();
        let track = Track {
            id: "track:1".into(),
            ..Track::default()
        };
        app.store.favorite(&track).unwrap();
        app.state.queue = vec![track];
        app.reload().unwrap();
        app.act(Action::Select(0)).unwrap();
        app.navigate(View::Queue).unwrap();
        app.act(Action::Select(0)).unwrap();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn tab_opens_visible_navigation_and_tracks_the_current_folder() {
        let (_root, mut app, _rx) = setup();
        draw_terminal(&mut app, 30, 16);
        app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
            .unwrap();
        assert!(!app.nav_focus);
        assert!(matches!(&app.popup, Some(Popup::Menu(menu)) if menu.title == "音乐库"));
        app.act(Action::Close).unwrap();
        for i in 0..30 {
            app.store.create_folder(&format!("收藏夹 {i:02}")).unwrap();
        }
        app.navigate(View::Folder("收藏夹 29".into())).unwrap();
        draw_terminal(&mut app, 80, 26);
        assert!(app.nav.offset() > 0);
        assert!(app.hits.iter().any(
            |hit| matches!(&hit.action, Action::View(View::Folder(name)) if name == "收藏夹 29")
        ));
        app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
            .unwrap();
        assert!(app.nav_focus);
        assert!(
            matches!(&app.navigation()[app.nav.selected().unwrap()].1, View::Folder(name) if name == "收藏夹 29")
        );
        // Shrinking the terminal cannot leave navigation focused off-screen.
        draw_terminal(&mut app, 30, 16);
        assert!(!app.nav_focus);
    }

    #[test]
    fn enter_in_lyrics_controls_the_current_track_without_replacing_the_queue() {
        let (_root, mut app, rx) = setup();
        app.rows = vec![Track {
            id: "hidden:1".into(),
            ..Track::default()
        }];
        app.state.track = Some(Track {
            id: "current:1".into(),
            ..Track::default()
        });
        app.state.phase = "playing".into();
        app.full_lyrics = true;
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert_eq!(rx.try_recv().unwrap().value["op"], "toggle");
    }

    fn setup() -> (tempfile::TempDir, App, Receiver<Request>) {
        let root = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let (events, _) = mpsc::channel();
        let app = App::new(
            Paths {
                home: root.path().into(),
                runtime: root.path().join("run"),
            },
            tx,
            events,
        )
        .unwrap();
        (root, app, rx)
    }
    #[test]
    fn daily_view_can_add_and_exclude_recommendations() {
        let (_root, mut app, rx) = setup();
        let track = Track {
            id: "kuwo:1".into(),
            title: "一首歌".into(),
            artist: "歌手".into(),
            ..Track::default()
        };
        app.store.set_favorite(&track, true).unwrap();
        app.navigate(View::Daily).unwrap();
        assert_eq!(app.rows.len(), 1);
        app.act(Action::DailyAdd).unwrap();
        let request = rx.try_recv().unwrap();
        assert_eq!(request.value["op"], "queue_add");
        assert_eq!(request.value["tracks"][0]["id"], track.id);
        app.act(Action::DailyExclude(track)).unwrap();
        assert!(app.rows.is_empty());
    }
    #[test]
    fn daily_empty_refresh_and_restore_are_visible_and_reversible() {
        let (_root, mut app, _rx) = setup();
        app.navigate(View::Daily).unwrap();
        let screen_text = screen(&draw_terminal(&mut app, 80, 26));
        assert!(screen_text.contains("还没有推荐"));
        assert!(screen_text.contains("本地候选"));
        app.daily_pending = true;
        let screen_text = screen(&draw_terminal(&mut app, 80, 26));
        assert!(screen_text.contains("在线刷新中"));
        app.daily_pending = false;
        let track = Track {
            id: "kuwo:17".into(),
            title: "需要恢复的歌".into(),
            artist: "歌手".into(),
            ..Track::default()
        };
        app.store.set_favorite(&track, true).unwrap();
        app.act(Action::DailyExclude(track.clone())).unwrap();
        app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE))
            .unwrap();
        assert!(matches!(app.popup, Some(Popup::Menu(_))));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert!(!crate::recommend::blocked(&app.store)
            .unwrap()
            .contains(&track.id));
        assert!(app.toast.as_ref().unwrap().0.contains("恢复推荐资格"));
    }
    #[test]
    fn player_keeps_track_status_and_main_controls_in_narrow_terminals() {
        for width in [30, 50, 80, 120] {
            let (_root, mut app, _rx) = setup();
            app.state.track = Some(Track {
                id: "kuwo:1".into(),
                title: "测试歌曲".into(),
                artist: "歌手".into(),
                ..Track::default()
            });
            app.state.phase = "playing".into();
            app.state.buffering = true;
            let rendered = screen(&draw_terminal(&mut app, width, 26));
            assert!(rendered.contains("测试歌曲"), "width {width}: {rendered}");
            assert!(rendered.contains("音频缓冲中"), "width {width}: {rendered}");
            assert!(app
                .hits
                .iter()
                .any(|hit| matches!(hit.action, Action::Toggle)));
            assert!(app.hits.iter().any(
                |hit| matches!(hit.action, Action::Control(ref value) if value["op"] == "next")
            ));
        }
    }
    #[test]
    fn lyrics_and_status_cadence_are_reused_until_content_or_visibility_changes() {
        let (_root, mut app, _rx) = setup();
        app.state.track = Some(Track {
            id: "kuwo:7".into(),
            title: "缓存测试".into(),
            artist: "歌手".into(),
            ..Track::default()
        });
        app.state.phase = "playing".into();
        app.state.lyrics = "[00:01]cached line\n[00:05]second line".into();
        app.full_lyrics = true;
        app.visualizer = true;
        // Before a frame confirms the spectrum is actually visible, polling
        // stays at its normal cadence.
        assert_eq!(app.status_poll_interval(), Duration::from_millis(350));
        let rendered = screen(&draw_terminal(&mut app, 80, 26));
        assert!(rendered.contains("cachedline"), "{rendered}");
        assert_eq!(app.status_poll_interval(), Duration::from_millis(120));

        // Same source text: a redraw must not replace the cached parse.
        app.lyrics_parsed[0].text = "CACHE_SENTINEL".into();
        let rendered = screen(&draw_terminal(&mut app, 80, 26));
        assert!(rendered.contains("CACHE_SENTINEL"));
        app.state.lyrics = "[00:03]fresh lyrics".into();
        let rendered = screen(&draw_terminal(&mut app, 80, 26));
        assert!(rendered.contains("freshlyrics"));
        assert!(!rendered.contains("CACHE_SENTINEL"));

        app.state.phase = "paused".into();
        app.visual_bars[0] = 0.5;
        assert!(app.spectrum_animating());
        assert_eq!(app.status_poll_interval(), Duration::from_millis(350));
        draw_terminal(&mut app, 26, 12);
        assert!(!app.spectrum_animating());
    }

    #[test]
    fn light_poll_merges_core_and_fetches_only_changed_heavy_snapshots() {
        let (_root, mut app, rx) = setup();
        app.view = View::Queue;
        let first = Track {
            id: "kuwo:1".into(),
            title: "轻量轮询".into(),
            artist: "歌手".into(),
            ..Track::default()
        };
        let second = Track {
            id: "kuwo:2".into(),
            title: "第二首".into(),
            artist: "歌手".into(),
            ..Track::default()
        };
        let mut light = LightStatus {
            session: "session-a".into(),
            phase: "playing".into(),
            track: Some(first.clone()),
            volume: 42,
            queue_revision: 4,
            queue_length: 2,
            lyrics_revision: 7,
            downloads_revision: 9,
            downloads_count: 1,
            ..LightStatus::default()
        };
        app.message(Message::Light(Box::new(light.clone())))
            .unwrap();
        let initial: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|request| request.value["op"].clone())
            .collect();
        assert_eq!(
            initial,
            vec![json!("queue_snapshot"), json!("lyrics_snapshot_full")]
        );
        // Download history is fetched only when its panel is opened.
        app.act(Action::Jobs).unwrap();
        let downloads = rx.try_recv().unwrap().value;
        assert_eq!(downloads["op"], "downloads_snapshot");
        assert_eq!(app.state.phase, "playing");
        assert_eq!(app.state.volume, 42);
        assert_eq!(app.state.session, "session-a");
        assert!(app.state.queue.is_empty());
        assert_eq!(app.pending_queue_revision, Some(4));

        app.message(Message::QueueSnapshot(Ok(QueueSnapshot {
            session: "session-a".into(),
            revision: 4,
            tracks: vec![first.clone(), second.clone()],
            index: 0,
        })))
        .unwrap();
        app.message(Message::LyricsSnapshot(Ok(LyricsSnapshot {
            session: "session-a".into(),
            revision: 7,
            text: "[00:01]同步完成".into(),
        })))
        .unwrap();
        app.message(Message::DownloadsSnapshot(Ok(DownloadsSnapshot {
            session: "session-a".into(),
            revision: 9,
            jobs: vec![crate::service::Job {
                id: "d1".into(),
                track: first,
                phase: "done".into(),
                ..Default::default()
            }],
        })))
        .unwrap();
        assert_eq!(app.state.queue.len(), 2);
        assert_eq!(app.rows.len(), 2);
        assert!(app.state.lyrics.contains("同步完成"));
        assert_eq!(app.state.downloads.len(), 1);
        assert_eq!(app.synced_queue_revision, 4);
        assert_eq!(app.synced_lyrics_revision, 7);
        assert_eq!(app.synced_downloads_revision, 9);
        assert!(rx.try_recv().is_err());

        light.volume = 51;
        app.message(Message::Light(Box::new(light.clone())))
            .unwrap();
        assert_eq!(app.state.volume, 51);
        assert!(rx.try_recv().is_err());

        light.queue_revision = 5;
        light.queue_length = 3;
        light.lyrics_revision = 8;
        light.downloads_revision = 9;
        app.message(Message::Light(Box::new(light))).unwrap();
        let refresh: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|request| request.value["op"].clone())
            .collect();
        assert_eq!(
            refresh,
            vec![json!("queue_snapshot"), json!("lyrics_snapshot_full")]
        );
        // A snapshot from a restarted daemon must not overwrite the current cache.
        app.message(Message::QueueSnapshot(Ok(QueueSnapshot {
            session: "session-old".into(),
            revision: 99,
            tracks: Vec::new(),
            index: 0,
        })))
        .unwrap();
        assert_eq!(app.state.queue.len(), 2);
        assert_eq!(app.state.session, "session-a");
    }

    #[test]
    fn repeated_volume_steps_and_queue_enter_send_small_stable_requests() {
        let (_root, mut app, rx) = setup();
        app.view = View::Queue;
        app.rows = vec![
            Track {
                id: "kuwo:1".into(),
                ..Track::default()
            },
            Track {
                id: "kuwo:2".into(),
                ..Track::default()
            },
        ];
        app.state.queue = app.rows.clone();
        app.state.volume = 50;
        app.act(Action::Volume(5)).unwrap();
        app.act(Action::Volume(5)).unwrap();
        let first = rx.try_recv().unwrap().value;
        let second = rx.try_recv().unwrap().value;
        assert_eq!(
            first,
            json!({"op":"volume_delta","delta":5,"reply":"light"})
        );
        assert_eq!(second, first);

        app.act(Action::Play(1)).unwrap();
        let play = rx.try_recv().unwrap().value;
        assert_eq!(play["op"], "play");
        assert_eq!(play["index"], 1);
        assert_eq!(play["track_id"], "kuwo:2");
        assert!(play.get("tracks").is_none());
    }

    #[test]
    fn visualizer_toggle_uses_live_bands_and_decays_when_paused() {
        let (_root, mut app, _rx) = setup();
        app.state.phase = "playing".into();
        app.state.spectrum = [0.2, 0.8, 0.5, 0.1, 0.4, 0.7, 0.2, 0.1];
        app.key(KeyEvent::new(KeyCode::Char('V'), KeyModifiers::SHIFT))
            .unwrap();
        let rendered = screen(&draw_terminal(&mut app, 80, 26));
        assert!(rendered.contains("低频"));
        assert!(rendered.contains("▇"));
        assert!(app.visual_bars[1] > app.visual_bars[0]);
        app.state.phase = "paused".into();
        app.visual_updated = Instant::now() - Duration::from_millis(100);
        let before = app.visual_bars[1];
        draw_terminal(&mut app, 80, 26);
        assert!(app.visual_bars[1] < before);
        assert!(app.visual_peaks[1] > app.visual_bars[1]);
        app.key(KeyEvent::new(KeyCode::Char('V'), KeyModifiers::SHIFT))
            .unwrap();
        assert!(!app.visualizer);
    }
    #[test]
    fn collection_context_is_selected_song_or_current_lyrics_song() {
        let (_root, mut app, _rx) = setup();
        let selected = Track {
            id: "1".into(),
            title: "选中".into(),
            ..Track::default()
        };
        let playing = Track {
            id: "2".into(),
            title: "播放中".into(),
            ..Track::default()
        };
        app.store.favorite(&selected).unwrap();
        app.store.create_folder("日常").unwrap();
        app.reload().unwrap();
        app.state.track = Some(playing.clone());
        app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))
            .unwrap();
        assert!(matches!(&app.popup,Some(Popup::Menu(m)) if m.caption==selected.title));
        app.act(Action::Collected("日常".into(), selected)).unwrap();
        assert_eq!(app.store.folder("日常").unwrap()[0].id, "1");
        app.full_lyrics = true;
        app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))
            .unwrap();
        assert!(matches!(&app.popup,Some(Popup::Menu(m)) if m.caption==playing.title));
    }
    #[test]
    fn drag_keeps_original_track_identity_when_song_changes() {
        let (_root, mut app, rx) = setup();
        app.state.phase = "paused".into();
        app.state.duration = 200.;
        app.state.track = Some(Track {
            id: "old".into(),
            ..Default::default()
        });
        app.timeline = Rect::new(10, 20, 101, 1);
        app.mouse(MouseEventKind::Down(event::MouseButton::Left), 60, 20)
            .unwrap();
        app.state.track = Some(Track {
            id: "new".into(),
            ..Default::default()
        });
        app.mouse(MouseEventKind::Up(event::MouseButton::Left), 60, 20)
            .unwrap();
        let command = rx.try_recv().unwrap();
        assert_eq!(command.value["track_id"], "old");
        assert_eq!(command.value["position"], 100.);
    }
    #[test]
    fn clicking_transport_title_toggles_lyrics() {
        let (_root, mut app, _rx) = setup();
        app.state.track = Some(Track {
            id: "one-last-kiss".into(),
            title: "One Last Kiss".into(),
            artist: "宇多田ヒカル".into(),
            ..Default::default()
        });
        assert!(!app.full_lyrics);
        draw_terminal(&mut app, 120, 30);
        let hit = app
            .hits
            .iter()
            .find(|h| matches!(h.action, Action::Lyrics) && h.rect.y >= 25)
            .cloned()
            .unwrap();
        click(&mut app, hit.rect);
        assert!(app.full_lyrics);
        draw_terminal(&mut app, 120, 30);
        let hit2 = app
            .hits
            .iter()
            .find(|h| matches!(h.action, Action::Lyrics) && h.rect.y >= 25)
            .cloned()
            .unwrap();
        click(&mut app, hit2.rect);
        assert!(!app.full_lyrics);
    }
    #[test]
    fn text_input_accepts_space_and_q_without_quitting() {
        let (_root, mut app, _rx) = setup();
        app.act(Action::Search).unwrap();
        for c in ['C', 'r', 'y', ' ', 'q'] {
            assert!(!app
                .key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
                .unwrap());
        }
        assert_eq!(app.query, "Cry q");
        app.act(Action::NewFolder(None)).unwrap();
        if let Some(Popup::Input { value, .. }) = &mut app.popup {
            *value = "旅途".into();
        }
        app.act(Action::SubmitInput).unwrap();
        assert!(app
            .store
            .folders()
            .unwrap()
            .iter()
            .any(|(name, _)| name == "旅途"));
    }
    #[test]
    fn tui_controls_responsiveness_and_lyrics_buttons() {
        let (_root, mut app, rx) = setup();
        let track = Track {
            id: "test:song1".into(),
            title: "Testing Song".into(),
            artist: "Artist".into(),
            duration: 180.,
            ..Default::default()
        };
        app.store.favorite(&track).unwrap();
        app.reload().unwrap();

        // 1. Search blur on enter & keyboard controls responsiveness (#1)
        app.act(Action::Search).unwrap();
        assert!(app.editing);
        app.key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE))
            .unwrap();
        app.key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.query, "hi");

        // Enter submits search and clears editing focus
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert!(!app.editing);

        // While not editing, Space triggers Toggle
        app.state.phase = "playing".into();
        app.key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE))
            .unwrap();
        let msg = rx.try_recv().unwrap();
        assert_eq!(msg.value["op"], "toggle");

        // Next and prev shortcuts work
        app.key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE))
            .unwrap();
        let msg = rx.try_recv().unwrap();
        assert_eq!(msg.value["op"], "next");

        app.key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE))
            .unwrap();
        let msg = rx.try_recv().unwrap();
        assert_eq!(msg.value["op"], "prev");

        // Tab/Down/Up also blurs editing
        app.act(Action::Search).unwrap();
        assert!(app.editing);
        app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
            .unwrap();
        assert!(!app.editing);

        // 2. Mode cycling with 'm' without blocking popup (#1)
        app.state.mode = "list".into();
        app.key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE))
            .unwrap();
        assert!(app.popup.is_none());
        let msg = rx.try_recv().unwrap();
        assert_eq!(msg.value["op"], "mode");
        assert_eq!(msg.value["value"], "repeat");

        // 3. Popup dismiss on outside click (#1)
        app.act(Action::Help).unwrap();
        assert!(app.popup.is_some());
        draw_terminal(&mut app, 120, 30);
        // Click at top-left corner (0, 0), which is outside the help popup
        app.mouse(MouseEventKind::Down(event::MouseButton::Left), 0, 0)
            .unwrap();
        assert!(app.popup.is_none());

        // 4. Header, panel, and transport lyrics buttons
        app.state.track = Some(track.clone());
        let terminal = draw_terminal(&mut app, 120, 30);
        let text = screen(&terminal);
        assert!(text.contains("歌词"));
        assert!(!app.full_lyrics);

        // Find transport lyrics button (at transport controls row y = 27)
        let transport_lyrics = app
            .hits
            .iter()
            .find(|h| matches!(h.action, Action::Lyrics) && h.rect.y == 27 && h.rect.width == 6)
            .cloned()
            .expect("transport lyrics button");
        click(&mut app, transport_lyrics.rect);
        assert!(app.full_lyrics);

        // In full lyrics view, both header and transport show close buttons
        let terminal_full = draw_terminal(&mut app, 120, 30);
        let text_full = screen(&terminal_full);
        assert!(text_full.contains("关闭"));

        // Click transport close button
        let transport_close = app
            .hits
            .iter()
            .find(|h| matches!(h.action, Action::Lyrics) && h.rect.y == 27 && h.rect.width == 6)
            .cloned()
            .expect("transport close button");
        click(&mut app, transport_close.rect);
        assert!(!app.full_lyrics);
    }
    #[test]
    fn repeated_queue_selection_and_compact_lyrics() {
        let (_root, mut app, _rx) = setup();
        let a = Track {
            id: "a".into(),
            title: "Track".into(),
            ..Default::default()
        };
        app.state.queue = vec![a.clone(), Track::default(), a.clone()];
        app.state.track = Some(a);
        app.state.index = 2;
        app.navigate(View::Queue).unwrap();
        app.selected = 2;
        app.reload().unwrap();
        assert_eq!(app.selected, 2);
        app.full_lyrics = true;
        app.state.lyrics = "[00:00.00]UniqueLine".into();
        for (w, h) in [(30, 16), (80, 24), (120, 32)] {
            let content = screen(&draw_terminal(&mut app, w, h));
            assert!(content.contains("UniqueLine"), "{content}");
        }
    }

    #[test]
    fn long_queue_keeps_absolute_mouse_targets() {
        let (_root, mut app, _rx) = setup();
        app.state.queue = (0..10000)
            .map(|i| Track {
                id: i.to_string(),
                title: format!("Item{i}"),
                ..Default::default()
            })
            .collect();
        app.navigate(View::Queue).unwrap();
        app.selected = 9999;
        for (w, h) in [(80, 24), (120, 32), (30, 16)] {
            assert!(screen(&draw_terminal(&mut app, w, h)).contains("Item9999"));
            let hit = app
                .hits
                .iter()
                .find(|hit| matches!(hit.action, Action::Select(9998)))
                .unwrap()
                .rect;
            click(&mut app, hit);
            assert_eq!(app.selected, 9998);
            app.selected = 9999;
        }
    }

    fn draw_terminal(
        app: &mut App,
        w: u16,
        h: u16,
    ) -> ratatui::Terminal<ratatui::backend::TestBackend> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        terminal
    }
    fn click(app: &mut App, rect: Rect) {
        app.mouse(
            MouseEventKind::Down(event::MouseButton::Left),
            rect.x + rect.width / 2,
            rect.y,
        )
        .unwrap();
    }
    fn screen(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .flat_map(|c| c.symbol().chars())
            .filter(|c| !c.is_whitespace())
            .collect()
    }
    #[test]
    fn display_width_truncation_and_sidebar_counts_stay_aligned() {
        assert_eq!(ellipsize_display("夜航", 4), "夜航");
        assert_eq!(ellipsize_display("夜航测试", 5), "夜航…");
        assert_eq!(ellipsize_display("东京之夜", 6), "东京…");
        assert_eq!(ellipsize_display("Night Drive", 8), "Night D…");
        assert_eq!(ellipsize_display("夜航", 1), "…");
        assert_eq!(ellipsize_display("夜航", 0), "");
        for sample in ["夜航", "东京之夜", "A Quiet Place", "Sunday Morning"] {
            for width in 1..12 {
                assert!(ellipsize_display(sample, width).width() <= width);
            }
        }

        let (_root, mut app, _rx) = setup();
        let track = Track {
            id: "align:1".into(),
            title: "夜航".into(),
            artist: "回声计划".into(),
            duration: 254.,
            ..Track::default()
        };
        app.store.favorite(&track).unwrap();
        app.store.collect("很长很长的歌单名称", &track).unwrap();
        app.reload().unwrap();
        let terminal = draw_terminal(&mut app, 123, 41);
        let entries = app.navigation_entries();
        assert!(entries.len() >= 5);
        let row_width = 18usize;
        for (index, (_, _, count, _)) in entries.iter().enumerate() {
            let Some(count) = count else {
                continue;
            };
            let y = 5 + index as u16;
            let row: String = (0..row_width)
                .map(|x| {
                    terminal
                        .backend()
                        .buffer()
                        .cell((2 + x as u16, y))
                        .unwrap()
                        .symbol()
                })
                .collect();
            let trimmed = row.trim_end();
            assert!(trimmed.ends_with(&count.to_string()), "{row:?}");
            // Wide glyphs occupy a trailing placeholder cell in TestBackend;
            // inspect the actual rightmost non-blank cell for alignment.
            let last = (0..row_width)
                .rev()
                .find(|x| {
                    !terminal
                        .backend()
                        .buffer()
                        .cell((2 + *x as u16, y))
                        .unwrap()
                        .symbol()
                        .trim()
                        .is_empty()
                })
                .unwrap();
            assert_eq!(last, row_width - 1, "count must touch right edge: {row:?}");
        }
        let long = terminal
            .backend()
            .buffer()
            .cell((2, 9))
            .unwrap()
            .symbol()
            .to_string();
        assert_eq!(long, "▸");
        let row: String = (0..row_width)
            .map(|x| {
                terminal
                    .backend()
                    .buffer()
                    .cell((2 + x as u16, 9))
                    .unwrap()
                    .symbol()
            })
            .collect();
        assert!(row.contains('…') && row.ends_with('1'), "{row:?}");
    }
    #[test]
    fn header_actions_and_transport_clusters_keep_stable_edges() {
        let (_root, mut app, _rx) = setup();
        app.state.track = Some(Track {
            id: "align:2".into(),
            title: "夜航".into(),
            artist: "回声计划".into(),
            duration: 254.,
            ..Track::default()
        });
        app.state.phase = "playing".into();
        let terminal = draw_terminal(&mut app, 120, 32);
        let header_positions = |hits: &[Hit]| -> Vec<(u16, u16)> {
            let mut rows: Vec<_> = hits
                .iter()
                .filter(|hit| hit.rect.y < 3)
                .map(|hit| (hit.rect.x, hit.rect.width))
                .collect();
            rows.sort();
            rows
        };
        let normal = header_positions(&app.hits);
        // Wide terminals also show quality and visualizer toggles.
        assert_eq!(normal.len(), 6);
        let mode = app
            .hits
            .iter()
            .find(|hit| matches!(hit.action, Action::Mode))
            .unwrap();
        let plus = app
            .hits
            .iter()
            .find(|hit| matches!(hit.action, Action::Volume(5)))
            .unwrap();
        assert_eq!((mode.rect.x, mode.rect.right()), (92, 106));
        assert_eq!(plus.rect.right(), 118);
        assert!(app.hits.iter().all(|hit| {
            hit.rect.is_empty()
                || !matches!(hit.action, Action::Volume(_))
                || hit.rect.right() <= 118
        }));
        drop(terminal);
        app.full_lyrics = true;
        let _ = draw_terminal(&mut app, 120, 32);
        assert_eq!(normal, header_positions(&app.hits));
    }
    #[test]
    fn download_buttons_submit_once_show_errors_and_open_the_acknowledged_job() {
        for (w, h) in [(120, 40), (80, 26), (30, 16)] {
            let (root, mut app, rx) = setup();
            let track = Track {
                id: "kuwo:123".into(),
                title: "Test song".into(),
                ..Track::default()
            };
            app.store.favorite(&track).unwrap();
            app.reload().unwrap();
            app.act(Action::Jobs).unwrap();
            let terminal = draw_terminal(&mut app, w, h);
            assert!(screen(&terminal).contains("暂无下载任务"));
            let create = app
                .hits
                .iter()
                .find(|hit| matches!(hit.action, Action::DownloadCurrent))
                .unwrap()
                .rect;
            click(&mut app, create);
            assert!(matches!(app.popup, Some(Popup::Download { .. })));
            if let Some(Popup::Download { directory, .. }) = &mut app.popup {
                *directory = root
                    .path()
                    .join("saved music")
                    .to_string_lossy()
                    .into_owned();
            }
            draw_terminal(&mut app, w, h);
            let quality = app
                .hits
                .iter()
                .find(|hit| matches!(hit.action, Action::DownloadField(1)))
                .unwrap()
                .rect;
            let original_quality = match &app.popup {
                Some(Popup::Download { quality, .. }) => *quality,
                _ => unreachable!(),
            };
            let selected_quality = (original_quality + 1) % QUALITIES.len();
            click(&mut app, quality);
            assert!(
                matches!(app.popup, Some(Popup::Download { quality, .. }) if quality == selected_quality)
            );
            let lyrics = app
                .hits
                .iter()
                .find(|hit| matches!(hit.action, Action::DownloadField(2)))
                .unwrap()
                .rect;
            click(&mut app, lyrics);
            let submit = app
                .hits
                .iter()
                .find(|hit| matches!(hit.action, Action::DownloadGo))
                .unwrap()
                .rect;
            assert!(submit.bottom() <= h && submit.right() <= w);
            click(&mut app, submit);
            click(&mut app, submit);
            let request = rx.try_recv().unwrap();
            assert!(rx.try_recv().is_err());
            assert_eq!(request.value["op"], "download");
            assert_eq!(request.value["track"]["id"], track.id);
            assert_eq!(request.value["quality"], QUALITIES[selected_quality]);
            assert_eq!(request.value["lyrics"], false);
            assert!(
                std::path::Path::new(request.value["directory"].as_str().unwrap()).is_absolute()
            );
            assert!(app.download_pending);
            assert!(matches!(app.popup, Some(Popup::Download { .. })));
            let serial = request.download_serial.unwrap();
            app.message(Message::Download(serial, Err("下载目录不可写".into())))
                .unwrap();
            assert!(!app.download_pending);
            assert!(matches!(app.popup, Some(Popup::Download { .. })));
            let terminal = draw_terminal(&mut app, w, h);
            assert!(screen(&terminal).contains("下载目录不可写"));
            click(&mut app, submit);
            let retry = rx.try_recv().unwrap();
            let state = Status {
                downloads: vec![crate::service::Job {
                    id: "d1".into(),
                    track,
                    phase: "queued".into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            app.message(Message::Download(
                retry.download_serial.unwrap(),
                Ok(Box::new(state)),
            ))
            .unwrap();
            assert!(matches!(app.popup, Some(Popup::Jobs(0))));
        }
    }
    #[test]
    fn download_keyboard_validation_and_job_controls_remain_visible() {
        let (_root, mut app, rx) = setup();
        app.act(Action::Download(Track {
            id: "kuwo:1".into(),
            ..Default::default()
        }))
        .unwrap();
        if let Some(Popup::Download { directory, .. }) = &mut app.popup {
            directory.clear();
        }
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert!(rx.try_recv().is_err());
        assert!(!app.download_error.is_empty());
        let terminal = draw_terminal(&mut app, 80, 26);
        assert!(screen(&terminal).contains("下载目录不能为空"));
        app.state.downloads = vec![crate::service::Job {
            id: "d1".into(),
            phase: "error".into(),
            ..Default::default()
        }];
        app.act(Action::Jobs).unwrap();
        draw_terminal(&mut app, 80, 26);
        let retry = app
            .hits
            .iter()
            .find(|hit| matches!(&hit.action, Action::Control(v) if v["op"] == "download_retry"))
            .unwrap()
            .rect;
        click(&mut app, retry);
        assert_eq!(rx.try_recv().unwrap().value["op"], "download_retry");
        assert!(matches!(app.popup, Some(Popup::Jobs(_))));
        app.notice("请先选择歌曲");
        let terminal = draw_terminal(&mut app, 80, 26);
        assert!(screen(&terminal).contains("请先选择歌曲"));
        app.act(Action::Download(Track {
            path: "C:/music/song.mp3".into(),
            ..Default::default()
        }))
        .unwrap();
        assert!(app.popup.is_none());
        assert!(app.toast.as_ref().unwrap().0.contains("已在本地"));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn late_download_acknowledgement_does_not_reopen_a_closed_dialog() {
        let (_root, mut app, rx) = setup();
        app.act(Action::Download(Track {
            id: "kuwo:1".into(),
            ..Default::default()
        }))
        .unwrap();
        app.act(Action::DownloadGo).unwrap();
        let request = rx.try_recv().unwrap();
        app.act(Action::Close).unwrap();
        app.message(Message::Download(
            request.download_serial.unwrap(),
            Ok(Box::new(Status::default())),
        ))
        .unwrap();
        assert!(app.popup.is_none());
        assert!(!app.download_pending);
    }
    #[test]
    fn vim_navigation_and_media_shortcuts() {
        let (_root, mut app, rx) = setup();
        for i in 1..=5 {
            let t = Track {
                id: format!("id-{i}"),
                title: format!("Title {i}"),
                ..Track::default()
            };
            app.store.favorite(&t).unwrap();
        }
        app.reload().unwrap();
        assert_eq!(app.rows.len(), 5);

        // j down, k up
        assert_eq!(app.selected, 0);
        app.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.selected, 1);
        app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.selected, 0);

        // G to bottom, g to top
        app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.selected, 4);
        app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.selected, 0);

        // [ prev, ] next
        app.key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE))
            .unwrap();
        let cmd = rx.try_recv().unwrap();
        assert_eq!(cmd.value["op"], "prev");

        app.key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE))
            .unwrap();
        let cmd = rx.try_recv().unwrap();
        assert_eq!(cmd.value["op"], "next");

        // Media keys: TrackPrevious, TrackNext, PlayPause
        app.key(KeyEvent::new(
            KeyCode::Media(MediaKeyCode::TrackPrevious),
            KeyModifiers::NONE,
        ))
        .unwrap();
        let cmd = rx.try_recv().unwrap();
        assert_eq!(cmd.value["op"], "prev");

        app.key(KeyEvent::new(
            KeyCode::Media(MediaKeyCode::TrackNext),
            KeyModifiers::NONE,
        ))
        .unwrap();
        let cmd = rx.try_recv().unwrap();
        assert_eq!(cmd.value["op"], "next");

        app.key(KeyEvent::new(
            KeyCode::Media(MediaKeyCode::PlayPause),
            KeyModifiers::NONE,
        ))
        .unwrap();
        let cmd = rx.try_recv().unwrap();
        assert_eq!(cmd.value["op"], "play");
    }
    #[test]
    fn async_save_and_export_results_restore_actionable_stages() {
        let (_root, mut app, _rx) = setup();
        let pending = std::sync::Arc::new(crate::playlists::Playlist {
            name: "待保存".into(),
            ..Default::default()
        });
        app.popup = Some(Popup::Transfer(transfer::Dialog {
            export: None,
            stage: transfer::Stage::Preview(pending.clone()),
            ..transfer::Dialog::default()
        }));
        let serial = app.transfer_serial;
        app.message(Message::Transfer(
            serial,
            transfer::Update::Saved(Err("磁盘空间不足".into()), pending),
        ))
        .unwrap();
        assert!(matches!(
            &app.popup,
            Some(Popup::Transfer(dialog))
                if dialog.error.contains("磁盘空间不足")
                    && matches!(dialog.stage, transfer::Stage::Preview(_))
        ));

        app.open_transfer(Some("测试歌单".into()));
        if let Some(Popup::Transfer(dialog)) = &mut app.popup {
            dialog.stage = transfer::Stage::Working("正在导出歌单…".into());
            dialog.path = "export.json".into();
        }
        let serial = app.transfer_serial;
        // Esc cannot abandon a save/export after its write has started.
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        assert!(app.popup.is_some());
        app.message(Message::Transfer(
            serial,
            transfer::Update::Exported(Err("目标目录不可写".into())),
        ))
        .unwrap();
        assert!(matches!(
            &app.popup,
            Some(Popup::Transfer(dialog))
                if dialog.error.contains("目标目录不可写")
                    && matches!(dialog.stage, transfer::Stage::Input)
        ));
    }

    #[test]
    fn transfer_mouse_preview_cancel_and_commit_use_the_real_worker() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("import.csv");
        std::fs::write(&path, "title,artist,platform,trackId\n歌曲,歌手,wy,123\n").unwrap();
        let (tx, _rx) = mpsc::channel();
        let (events, messages) = mpsc::channel();
        let mut app = App::new(
            Paths {
                home: root.path().into(),
                runtime: root.path().join("run"),
            },
            tx,
            events,
        )
        .unwrap();
        app.key(KeyEvent::new(KeyCode::Char('I'), KeyModifiers::SHIFT))
            .unwrap();
        if let Some(Popup::Transfer(dialog)) = &mut app.popup {
            dialog.path = path.to_string_lossy().into();
            dialog.name = "导入测试".into();
            dialog.offline = true;
        } else {
            panic!("import dialog missing");
        }
        // B is text in the path field, while F12 still enters the privacy view.
        app.key(KeyEvent::new(KeyCode::Char('B'), KeyModifiers::SHIFT))
            .unwrap();
        assert!(!app.boss_mode);
        if let Some(Popup::Transfer(dialog)) = &mut app.popup {
            assert!(dialog.path.ends_with('B'));
            dialog.path.pop();
        }
        draw_terminal(&mut app, 100, 30);
        let submit = app
            .hits
            .iter()
            .find(|h| matches!(h.action, Action::TransferGo))
            .unwrap()
            .rect;
        click(&mut app, submit);
        while !matches!(&app.popup,Some(Popup::Transfer(d)) if matches!(d.stage,transfer::Stage::Preview(_)))
        {
            app.message(messages.recv_timeout(Duration::from_secs(5)).unwrap())
                .unwrap();
        }
        assert!(app.store.folders().unwrap().is_empty());
        draw_terminal(&mut app, 100, 30);
        let confirm = app
            .hits
            .iter()
            .find(|h| matches!(h.action, Action::TransferGo))
            .unwrap()
            .rect;
        click(&mut app, confirm);
        assert!(matches!(
            &app.popup,
            Some(Popup::Transfer(dialog)) if matches!(dialog.stage, transfer::Stage::Working(_))
        ));
        while app.pending_entries != 1 || app.popup.is_some() {
            app.message(messages.recv_timeout(Duration::from_secs(5)).unwrap())
                .unwrap();
        }
        assert_eq!(app.pending_entries, 1);
        assert_eq!(
            crate::playlists::stored(&app.store, "导入测试")
                .unwrap()
                .entries
                .len(),
            1
        );
        let screen_text = screen(&draw_terminal(&mut app, 100, 30));
        assert!(screen_text.contains("待匹配"));
        app.key(KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT))
            .unwrap();
        let exported = root.path().join("export.json");
        if let Some(Popup::Transfer(dialog)) = &mut app.popup {
            dialog.path = exported.to_string_lossy().into();
        }
        draw_terminal(&mut app, 100, 30);
        let export = app
            .hits
            .iter()
            .find(|h| matches!(h.action, Action::TransferGo))
            .unwrap()
            .rect;
        click(&mut app, export);
        while app.popup.is_some() {
            app.message(messages.recv_timeout(Duration::from_secs(5)).unwrap())
                .unwrap();
        }
        assert_eq!(
            crate::playlists::read(&exported, "artist-title").unwrap()[0]
                .entries
                .len(),
            1
        );
        app.open_transfer(None);
        let serial = app.transfer_serial;
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        app.message(Message::Transfer(
            serial,
            transfer::Update::Resolved(Ok(crate::playlists::Playlist::default())),
        ))
        .unwrap();
        assert!(app.popup.is_none());
        assert_eq!(app.store.folders().unwrap().len(), 1);
    }
    #[test]
    fn transfer_selects_backups_beyond_255_and_renders_small_terminals() {
        let (_root, mut app, _rx) = setup();
        app.open_transfer(None);
        let lists = (0..300)
            .map(|i| crate::playlists::Playlist {
                name: format!("list{i}"),
                ..Default::default()
            })
            .collect();
        app.transfer_update(app.transfer_serial, transfer::Update::Parsed(Ok(lists)))
            .unwrap();
        for _ in 0..299 {
            app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
                .unwrap();
        }
        assert!(matches!(&app.popup,Some(Popup::Transfer(d)) if d.selected==299));
        for (w, h) in [(120, 40), (80, 26), (60, 24), (30, 10), (10, 4)] {
            draw_terminal(&mut app, w, h);
        }
        app.open_transfer(None);
        for (w, h) in [(120, 40), (80, 26), (60, 24), (30, 10), (10, 4)] {
            draw_terminal(&mut app, w, h);
        }
    }
    #[test]
    fn boss_workspace_is_fictional_at_every_size() {
        let (_root, mut app, _rx) = setup();
        app.boss_mode = true;
        app.state.track = Some(Track {
            title: "PRIVATE_SONG_SENTINEL".into(),
            path: "/Users/pyu/private/music.mp3".into(),
            ..Default::default()
        });
        app.query = "PRIVATE_QUERY_SENTINEL".into();
        for (w, h) in [(140, 48), (100, 30), (80, 24), (30, 10), (10, 3)] {
            let rendered = screen(&draw_terminal(&mut app, w, h));
            for private in [
                "pyu",
                "PRIVATE_SONG_SENTINEL",
                "PRIVATE_QUERY_SENTINEL",
                "wocli/music",
            ] {
                assert!(!rendered.contains(private), "leaked {private}");
            }
            if w >= 80 {
                assert!(rendered.contains("ATLAS"));
                assert!(rendered.contains("AtomicU64"));
            }
            if w >= 100 {
                assert!(rendered.contains("Quorum"));
                assert!(rendered.contains("build-node-07") || cfg!(windows));
            }
        }
        // This module cannot reach real machine or player state at all.
        let source = include_str!("tui_camouflage.rs");
        for forbidden in [
            "std::env",
            "var_os(",
            "current_dir(",
            "USERNAME",
            "HOSTNAME",
            "USERPROFILE",
        ] {
            assert!(!source.contains(forbidden));
        }
    }
    #[test]
    fn boss_mode_camouflage_and_toggle() {
        let (_root, mut app, rx) = setup();
        assert!(!app.boss_mode);

        // Press Shift+B ('B') to activate Boss Mode
        app.key(KeyEvent::new(KeyCode::Char('B'), KeyModifiers::SHIFT))
            .unwrap();
        assert!(app.boss_mode);
        let cmd = rx.try_recv().unwrap();
        assert_eq!(cmd.value["op"], "boss");
        assert_eq!(cmd.value["active"], true);

        // Fictional engineering view retains build output below the source editor.
        let terminal = draw_terminal(&mut app, 100, 30);
        let s = screen(&terminal);
        assert!(s.contains("cargotest"));
        assert!(s.contains("Compiling"));
        assert!(s.contains("testresult:ok"));
        assert!(!s.contains("wocli/music"));

        // Random keys are ignored in boss mode
        app.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE))
            .unwrap();
        assert!(rx.try_recv().is_err());
        assert!(app.boss_mode);

        // Esc restores player UI and exits boss mode
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        assert!(!app.boss_mode);
        let cmd = rx.try_recv().unwrap();
        assert_eq!(cmd.value["op"], "boss");
        assert_eq!(cmd.value["active"], false);

        // Press Ctrl+B to activate Boss Mode again
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL))
            .unwrap();
        assert!(app.boss_mode);
        let cmd = rx.try_recv().unwrap();
        assert_eq!(cmd.value["op"], "boss");
        assert_eq!(cmd.value["active"], true);

        // Press 'b' to restore
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE))
            .unwrap();
        assert!(!app.boss_mode);
        let cmd = rx.try_recv().unwrap();
        assert_eq!(cmd.value["op"], "boss");
        assert_eq!(cmd.value["active"], false);
    }

    #[test]
    fn boss_pending_ignores_stale_polls_and_acknowledgements() {
        let (_root, mut app, rx) = setup();
        app.key(KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE))
            .unwrap();
        let enter = rx.try_recv().unwrap().boss_serial.unwrap();
        app.message(Message::State(Box::default())).unwrap();
        assert!(
            app.boss_mode,
            "an earlier status response must not expose the player"
        );
        app.key(KeyEvent::new_with_kind(
            KeyCode::F(12),
            KeyModifiers::NONE,
            event::KeyEventKind::Repeat,
        ))
        .unwrap();
        assert!(rx.try_recv().is_err());
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        let exit = rx.try_recv().unwrap().boss_serial.unwrap();
        app.message(Message::Boss(
            enter,
            Ok(Box::new(Status {
                boss: true,
                ..Status::default()
            })),
        ))
        .unwrap();
        assert!(
            !app.boss_mode,
            "late enter acknowledgement must not undo exit"
        );
        app.message(Message::Boss(exit, Ok(Box::default())))
            .unwrap();
        assert!(!app.boss_pending);
        app.key(KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE))
            .unwrap();
        let failed = rx.try_recv().unwrap().boss_serial.unwrap();
        app.message(Message::Boss(failed, Err("测试连接失败".into())))
            .unwrap();
        assert!(!app.boss_mode);
        assert!(app.toast.as_ref().unwrap().0.contains("测试连接失败"));
    }
    #[test]
    fn boss_keeps_typing_b_but_f12_always_works_and_mouse_is_ignored() {
        let (_root, mut app, rx) = setup();
        app.editing = true;
        app.key(KeyEvent::new(KeyCode::Char('B'), KeyModifiers::SHIFT))
            .unwrap();
        assert_eq!(app.query, "B");
        assert!(!app.boss_mode);
        app.key(KeyEvent::new(KeyCode::F(12), KeyModifiers::NONE))
            .unwrap();
        rx.try_recv().unwrap();
        app.mouse(MouseEventKind::Down(event::MouseButton::Left), 10, 10)
            .unwrap();
        assert!(rx.try_recv().is_err());
        assert!(app.boss_mode);
    }

    #[test]
    fn theme_selection_menu_and_switching() {
        let (_root, mut app, _rx) = setup();
        assert_eq!(app.theme_id, "default");
        assert_ne!(app.theme.bg, Color::Reset);

        // Press 't' to open theme menu
        app.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE))
            .unwrap();
        assert!(matches!(app.popup, Some(Popup::Menu(_))));
        if let Some(Popup::Menu(menu)) = &app.popup {
            assert!(menu.title.contains("主题"));
            assert!(menu
                .items
                .iter()
                .any(|(name, _)| name.contains("Catppuccin")));
            assert!(menu.items.iter().any(|(name, _)| name.contains("透明")));
        }

        // Switch to transparent theme
        app.act(Action::ThemeSelect("transparent".into())).unwrap();
        assert_eq!(app.theme_id, "transparent");
        assert_eq!(app.theme.bg, Color::Reset);
        assert_eq!(app.theme.fg, Color::Reset);
        assert!(app.toast.as_ref().unwrap().0.contains("透明"));

        // Switch to catppuccin
        app.act(Action::ThemeSelect("catppuccin".into())).unwrap();
        assert_eq!(app.theme_id, "catppuccin");
        assert_eq!(app.theme.bg, Color::Rgb(30, 30, 46));

        // State message updates theme dynamically
        app.message(Message::State(Box::new(Status {
            theme: "nord".into(),
            ..Status::default()
        })))
        .unwrap();
        assert_eq!(app.theme_id, "nord");
        assert_eq!(app.theme.bg, Color::Rgb(46, 52, 64));
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(cancel) = &self.transfer_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}
