use crate::model::{Error, Result, Settings, Track, MODES, QUALITIES};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
    pub runtime: PathBuf,
}
impl Paths {
    pub fn discover() -> Result<Self> {
        Self::discover_opt(None)
    }

    pub fn discover_opt(override_home: Option<&str>) -> Result<Self> {
        let home = if let Some(value) = override_home {
            PathBuf::from(value)
        } else if let Some(value) = env::var_os("WOCLI_HOME") {
            PathBuf::from(value)
        } else {
            #[cfg(windows)]
            {
                let config = env::var_os("APPDATA")
                    .map(PathBuf::from)
                    .or_else(|| {
                        env::var_os("USERPROFILE").map(|v| PathBuf::from(v).join(".config"))
                    })
                    .ok_or_else(|| Error::new("无法确定配置目录，请设置 WOCLI_HOME"))?;
                config.join("wocli-music")
            }
            #[cfg(not(windows))]
            {
                let config = env::var_os("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .or_else(|| env::var_os("HOME").map(|v| PathBuf::from(v).join(".config")))
                    .ok_or_else(|| Error::new("无法确定配置目录，请设置 WOCLI_HOME"))?;
                config.join("wocli-music")
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&home)?;
        }
        #[cfg(not(unix))]
        fs::create_dir_all(&home)?;
        let home = fs::canonicalize(&home).unwrap_or(home);
        let tag = format!("{:x}", Sha256::digest(home.to_string_lossy().as_bytes()));
        let runtime = if let Some(value) = env::var_os("WOCLI_RUNTIME_DIR") {
            PathBuf::from(value)
        } else {
            #[cfg(windows)]
            {
                let base = env::var_os("LOCALAPPDATA")
                    .map(PathBuf::from)
                    .unwrap_or_else(env::temp_dir);
                base.join("wocli-music").join("run").join(&tag[..12])
            }
            #[cfg(not(windows))]
            {
                let uid = unsafe { libc::getuid() };
                if let Some(value) = env::var_os("XDG_RUNTIME_DIR") {
                    PathBuf::from(value).join(format!("wocli-rust-{}", &tag[..12]))
                } else {
                    PathBuf::from(format!("/tmp/wocli-rust-{uid}-{}", &tag[..12]))
                }
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let uid = unsafe { libc::getuid() };
            if let Ok(meta) = fs::symlink_metadata(&runtime) {
                if meta.file_type().is_symlink() || meta.uid() != uid {
                    return Err(Error::new("运行目录不属于当前用户"));
                }
            }
            fs::create_dir_all(&runtime)?;
            let _ = fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700));
        }
        #[cfg(not(unix))]
        {
            fs::create_dir_all(&runtime)?;
        }
        Ok(Self { home, runtime })
    }
    pub fn socket(&self) -> PathBuf {
        #[cfg(windows)]
        {
            self.runtime.join("control.endpoint")
        }
        #[cfg(not(windows))]
        {
            self.runtime.join("control.sock")
        }
    }
    pub fn settings(&self) -> Result<Settings> {
        let path = self.home.join("settings.json");
        let settings: Settings = if path.exists() {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            Settings::default()
        };
        Self::validate(&settings)?;
        Ok(settings)
    }
    pub fn validate(settings: &Settings) -> Result<()> {
        if settings.volume > 100
            || !MODES.contains(&settings.mode.as_str())
            || !QUALITIES.contains(&settings.quality.as_str())
            || settings.lyric_offset.unsigned_abs() > 60_000
            || (!settings.theme.is_empty() && !crate::theme::Theme::is_valid(&settings.theme))
        {
            return Err(Error::new("音量、播放方式、音质、主题或歌词偏移无效"));
        }
        Ok(())
    }
    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        Self::validate(settings)?;
        let temporary = self
            .home
            .join(format!(".settings-{}.tmp", std::process::id()));
        fs::write(&temporary, serde_json::to_vec_pretty(settings)?)?;
        fs::rename(temporary, self.home.join("settings.json"))?;
        Ok(())
    }
}
pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub struct Store {
    pub db: Connection,
}
impl Store {
    pub fn open(paths: &Paths) -> Result<Self> {
        let db = Connection::open(paths.home.join("library.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(10))?;
        // WAL + NORMAL is durable across process crashes and keeps the library
        // consistent after power loss while avoiding an fsync per cursor write.
        // The page cache and mmap let SQLite's native C core serve repeated
        // search/status lookups without round-tripping through the OS each time.
        db.execute_batch("PRAGMA journal_mode=WAL;
            PRAGMA synchronous=NORMAL;
            PRAGMA temp_store=MEMORY;
            PRAGMA cache_size=-16384;
            PRAGMA mmap_size=268435456;
            CREATE TABLE IF NOT EXISTS tracks (id TEXT PRIMARY KEY, data TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS favorites (id TEXT PRIMARY KEY, added REAL NOT NULL);
            CREATE TABLE IF NOT EXISTS history (seq INTEGER PRIMARY KEY, id TEXT, played REAL);
            CREATE TABLE IF NOT EXISTS playlists (name TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS members (name TEXT,id TEXT,position INTEGER,PRIMARY KEY(name,id));
            CREATE TABLE IF NOT EXISTS state (key TEXT PRIMARY KEY,data TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS lyrics (id TEXT PRIMARY KEY,text TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS playlist_imports (name TEXT PRIMARY KEY,data TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS playlist_backups (id INTEGER PRIMARY KEY,name TEXT NOT NULL,data TEXT NOT NULL,created REAL NOT NULL);
            CREATE TABLE IF NOT EXISTS track_search (id TEXT PRIMARY KEY,title TEXT NOT NULL,artist TEXT NOT NULL,search_text TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS idx_history_id_played ON history(id, played);
            CREATE INDEX IF NOT EXISTS idx_favorites_added ON favorites(added);
            CREATE INDEX IF NOT EXISTS idx_members_name_position ON members(name, position);")?;
        let has_fts: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tracks_fts')",
            [],
            |row| row.get(0),
        )?;
        if !has_fts {
            // One-time migration of pre-0.4.19 libraries. Keeping the
            // materialized search row separate preserves the public two-column
            // tracks schema used by existing tooling and older binaries.
            db.execute_batch(
                "INSERT OR IGNORE INTO track_search(id,title,artist,search_text)
                 SELECT id,
                        COALESCE(json_extract(data,'$.title'),''),
                        COALESCE(json_extract(data,'$.artist'),''),
                        lower(COALESCE(json_extract(data,'$.title'),'') || ' ' || COALESCE(json_extract(data,'$.artist'),''))
                 FROM tracks;
                 CREATE VIRTUAL TABLE tracks_fts USING fts5(search_text, content='track_search', content_rowid='rowid', tokenize='trigram');
                 CREATE TRIGGER tracks_fts_ai AFTER INSERT ON track_search BEGIN
                   INSERT INTO tracks_fts(rowid,search_text) VALUES(new.rowid,new.search_text);
                 END;
                 CREATE TRIGGER tracks_fts_ad AFTER DELETE ON track_search BEGIN
                   INSERT INTO tracks_fts(tracks_fts,rowid,search_text) VALUES('delete',old.rowid,old.search_text);
                 END;
                 CREATE TRIGGER tracks_search_ai AFTER INSERT ON tracks BEGIN
                   INSERT INTO track_search(id,title,artist,search_text)
                   VALUES(new.id,
                          COALESCE(json_extract(new.data,'$.title'),''),
                          COALESCE(json_extract(new.data,'$.artist'),''),
                          lower(COALESCE(json_extract(new.data,'$.title'),'') || ' ' || COALESCE(json_extract(new.data,'$.artist'),'')));
                 END;
                 CREATE TRIGGER tracks_search_ad AFTER DELETE ON tracks BEGIN
                   DELETE FROM track_search WHERE id=old.id;
                 END;
                 INSERT INTO tracks_fts(tracks_fts) VALUES('rebuild');",
            )?;
        }
        Ok(Self { db })
    }
    pub fn search_local(
        &self,
        keyword: &str,
        page: usize,
        limit: usize,
    ) -> Result<(usize, Vec<Track>)> {
        let keyword = keyword.to_lowercase();
        // Trigram FTS covers normal length queries (including CJK); one- or
        // two-character queries still use the materialized column directly.
        if keyword.chars().count() >= 3 {
            let query = format!("\"{}\"", keyword.replace('"', "\"\""));
            let total: i64 = self.db.query_row(
                "SELECT count(*) FROM tracks_fts WHERE tracks_fts MATCH ?1",
                [&query],
                |row| row.get(0),
            )?;
            let total = total.max(0) as usize;
            let offset = page.saturating_mul(limit).min(total);
            let rows = self.tracks(
                "SELECT t.data FROM tracks_fts
                 JOIN track_search s ON s.rowid=tracks_fts.rowid
                 JOIN tracks t ON t.id=s.id
                 WHERE tracks_fts MATCH ?1 ORDER BY s.rowid DESC LIMIT ?2 OFFSET ?3",
                &[&query, &limit, &offset],
            )?;
            return Ok((total, rows));
        }
        let filter =
            "FROM track_search s JOIN tracks t ON t.id=s.id WHERE instr(s.search_text,?1) > 0";
        let total = self
            .db
            .query_row(&format!("SELECT count(*) {filter}"), [&keyword], |row| {
                row.get(0)
            })?;
        let offset = page.saturating_mul(limit).min(total);
        let rows = self.tracks(
            &format!("SELECT t.data {filter} ORDER BY s.rowid DESC LIMIT ?2 OFFSET ?3"),
            &[&keyword, &limit, &offset],
        )?;
        Ok((total, rows))
    }
    pub fn remember(&self, tracks: &[Track]) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        for track in tracks {
            // DELETE + INSERT refreshes the search/FTS rows through triggers
            // and preserves the historical "recently remembered first" order.
            tx.execute("DELETE FROM tracks WHERE id=?", [&track.id])?;
            tx.execute(
                "INSERT INTO tracks VALUES (?,?)",
                params![track.id, serde_json::to_string(track)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn track(&self, id: &str) -> Result<Option<Track>> {
        let raw: Option<String> = self
            .db
            .query_row("SELECT data FROM tracks WHERE id=?", [id], |r| r.get(0))
            .optional()?;
        raw.map(|v| serde_json::from_str(&v).map_err(Into::into))
            .transpose()
    }
    pub fn save<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO state VALUES (?,?)",
            params![key, serde_json::to_string(value)?],
        )?;
        Ok(())
    }
    pub fn load<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let raw: Option<String> = self
            .db
            .query_row("SELECT data FROM state WHERE key=?", [key], |r| r.get(0))
            .optional()?;
        raw.map(|v| serde_json::from_str(&v).map_err(Into::into))
            .transpose()
    }
    /// Load the queue from the split v0.4.19 layout, falling back to the
    /// monolithic v0.4.18 `queue` value for an uninterrupted upgrade.
    pub fn load_queue(&self) -> Result<(Vec<Track>, i64)> {
        let legacy = self.load::<Value>("queue")?;
        let tracks = match self.load::<Vec<Track>>("queue.tracks")? {
            Some(tracks) => tracks,
            None => legacy
                .as_ref()
                .and_then(|value| serde_json::from_value(value["tracks"].clone()).ok())
                .unwrap_or_default(),
        };
        let index = self
            .load::<i64>("queue.index")?
            .or_else(|| legacy.as_ref().and_then(|value| value["index"].as_i64()))
            .unwrap_or(0);
        Ok((tracks, index))
    }
    pub fn save_queue(&self, tracks: &[Track], index: usize) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO state VALUES ('queue.tracks',?)",
            params![serde_json::to_string(tracks)?],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO state VALUES ('queue.index',?)",
            params![serde_json::to_string(&(index as i64))?],
        )?;
        tx.execute("DELETE FROM state WHERE key='queue'", [])?;
        tx.commit()?;
        Ok(())
    }
    pub fn save_queue_index(&self, index: usize) -> Result<()> {
        self.save("queue.index", &(index as i64))
    }
    fn tracks(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Track>> {
        let mut stmt = self.db.prepare(sql)?;
        let rows = stmt.query_map(args, |r| r.get::<_, String>(0))?;
        rows.map(|v| Ok(serde_json::from_str(&v?)?)).collect()
    }
    pub fn known_tracks(&self) -> Result<Vec<Track>> {
        self.tracks("SELECT data FROM tracks", &[])
    }
    pub fn favorites(&self) -> Result<Vec<Track>> {
        self.tracks(
            "SELECT t.data FROM favorites f JOIN tracks t ON f.id=t.id ORDER BY f.added DESC",
            &[],
        )
    }
    pub fn history(&self) -> Result<Vec<Track>> {
        self.tracks("SELECT t.data FROM history h JOIN tracks t ON h.id=t.id GROUP BY h.id ORDER BY MAX(h.played) DESC LIMIT 100", &[])
    }
    pub fn is_favorite(&self, id: &str) -> bool {
        self.db
            .query_row("SELECT 1 FROM favorites WHERE id=?", [id], |_| Ok(()))
            .optional()
            .ok()
            .flatten()
            .is_some()
    }
    pub fn favorite(&self, track: &Track) -> Result<bool> {
        self.remember(std::slice::from_ref(track))?;
        let liked = self.is_favorite(&track.id);
        if liked {
            self.db
                .execute("DELETE FROM favorites WHERE id=?", [&track.id])?;
        } else {
            self.db.execute(
                "INSERT OR IGNORE INTO favorites VALUES (?,?)",
                params![track.id, now()],
            )?;
        }
        Ok(!liked)
    }
    pub fn set_favorite(&self, track: &Track, liked: bool) -> Result<()> {
        self.remember(std::slice::from_ref(track))?;
        if liked {
            self.db.execute(
                "INSERT OR IGNORE INTO favorites VALUES (?,?)",
                params![track.id, now()],
            )?;
        } else {
            self.db
                .execute("DELETE FROM favorites WHERE id=?", [&track.id])?;
        }
        Ok(())
    }
    pub fn played(&self, track: &Track) -> Result<()> {
        self.remember(std::slice::from_ref(track))?;
        self.db.execute(
            "INSERT INTO history(id,played) VALUES (?,?)",
            params![track.id, now()],
        )?;
        self.db.execute("DELETE FROM history WHERE seq NOT IN (SELECT seq FROM history ORDER BY seq DESC LIMIT 1000)", [])?;
        Ok(())
    }
    pub fn folders(&self) -> Result<Vec<(String, usize)>> {
        let mut stmt = self.db.prepare("SELECT p.name,COUNT(m.id) FROM playlists p LEFT JOIN members m ON p.name=m.name GROUP BY p.name ORDER BY p.name")?;
        let values = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(values)
    }
    pub fn create_folder(&self, name: &str) -> Result<()> {
        if name.trim().is_empty() || name.chars().count() > 100 {
            return Err(Error::new("收藏夹名称应为 1–100 字"));
        }
        self.db
            .execute("INSERT OR IGNORE INTO playlists VALUES (?)", [name])?;
        Ok(())
    }
    pub fn folder(&self, name: &str) -> Result<Vec<Track>> {
        if !self.folders()?.iter().any(|(v, _)| v == name) {
            return Err(Error::new("找不到收藏夹"));
        }
        self.tracks("SELECT t.data FROM members m JOIN tracks t ON m.id=t.id WHERE m.name=? ORDER BY m.position", &[&name])
    }
    pub fn collect(&self, name: &str, track: &Track) -> Result<()> {
        self.create_folder(name)?;
        self.remember(std::slice::from_ref(track))?;
        self.db.execute("INSERT OR IGNORE INTO members VALUES (?,?,(SELECT COALESCE(MAX(position),0)+1 FROM members WHERE name=?))", params![name, track.id, name])?;
        Ok(())
    }
    pub fn remove(&self, name: &str, id: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM members WHERE name=? AND id=?", [name, id])?;
        Ok(())
    }
    pub fn rename(&self, old: &str, new: &str) -> Result<()> {
        self.folder(old)?;
        if old == new {
            return Ok(());
        }
        if self.folders()?.iter().any(|(v, _)| v == new) {
            return Err(Error::new("已存在同名收藏夹"));
        }
        let tx = self.db.unchecked_transaction()?;
        self.create_folder(new)?;
        tx.execute("UPDATE members SET name=? WHERE name=?", [new, old])?;
        tx.execute(
            "UPDATE playlist_imports SET name=? WHERE name=?",
            [new, old],
        )?;
        tx.execute(
            "UPDATE playlist_backups SET name=? WHERE name=?",
            [new, old],
        )?;
        tx.execute("DELETE FROM playlists WHERE name=?", [old])?;
        tx.commit()?;
        Ok(())
    }
    pub fn delete(&self, name: &str) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute("DELETE FROM members WHERE name=?", [name])?;
        tx.execute("DELETE FROM playlist_imports WHERE name=?", [name])?;
        tx.execute("DELETE FROM playlists WHERE name=?", [name])?;
        tx.commit()?;
        Ok(())
    }
    pub fn lyric(&self, id: &str) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT text FROM lyrics WHERE id=?", [id], |r| r.get(0))
            .optional()?
            .unwrap_or_default())
    }
    pub fn save_lyric(&self, id: &str, text: &str) -> Result<()> {
        self.db
            .execute("INSERT OR REPLACE INTO lyrics VALUES (?,?)", [id, text])?;
        Ok(())
    }
}

#[cfg(test)]
mod optimization_tests {
    use super::*;
    fn track(id: &str, title: &str, artist: &str) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            ..Track::default()
        }
    }
    #[test]
    fn materialized_and_trigram_search_migrate_and_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("data");
        fs::create_dir_all(&home).unwrap();
        let paths = Paths {
            home: home.clone(),
            runtime: dir.path().join("run"),
        };
        // Simulate a v0.4.18 library: only id/data existed before opening.
        let legacy = Connection::open(home.join("library.sqlite3")).unwrap();
        legacy
            .execute_batch("CREATE TABLE tracks (id TEXT PRIMARY KEY, data TEXT NOT NULL);")
            .unwrap();
        let old = track("kuwo:1", "Night 旅程测试", "Example Artist");
        legacy
            .execute(
                "INSERT INTO tracks VALUES (?,?)",
                params![old.id, serde_json::to_string(&old).unwrap()],
            )
            .unwrap();
        drop(legacy);
        let store = Store::open(&paths).unwrap();
        let (total, found) = store.search_local("旅程测", 0, 20).unwrap();
        assert_eq!((total, found.len()), (1, 1));
        assert_eq!(found[0].id, "kuwo:1");
        assert_eq!(store.search_local("example", 0, 20).unwrap().0, 1);
        // Short queries use the materialized column fallback.
        assert_eq!(store.search_local("旅", 0, 20).unwrap().0, 1);
        let newer = track("kuwo:2", "新的歌曲", "歌手");
        let renamed = track("kuwo:1", "已改名", "新歌手");
        store.remember(&[newer, renamed]).unwrap();
        let (_, found) = store.search_local("已改", 0, 20).unwrap();
        assert_eq!(found[0].title, "已改名");
        assert_eq!(store.search_local("night", 0, 20).unwrap().0, 0);
    }
    #[test]
    fn queue_split_roundtrips_and_reads_legacy_monolith() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().join("data"),
            runtime: dir.path().join("run"),
        };
        fs::create_dir_all(&paths.home).unwrap();
        let store = Store::open(&paths).unwrap();
        let tracks = vec![track("a", "A", ""), track("b", "B", "")];
        store
            .save("queue", &serde_json::json!({"tracks":tracks,"index":1}))
            .unwrap();
        assert_eq!(store.load_queue().unwrap().0.len(), 2);
        assert_eq!(store.load_queue().unwrap().1, 1);
        store.save_queue_index(0).unwrap();
        assert_eq!(store.load_queue().unwrap().1, 0);
        store.save_queue(&tracks[..1], 0).unwrap();
        assert!(store.load::<Value>("queue").unwrap().is_none());
        assert_eq!(store.load_queue().unwrap().0[0].id, "a");
    }
}
