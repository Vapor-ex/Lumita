//! The library (design §6, §7; 0.2 basic form, decision 35): sources, an SQLite index of every
//! photo and video in them, 256 px thumbnails in pack files, and change detection (a quick
//! re-check on launch and live watching while open).
//!
//! One background thread owns the writing connection: it scans sources, indexes what is new or
//! changed (newest first) and writes thumbnails; the viewer reads through its own connection
//! (WAL), so it never waits. Files are keyed by volume and NTFS file ID, so renames and moves
//! within a volume keep their asset (and their favorite mark). Cloud files that are not on this
//! PC are never read: their thumbnail comes from the shell.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

/// Thumbnail size: the shorter side, in pixels, so a thumbnail cropped to a square tile stays
/// sharp up to tiles this big.
pub const THUMB: u32 = 384;
/// Index format: raise to re-index everything (new metadata, new thumbnail size).
// 2: thumbnails 384 px on the shorter side (were 256 px on the longer side).
const INDEX_VERSION: i64 = 2;
/// Decoder fixes: raise to give files whose thumbnail could not be made another try, once.
/// Kept in the database's `user_version`.
// 1: embedded color profiles that Windows rejects no longer stop a decode.
const DECODER_REVISION: i64 = 1;
/// Removed files stay in the index this long (design §6.5).
const KEEP_REMOVED: i64 = 30 * 24 * 3600;
/// Pack numbers of this index version start here (older versions' packs are deleted once
/// everything has been redone).
const PACK_BASE: u32 = INDEX_VERSION as u32 * 1000;
/// A pack file is closed and a new one started at this size.
const PACK_LIMIT: u64 = 256 * 1024 * 1024;

const PHOTO_EXT: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "tif", "tiff", "webp", "heic", "heif",
    "hif", "avif",
];
const VIDEO_EXT: &[&str] = &["mp4", "mov", "m4v"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Photo = 0,
    Video = 1,
}

/// What the library shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Collection {
    All,
    Videos,
    Favorites,
    /// The photos directly in one folder.
    Folder(PathBuf),
    /// An album, by id.
    Album(i64),
}

/// An album, as the side panel lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Album {
    pub id: i64,
    pub name: String,
    /// Photos and videos in it (removed files not counted).
    pub count: u64,
}

/// One photo or video, as the grid needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct Tile {
    pub id: i64,
    /// When it was taken, in local time as seconds since 1970 (see [`civil`]).
    pub taken: i64,
    /// Size as displayed (after orientation); 0 until indexed.
    pub width: u32,
    pub height: u32,
    pub kind: Kind,
    /// Average color (0xRRGGBB), drawn until the thumbnail arrives.
    pub color: Option<u32>,
    /// Where the thumbnail is: pack number, offset, length.
    pub thumb: Option<(u32, u64, u32)>,
    pub path: PathBuf,
    /// Videos: length in seconds.
    pub duration: Option<f64>,
}

/// What a scan or the indexer reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub total: u64,
    pub indexed: u64,
    pub scanning: bool,
}

enum Job {
    SetSources(Vec<PathBuf>),
    Rescan,
    /// Thumbnails that failed to decode: index these again.
    Reindex(Vec<i64>),
    Favorite(i64, bool),
    NewAlbum(String, Vec<i64>),
    AddToAlbum(i64, Vec<i64>),
    RemoveFromAlbum(i64, Vec<i64>),
    RenameAlbum(i64, String),
    DeleteAlbum(i64),
    Quit,
}

/// The library as the viewer uses it.
pub struct Library {
    dir: PathBuf,
    read: Mutex<Connection>,
    jobs: Sender<Job>,
    progress: Arc<Mutex<Progress>>,
    quit: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Library {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Release);
        let _ = self.jobs.send(Job::Quit);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn open_db(path: &Path) -> rusqlite::Result<Connection> {
    let c = Connection::open(path)?;
    c.busy_timeout(Duration::from_secs(5))?;
    c.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS sources(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE);
         CREATE TABLE IF NOT EXISTS assets(
             id INTEGER PRIMARY KEY,
             source INTEGER NOT NULL,
             path TEXT NOT NULL,
             folder TEXT NOT NULL,
             volume INTEGER NOT NULL,
             file_id INTEGER NOT NULL,
             size INTEGER NOT NULL,
             mtime INTEGER NOT NULL,
             kind INTEGER NOT NULL,
             cloud INTEGER NOT NULL DEFAULT 0,
             taken INTEGER NOT NULL,
             width INTEGER NOT NULL DEFAULT 0,
             height INTEGER NOT NULL DEFAULT 0,
             duration REAL,
             color INTEGER,
             favorite INTEGER NOT NULL DEFAULT 0,
             indexed INTEGER NOT NULL DEFAULT 0,
             seen INTEGER NOT NULL DEFAULT 0,
             removed INTEGER,
             thumb_pack INTEGER,
             thumb_off INTEGER,
             thumb_len INTEGER,
             UNIQUE(volume, file_id));
         CREATE INDEX IF NOT EXISTS assets_taken ON assets(taken);
         CREATE INDEX IF NOT EXISTS assets_folder ON assets(folder);
         CREATE INDEX IF NOT EXISTS assets_path ON assets(path);
         CREATE TABLE IF NOT EXISTS albums(
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL,
             created INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS album_items(
             album INTEGER NOT NULL,
             asset INTEGER NOT NULL,
             added INTEGER NOT NULL,
             PRIMARY KEY(album, asset));
         CREATE INDEX IF NOT EXISTS album_items_asset ON album_items(asset);",
    )?;
    Ok(c)
}

impl Library {
    /// Open (or create) the library in `dir` (normally `%LOCALAPPDATA%\Lumita`) and start the
    /// background thread. `wake` is called when the grid should refresh (scan or index progress).
    pub fn open(dir: &Path, wake: impl Fn() + Send + 'static) -> rusqlite::Result<Self> {
        std::fs::create_dir_all(dir.join("thumbs"))
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        let db = dir.join("library.db");
        let write = open_db(&db)?;
        let read = open_db(&db)?;
        let (jobs, rx) = channel();
        let progress = Arc::new(Mutex::new(Progress::default()));
        let quit = Arc::new(AtomicBool::new(false));
        let worker = {
            let (dir, progress, quit) = (dir.to_path_buf(), progress.clone(), quit.clone());
            std::thread::Builder::new()
                .name("lumita-index".into())
                .spawn(move || {
                    Indexer {
                        db: write,
                        dir,
                        progress,
                        quit,
                        wake: Box::new(wake),
                        codec: None,
                        pack: None,
                    }
                    .run(rx)
                })
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?
        };
        let lib = Self {
            dir: dir.to_path_buf(),
            read: Mutex::new(read),
            jobs,
            progress,
            quit,
            worker: Some(worker),
        };
        if !lib.sources().is_empty() {
            let _ = lib.jobs.send(Job::Rescan);
        }
        Ok(lib)
    }

    /// Lumita's data folder ([`crate::data_dir`]).
    pub fn default_dir() -> Option<PathBuf> {
        crate::data_dir()
    }

    pub fn sources(&self) -> Vec<PathBuf> {
        let Ok(c) = self.read.lock() else {
            return Vec::new();
        };
        let Ok(mut st) = c.prepare("SELECT path FROM sources ORDER BY id") else {
            return Vec::new();
        };
        st.query_map([], |r| r.get::<_, String>(0))
            .map(|rows| rows.flatten().map(PathBuf::from).collect())
            .unwrap_or_default()
    }

    /// Use these folders (first launch, settings); scanning starts at once.
    pub fn set_sources(&self, sources: Vec<PathBuf>) {
        let _ = self.jobs.send(Job::SetSources(sources));
    }

    pub fn progress(&self) -> Progress {
        self.progress.lock().map(|p| *p).unwrap_or_default()
    }

    /// The tiles of a collection, oldest first (the grid opens at the newest, at the bottom).
    pub fn tiles(&self, collection: &Collection) -> Vec<Tile> {
        let Ok(c) = self.read.lock() else {
            return Vec::new();
        };
        let (filter, folder, album) = match collection {
            Collection::All => ("", None, None),
            Collection::Videos => ("AND kind = 1", None, None),
            Collection::Favorites => ("AND favorite = 1", None, None),
            Collection::Folder(f) => ("AND folder = ?1", Some(f.display().to_string()), None),
            Collection::Album(id) => (
                "AND id IN (SELECT asset FROM album_items WHERE album = ?1)",
                None,
                Some(*id),
            ),
        };
        let sql = format!(
            "SELECT id, taken, width, height, kind, color, thumb_pack, thumb_off, thumb_len,
             path, duration FROM assets WHERE removed IS NULL {filter} ORDER BY taken, id"
        );
        let Ok(mut st) = c.prepare(&sql) else {
            return Vec::new();
        };
        let map = |r: &rusqlite::Row| -> rusqlite::Result<Tile> {
            let pack: Option<i64> = r.get(6)?;
            let thumb = match (
                pack,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, Option<i64>>(8)?,
            ) {
                (Some(p), Some(o), Some(l)) => Some((p as u32, o as u64, l as u32)),
                _ => None,
            };
            Ok(Tile {
                id: r.get(0)?,
                taken: r.get(1)?,
                width: r.get::<_, i64>(2)? as u32,
                height: r.get::<_, i64>(3)? as u32,
                kind: if r.get::<_, i64>(4)? == 1 {
                    Kind::Video
                } else {
                    Kind::Photo
                },
                color: r.get::<_, Option<i64>>(5)?.map(|c| c as u32),
                thumb,
                path: PathBuf::from(r.get::<_, String>(9)?),
                duration: r.get(10)?,
            })
        };
        let rows = match (&folder, album) {
            (Some(f), _) => st.query_map(params![f], map),
            (None, Some(a)) => st.query_map(params![a], map),
            (None, None) => st.query_map([], map),
        };
        rows.map(|r| r.flatten().collect()).unwrap_or_default()
    }

    /// Folders that hold photos, with how many (for the Folders view).
    pub fn folders(&self) -> Vec<(PathBuf, u64)> {
        let Ok(c) = self.read.lock() else {
            return Vec::new();
        };
        let Ok(mut st) = c.prepare(
            "SELECT folder, COUNT(*) FROM assets WHERE removed IS NULL
             GROUP BY folder ORDER BY folder COLLATE NOCASE",
        ) else {
            return Vec::new();
        };
        st.query_map([], |r| {
            Ok((
                PathBuf::from(r.get::<_, String>(0)?),
                r.get::<_, i64>(1)? as u64,
            ))
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    pub fn path(&self, id: i64) -> Option<PathBuf> {
        let c = self.read.lock().ok()?;
        c.query_row("SELECT path FROM assets WHERE id = ?1", params![id], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .ok()
        .flatten()
        .map(PathBuf::from)
    }

    /// The asset at `path`, if indexed (the viewer's photo, to favorite it).
    pub fn find(&self, path: &Path) -> Option<i64> {
        let c = self.read.lock().ok()?;
        c.query_row(
            "SELECT id FROM assets WHERE path = ?1 COLLATE NOCASE AND removed IS NULL",
            params![path.display().to_string()],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
    }

    pub fn is_favorite(&self, id: i64) -> bool {
        let Ok(c) = self.read.lock() else {
            return false;
        };
        c.query_row(
            "SELECT favorite FROM assets WHERE id = ?1",
            params![id],
            |r| r.get::<_, i64>(0),
        )
        .is_ok_and(|f| f == 1)
    }

    pub fn set_favorite(&self, id: i64, on: bool) {
        let _ = self.jobs.send(Job::Favorite(id, on));
    }

    /// Every album, by name, with how many photos it holds.
    pub fn albums(&self) -> Vec<Album> {
        let Ok(c) = self.read.lock() else {
            return Vec::new();
        };
        let Ok(mut st) = c.prepare(
            "SELECT al.id, al.name,
                    (SELECT COUNT(*) FROM album_items i JOIN assets a ON a.id = i.asset
                     WHERE i.album = al.id AND a.removed IS NULL)
             FROM albums al ORDER BY al.name COLLATE NOCASE, al.id",
        ) else {
            return Vec::new();
        };
        st.query_map([], |r| {
            Ok(Album {
                id: r.get(0)?,
                name: r.get(1)?,
                count: r.get::<_, i64>(2)? as u64,
            })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    /// The albums an asset is in.
    pub fn albums_of(&self, asset: i64) -> Vec<i64> {
        let Ok(c) = self.read.lock() else {
            return Vec::new();
        };
        let Ok(mut st) = c.prepare("SELECT album FROM album_items WHERE asset = ?1") else {
            return Vec::new();
        };
        st.query_map(params![asset], |r| r.get(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    /// Make an album holding `assets` (which may be empty).
    pub fn new_album(&self, name: &str, assets: Vec<i64>) {
        let _ = self.jobs.send(Job::NewAlbum(name.to_string(), assets));
    }

    pub fn add_to_album(&self, album: i64, assets: Vec<i64>) {
        let _ = self.jobs.send(Job::AddToAlbum(album, assets));
    }

    /// Take photos out of an album (the files are not touched).
    pub fn remove_from_album(&self, album: i64, assets: Vec<i64>) {
        let _ = self.jobs.send(Job::RemoveFromAlbum(album, assets));
    }

    pub fn rename_album(&self, album: i64, name: &str) {
        let _ = self.jobs.send(Job::RenameAlbum(album, name.to_string()));
    }

    /// Delete an album (its photos stay in the library and on disk).
    pub fn delete_album(&self, album: i64) {
        let _ = self.jobs.send(Job::DeleteAlbum(album));
    }

    /// The pack file a tile's thumbnail lives in.
    pub fn pack_path(&self, pack: u32) -> PathBuf {
        self.dir.join("thumbs").join(format!("pack-{pack}.bin"))
    }

    /// A tile's thumbnail could not be read or decoded: make it again.
    pub fn reindex(&self, ids: Vec<i64>) {
        let _ = self.jobs.send(Job::Reindex(ids));
    }

    /// Re-check every source now.
    pub fn rescan(&self) {
        let _ = self.jobs.send(Job::Rescan);
    }

    pub fn stopping(&self) -> bool {
        self.quit.load(Ordering::Acquire)
    }
}

/// Read a thumbnail's JPEG bytes from its pack.
pub fn read_thumb(pack: &Path, offset: u64, len: u32) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(pack)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len as usize];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

/// Days since 1970-01-01 for a civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// (year, month, day, hour, minute, second) for seconds from [`Tile::taken`].
pub fn civil(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        (rem / 60 % 60) as u32,
        (rem % 60) as u32,
    )
}

/// EXIF "YYYY:MM:DD HH:MM:SS" as seconds (local time as written).
fn exif_secs(s: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (h, mi, se) = (n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || y < 1900 {
        return None;
    }
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se)
}

/// A file time as local-time seconds (what EXIF dates are), for photos without one.
fn local_secs(t: SystemTime) -> i64 {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let Ok(unix) = t.duration_since(UNIX_EPOCH) else {
        return 0;
    };
    let ticks = (unix.as_secs() + 11_644_473_600) * 10_000_000;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut st) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err()
            || SystemTimeToTzSpecificLocalTime(None, &utc, &mut st).is_err()
        {
            return unix.as_secs() as i64;
        }
    }
    days_from_civil(
        i64::from(st.wYear),
        i64::from(st.wMonth),
        i64::from(st.wDay),
    ) * 86_400
        + i64::from(st.wHour) * 3600
        + i64::from(st.wMinute) * 60
        + i64::from(st.wSecond)
}

fn kind_of(path: &Path) -> Option<Kind> {
    let e = path.extension()?.to_str()?.to_ascii_lowercase();
    if VIDEO_EXT.contains(&e.as_str()) {
        Some(Kind::Video)
    } else if PHOTO_EXT.contains(&e.as_str()) || lumita_media::raw::EXTENSIONS.contains(&e.as_str())
    {
        Some(Kind::Photo)
    } else {
        None
    }
}

/// Volume serial number and NTFS file ID, read without opening the file for access (so a cloud
/// file is not recalled). Volumes without file IDs get one from the path.
fn file_id(path: &Path) -> (i64, i64) {
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_NO_RECALL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileInformationByHandle, OPEN_EXISTING,
    };
    use windows::core::HSTRING;
    let fallback = || {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        path.to_string_lossy().to_lowercase().hash(&mut h);
        (0, h.finish() as i64)
    };
    unsafe {
        let Ok(h) = CreateFileW(
            &HSTRING::from(path.as_os_str()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_NO_RECALL,
            None,
        ) else {
            return fallback();
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let ok = GetFileInformationByHandle(h, &mut info).is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(h);
        let id = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        if !ok || id == 0 {
            return fallback();
        }
        (i64::from(info.dwVolumeSerialNumber), id as i64)
    }
}

/// Every photo and video under `root` (hidden and system folders skipped).
fn walk(root: &Path, out: &mut Vec<(PathBuf, std::fs::Metadata)>, quit: &AtomicBool) {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    for e in rd.flatten() {
        if quit.load(Ordering::Relaxed) {
            return;
        }
        let Ok(m) = e.metadata() else { continue };
        let name = e.file_name();
        let skip = name.to_string_lossy().starts_with('.')
            || name.eq_ignore_ascii_case("$RECYCLE.BIN")
            || m.file_attributes() & HIDDEN_OR_SYSTEM != 0;
        if skip {
            continue;
        }
        let p = e.path();
        if m.is_dir() {
            walk(&p, out, quit);
        } else if kind_of(&p).is_some() {
            out.push((p, m));
        }
    }
}

struct Pack {
    n: u32,
    file: std::fs::File,
    len: u64,
}

struct Indexer {
    db: Connection,
    dir: PathBuf,
    progress: Arc<Mutex<Progress>>,
    quit: Arc<AtomicBool>,
    wake: Box<dyn Fn() + Send>,
    codec: Option<lumita_media::Codec>,
    pack: Option<Pack>,
}

/// What indexing one file produced.
struct Indexed {
    taken: Option<i64>,
    size: (u32, u32),
    duration: Option<f64>,
    thumb: Option<lumita_media::Image>,
}

impl Indexer {
    fn run(mut self, rx: Receiver<Job>) {
        let watchers = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let changed = Arc::new(AtomicBool::new(false));
        self.start_watching(&watchers, &changed);
        let mut dirty = false;
        loop {
            // Jobs first; index while idle.
            let job = if dirty {
                rx.try_recv().ok()
            } else {
                rx.recv_timeout(Duration::from_millis(1500)).ok()
            };
            match job {
                Some(Job::Quit) => return,
                Some(Job::SetSources(list)) => {
                    let _ = self.set_sources(&list);
                    if let Ok(mut w) = watchers.lock() {
                        *w = list;
                    }
                    self.scan();
                    dirty = true;
                }
                Some(Job::Rescan) => {
                    if let Ok(mut w) = watchers.lock() {
                        *w = self.sources();
                    }
                    self.purge();
                    self.verify_thumbs();
                    self.retry_unthumbed();
                    self.scan();
                    dirty = true;
                }
                Some(Job::Reindex(ids)) => {
                    self.forget_thumbs(&ids);
                    dirty = true;
                }
                Some(Job::Favorite(id, on)) => {
                    let _ = self.db.execute(
                        "UPDATE assets SET favorite = ?2 WHERE id = ?1",
                        params![id, i64::from(on)],
                    );
                    (self.wake)();
                }
                Some(Job::NewAlbum(name, assets)) => {
                    if self
                        .db
                        .execute(
                            "INSERT INTO albums(name, created) VALUES (?1, ?2)",
                            params![name, now()],
                        )
                        .is_ok()
                    {
                        let id = self.db.last_insert_rowid();
                        self.add_to_album(id, &assets);
                    }
                    (self.wake)();
                }
                Some(Job::AddToAlbum(album, assets)) => {
                    self.add_to_album(album, &assets);
                    (self.wake)();
                }
                Some(Job::RemoveFromAlbum(album, assets)) => {
                    if let Ok(tx) = self.db.transaction() {
                        for a in &assets {
                            let _ = tx.execute(
                                "DELETE FROM album_items WHERE album = ?1 AND asset = ?2",
                                params![album, a],
                            );
                        }
                        let _ = tx.commit();
                    }
                    (self.wake)();
                }
                Some(Job::RenameAlbum(album, name)) => {
                    let _ = self.db.execute(
                        "UPDATE albums SET name = ?2 WHERE id = ?1",
                        params![album, name],
                    );
                    (self.wake)();
                }
                Some(Job::DeleteAlbum(album)) => {
                    let _ = self
                        .db
                        .execute("DELETE FROM album_items WHERE album = ?1", params![album]);
                    let _ = self
                        .db
                        .execute("DELETE FROM albums WHERE id = ?1", params![album]);
                    (self.wake)();
                }
                None => {
                    if self.quit.load(Ordering::Acquire) {
                        return;
                    }
                    // A source changed on disk (debounced by the timeout above).
                    if changed.swap(false, Ordering::AcqRel) {
                        self.scan();
                        dirty = true;
                    }
                    if dirty {
                        dirty = self.index_some(48);
                    }
                }
            }
        }
    }

    fn sources(&self) -> Vec<PathBuf> {
        let Ok(mut st) = self.db.prepare("SELECT path FROM sources ORDER BY id") else {
            return Vec::new();
        };
        st.query_map([], |r| r.get::<_, String>(0))
            .map(|rows| rows.flatten().map(PathBuf::from).collect())
            .unwrap_or_default()
    }

    fn set_sources(&mut self, list: &[PathBuf]) -> rusqlite::Result<()> {
        // One spelling per folder (`C:/a/` and `c:\A` are the same folder), so choosing the same
        // folder again never drops and re-indexes it.
        let list: Vec<PathBuf> = list.iter().map(|p| normalize(p)).collect();
        let same = |a: &str, b: &Path| same_folder(Path::new(a), b);
        let tx = self.db.transaction()?;
        let old: Vec<(i64, String)> = {
            let mut st = tx.prepare("SELECT id, path FROM sources")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .flatten()
                .collect()
        };
        for (id, p) in &old {
            if !list.iter().any(|l| same(p, l)) {
                tx.execute("DELETE FROM assets WHERE source = ?1", params![id])?;
                tx.execute("DELETE FROM sources WHERE id = ?1", params![id])?;
            }
        }
        for p in &list {
            let known = old.iter().any(|(_, o)| same(o, p));
            if !known {
                tx.execute(
                    "INSERT INTO sources(path) VALUES (?1)",
                    params![p.display().to_string()],
                )?;
            }
        }
        tx.commit()
    }

    /// Watch every source for changes (a thread that flags `changed`; the indexer re-checks).
    fn start_watching(&self, watched: &Arc<Mutex<Vec<PathBuf>>>, changed: &Arc<AtomicBool>) {
        let (watched, changed, quit) = (watched.clone(), changed.clone(), self.quit.clone());
        let _ = std::thread::Builder::new()
            .name("lumita-watch".into())
            .spawn(move || watch(&watched, &changed, &quit));
    }

    /// Bring the index in line with the disk: new, changed, renamed, moved and removed files.
    fn scan(&mut self) {
        if let Ok(mut p) = self.progress.lock() {
            p.scanning = true;
        }
        (self.wake)();
        let sources: Vec<(i64, PathBuf)> = self
            .db
            .prepare("SELECT id, path FROM sources")
            .and_then(|mut st| {
                st.query_map([], |r| {
                    Ok((r.get(0)?, PathBuf::from(r.get::<_, String>(1)?)))
                })
                .map(|rows| rows.flatten().collect())
            })
            .unwrap_or_default();
        // Each scan marks what it saw with a new number; anything unmarked is gone. (A clock
        // would repeat within a second: two quick scans would hide a deletion.)
        let generation = self
            .db
            .query_row("SELECT COALESCE(MAX(seen), 0) + 1 FROM assets", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(1);
        for (source, root) in sources {
            if !root.is_dir() {
                continue; // offline: nothing is removed (design §6.4)
            }
            let mut files = Vec::new();
            walk(&root, &mut files, &self.quit);
            if self.quit.load(Ordering::Acquire) {
                return;
            }
            if let Err(e) = self.apply_scan(source, &files, generation) {
                eprintln!("scan {}: {e}", root.display());
            }
            (self.wake)();
        }
        self.update_progress(false);
    }

    fn apply_scan(
        &mut self,
        source: i64,
        files: &[(PathBuf, std::fs::Metadata)],
        generation: i64,
    ) -> rusqlite::Result<()> {
        use std::os::windows::fs::MetadataExt;
        let tx = self.db.transaction()?;
        {
            // Known files by path, to skip the file ID lookup when nothing changed.
            let mut known: HashMap<String, (i64, i64, i64, i64)> = HashMap::new();
            {
                let mut st = tx.prepare(
                    "SELECT path, id, size, mtime, cloud FROM assets
                     WHERE source = ?1 AND removed IS NULL",
                )?;
                for r in st.query_map(params![source], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?),
                    ))
                })? {
                    let (p, v) = r?;
                    known.insert(p.to_lowercase(), v);
                }
            }
            let mut seen = tx.prepare("UPDATE assets SET seen = ?2 WHERE id = ?1")?;
            let mut by_id = tx.prepare(
                "SELECT id, path, size, mtime, cloud FROM assets WHERE volume = ?1 AND file_id = ?2",
            )?;
            let mut moved = tx.prepare(
                "UPDATE assets SET source = ?2, path = ?3, folder = ?4, size = ?5, mtime = ?6,
                 cloud = ?7, seen = ?8, removed = NULL,
                 indexed = CASE WHEN ?9 THEN 0 ELSE indexed END WHERE id = ?1",
            )?;
            let mut insert = tx.prepare(
                "INSERT INTO assets(source, path, folder, volume, file_id, size, mtime, kind,
                 cloud, taken, seen) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            let mut replaced = tx.prepare(
                "UPDATE assets SET volume = ?2, file_id = ?3, size = ?4, mtime = ?5, cloud = ?6,
                 seen = ?7, indexed = 0 WHERE id = ?1",
            )?;
            for (path, m) in files {
                let size = m.len() as i64;
                let modified = m.modified().unwrap_or(UNIX_EPOCH);
                let mtime = modified
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let cloud = i64::from(lumita_media::shell::is_cloud_only(path));
                let _ = m.file_attributes();
                let key = path.display().to_string();
                // Unchanged and in place: just mark it seen.
                if let Some(&(id, s, t, c)) = known.get(&key.to_lowercase())
                    && s == size
                    && t == mtime
                    && c == cloud
                {
                    seen.execute(params![id, generation])?;
                    continue;
                }
                let (volume, fid) = file_id(path);
                let folder = path
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                let existing = by_id
                    .query_row(params![volume, fid], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    })
                    .optional()?;
                match existing {
                    // Renamed, moved, edited, or downloaded from the cloud: same asset.
                    Some((id, s, t, c)) => {
                        let reindex = s != size || t != mtime || (c == 1 && cloud == 0);
                        moved.execute(params![
                            id, source, key, folder, size, mtime, cloud, generation, reindex
                        ])?;
                    }
                    // The same path with a new file: saved in place by an editor (Lumita's
                    // atomic save swaps in a new file). Still the same photo: it keeps its
                    // favorite mark and albums.
                    None if known.contains_key(&key.to_lowercase()) => {
                        let id = known[&key.to_lowercase()].0;
                        replaced
                            .execute(params![id, volume, fid, size, mtime, cloud, generation])?;
                    }
                    None => {
                        let kind = kind_of(path).unwrap_or(Kind::Photo) as i64;
                        insert.execute(params![
                            source,
                            key,
                            folder,
                            volume,
                            fid,
                            size,
                            mtime,
                            kind,
                            cloud,
                            local_secs(modified),
                            generation
                        ])?;
                    }
                }
            }
        }
        // Not found in this scan: removed (kept 30 days).
        tx.execute(
            "UPDATE assets SET removed = ?3 WHERE source = ?1 AND seen <> ?2 AND removed IS NULL",
            params![source, generation, now()],
        )?;
        tx.commit()
    }

    /// Purge what was removed more than 30 days ago (design §6.5), and album entries of assets
    /// that are gone.
    fn purge(&mut self) {
        let _ = self.db.execute(
            "DELETE FROM assets WHERE removed IS NOT NULL AND removed < ?1",
            params![now() - KEEP_REMOVED],
        );
        let _ = self.db.execute(
            "DELETE FROM album_items WHERE asset NOT IN (SELECT id FROM assets)",
            [],
        );
    }

    fn add_to_album(&mut self, album: i64, assets: &[i64]) {
        let Ok(tx) = self.db.transaction() else {
            return;
        };
        let t = now();
        for a in assets {
            let _ = tx.execute(
                "INSERT OR IGNORE INTO album_items(album, asset, added) VALUES (?1, ?2, ?3)",
                params![album, a, t],
            );
        }
        let _ = tx.commit();
    }

    fn update_progress(&self, scanning: bool) {
        let (total, indexed) = self
            .db
            .query_row(
                "SELECT COUNT(*), SUM(indexed >= ?1) FROM assets WHERE removed IS NULL",
                params![INDEX_VERSION],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                    ))
                },
            )
            .unwrap_or((0, 0));
        if let Ok(mut p) = self.progress.lock() {
            *p = Progress {
                total: total as u64,
                indexed: indexed as u64,
                scanning,
            };
        }
    }

    /// Index up to `n` files (newest first). `false` when nothing is left.
    fn index_some(&mut self, n: usize) -> bool {
        let todo: Vec<(i64, PathBuf, i64, i64)> = self
            .db
            .prepare(
                "SELECT id, path, kind, cloud FROM assets
                 WHERE indexed < ?1 AND removed IS NULL ORDER BY taken DESC LIMIT ?2",
            )
            .and_then(|mut st| {
                st.query_map(params![INDEX_VERSION, n as i64], |r| {
                    Ok((
                        r.get(0)?,
                        PathBuf::from(r.get::<_, String>(1)?),
                        r.get(2)?,
                        r.get(3)?,
                    ))
                })
                .map(|rows| rows.flatten().collect())
            })
            .unwrap_or_default();
        if todo.is_empty() {
            self.drop_old_packs();
            self.update_progress(false);
            (self.wake)();
            return false;
        }
        // Decoding runs on a few threads (each with its own codec); writing stays on this one.
        let threads = std::thread::available_parallelism()
            .map(|n| n.get() / 2)
            .unwrap_or(2)
            .clamp(2, 4);
        let quit = &self.quit;
        let chunk = todo.len().div_ceil(threads);
        let results: Vec<(i64, Option<Indexed>)> = std::thread::scope(|sc| {
            let handles: Vec<_> = todo
                .chunks(chunk.max(1))
                .map(|part| {
                    sc.spawn(move || {
                        let codec = lumita_media::Codec::new().ok();
                        part.iter()
                            .map(|(id, path, kind, cloud)| {
                                let found = if quit.load(Ordering::Acquire) {
                                    None
                                } else {
                                    index_file(codec.as_ref(), path, *kind == 1, *cloud == 1)
                                };
                                (*id, found)
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().unwrap_or_default())
                .collect()
        });
        if self.codec.is_none() {
            self.codec = lumita_media::Codec::new().ok();
        }
        for (id, found) in results {
            if self.quit.load(Ordering::Acquire) {
                return false;
            }
            let thumb = found
                .as_ref()
                .and_then(|f| f.thumb.as_ref())
                .and_then(|img| self.store_thumb(img));
            let color = found
                .as_ref()
                .and_then(|f| f.thumb.as_ref())
                .map(average_color);
            let f = found.as_ref();
            let _ = self.db.execute(
                "UPDATE assets SET indexed = ?2, taken = COALESCE(?3, taken), width = ?4,
                 height = ?5, duration = ?6, color = ?7, thumb_pack = ?8, thumb_off = ?9,
                 thumb_len = ?10 WHERE id = ?1",
                params![
                    id,
                    INDEX_VERSION,
                    f.and_then(|f| f.taken),
                    f.map_or(0, |f| f.size.0),
                    f.map_or(0, |f| f.size.1),
                    f.and_then(|f| f.duration),
                    color,
                    thumb.map(|t| t.0),
                    thumb.map(|t| t.1 as i64),
                    thumb.map(|t| t.2),
                ],
            );
        }
        self.update_progress(false);
        (self.wake)();
        true
    }

    /// Append a thumbnail to the current pack: (pack, offset, length).
    fn store_thumb(&mut self, img: &lumita_media::Image) -> Option<(u32, u64, u32)> {
        use std::io::Write;
        let jpeg = self.codec.as_ref()?.encode_jpeg(img).ok()?;
        if self.pack.as_ref().is_none_or(|p| p.len >= PACK_LIMIT) {
            let n = self
                .pack
                .as_ref()
                .map_or_else(|| self.last_pack(), |p| p.n + 1)
                .max(PACK_BASE);
            let path = self.dir.join("thumbs").join(format!("pack-{n}.bin"));
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .ok()?;
            let len = file.metadata().ok()?.len();
            self.pack = Some(Pack { n, file, len });
        }
        let p = self.pack.as_mut()?;
        // Record where the bytes really go (the end of the file now), not a position kept in
        // memory: if anything else ever wrote to this pack, a counted position would point the
        // index at the wrong bytes.
        let written = (|| {
            use std::io::{Seek, SeekFrom};
            let at = p.file.seek(SeekFrom::End(0))?;
            p.file.write_all(&jpeg)?;
            Ok::<u64, std::io::Error>(at)
        })();
        match written {
            Ok(at) => {
                p.len = at + jpeg.len() as u64;
                Some((p.n, at, jpeg.len() as u32))
            }
            Err(_) => {
                // Reopen next time (a partial write leaves bytes nothing points at, harmlessly).
                self.pack = None;
                None
            }
        }
    }

    /// Check every stored thumbnail against its pack: each must lie inside the file and start
    /// and end like a JPEG. Broken ones (an interrupted write, a copy taken while Lumita was
    /// writing) are forgotten and made again, instead of leaving tiles blank.
    fn verify_thumbs(&mut self) {
        use std::io::{Read, Seek, SeekFrom};
        let rows: Vec<(i64, u32, u64, u32)> = self
            .db
            .prepare(
                "SELECT id, thumb_pack, thumb_off, thumb_len FROM assets
                 WHERE thumb_pack IS NOT NULL AND removed IS NULL ORDER BY thumb_pack, thumb_off",
            )
            .and_then(|mut st| {
                st.query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, i64>(1)? as u32,
                        r.get::<_, i64>(2)? as u64,
                        r.get::<_, i64>(3)? as u32,
                    ))
                })
                .map(|rows| rows.flatten().collect())
            })
            .unwrap_or_default();
        let mut bad = Vec::new();
        let mut open: Option<(u32, std::fs::File, u64)> = None;
        for (id, pack, off, len) in rows {
            if open.as_ref().is_none_or(|(n, ..)| *n != pack) {
                let path = self.dir.join("thumbs").join(format!("pack-{pack}.bin"));
                open = std::fs::File::open(&path)
                    .ok()
                    .and_then(|f| f.metadata().ok().map(|m| (pack, f, m.len())));
            }
            let ok = match &mut open {
                Some((_, f, size)) if len >= 4 && off + u64::from(len) <= *size => {
                    let mut head = [0u8; 2];
                    let mut tail = [0u8; 2];
                    f.seek(SeekFrom::Start(off)).is_ok()
                        && f.read_exact(&mut head).is_ok()
                        && f.seek(SeekFrom::Start(off + u64::from(len) - 2)).is_ok()
                        && f.read_exact(&mut tail).is_ok()
                        && head == [0xFF, 0xD8]
                        && tail == [0xFF, 0xD9]
                }
                _ => false,
            };
            if !ok {
                bad.push(id);
            }
        }
        if !bad.is_empty() {
            self.forget_thumbs(&bad);
        }
    }

    /// Files whose thumbnail could not be made are indexed again once after a decoder fix
    /// (`DECODER_REVISION` newer than the one this library has seen). Otherwise they keep
    /// their failed state, so a broken file is not retried on every launch.
    fn retry_unthumbed(&mut self) {
        let seen: i64 = self
            .db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);
        if seen >= DECODER_REVISION {
            return;
        }
        let retried = self
            .db
            .execute(
                "UPDATE assets SET indexed = 0
                 WHERE thumb_pack IS NULL AND indexed > 0 AND removed IS NULL",
                [],
            )
            .unwrap_or(0);
        let _ = self
            .db
            .execute_batch(&format!("PRAGMA user_version = {DECODER_REVISION}"));
        if retried > 0 {
            (self.wake)();
        }
    }

    /// Drop these assets' thumbnails and index them again.
    fn forget_thumbs(&mut self, ids: &[i64]) {
        let Ok(tx) = self.db.transaction() else {
            return;
        };
        for id in ids {
            let _ = tx.execute(
                "UPDATE assets SET indexed = 0, thumb_pack = NULL, thumb_off = NULL,
                 thumb_len = NULL WHERE id = ?1",
                params![id],
            );
        }
        let _ = tx.commit();
        (self.wake)();
    }

    /// The pack to continue: the newest one of this index version, on disk or in the index
    /// (a pack can exist before any row points into it).
    fn last_pack(&self) -> u32 {
        let in_index = self
            .db
            .query_row(
                "SELECT MAX(thumb_pack) FROM assets WHERE thumb_pack >= ?1",
                params![PACK_BASE],
                |r| r.get::<_, Option<i64>>(0),
            )
            .ok()
            .flatten()
            .map_or(PACK_BASE, |n| n as u32);
        let on_disk = std::fs::read_dir(self.dir.join("thumbs"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.strip_prefix("pack-")?
                    .strip_suffix(".bin")?
                    .parse::<u32>()
                    .ok()
            })
            .filter(|n| *n >= PACK_BASE)
            .max()
            .unwrap_or(PACK_BASE);
        in_index.max(on_disk)
    }

    /// Once everything is indexed in this version, delete pack files of older versions (their
    /// thumbnails are no longer referenced).
    fn drop_old_packs(&self) {
        let Ok(rd) = std::fs::read_dir(self.dir.join("thumbs")) else {
            return;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let n = name
                .strip_prefix("pack-")
                .and_then(|r| r.strip_suffix(".bin"))
                .and_then(|n| n.parse::<u32>().ok());
            if n.is_some_and(|n| n < PACK_BASE) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Date, size and thumbnail for one file. Cloud files: the shell's thumbnail only (never read).
fn index_file(
    codec: Option<&lumita_media::Codec>,
    path: &Path,
    video: bool,
    cloud: bool,
) -> Option<Indexed> {
    if cloud {
        let thumb = lumita_media::shell::thumbnail(path, THUMB * 3 / 2).ok()?;
        return Some(Indexed {
            taken: None,
            size: (thumb.width, thumb.height),
            duration: None,
            thumb: Some(thumb),
        });
    }
    let codec = codec?;
    if video {
        let mut v = lumita_media::video::VideoFile::open(path).ok()?;
        let info = v.info().clone();
        let thumb = v
            .frame_at(
                0.0,
                false,
                cover(info.width, info.height).0,
                cover(info.width, info.height).1,
            )
            .ok()
            .and_then(|(img, _)| codec.upright(&img, info.orientation).ok());
        return Some(Indexed {
            taken: None,
            size: info.display_size(),
            duration: Some(info.duration),
            thumb,
        });
    }
    let photo = codec.open(path).ok()?;
    let taken = photo.date_taken().and_then(|d| exif_secs(&d));
    // The embedded preview when it is big enough, else a scaled decode.
    let img = codec
        .embedded_preview(&photo)
        .filter(|p| p.width.min(p.height) >= THUMB)
        .map(Ok)
        .unwrap_or_else(|| {
            let (w, h) = cover(photo.width, photo.height);
            let (w, h) = if photo.orientation.swaps_axes() {
                (h, w)
            } else {
                (w, h)
            };
            codec.decode_scaled(&photo, w, h)
        })
        .ok()
        .and_then(|img| codec.upright(&img, photo.orientation).ok());
    Some(Indexed {
        taken,
        size: photo.display_size(),
        duration: None,
        thumb: img,
    })
}

/// The box that scales a `w × h` picture so its shorter side is [`THUMB`] (never enlarged).
fn cover(w: u32, h: u32) -> (u32, u32) {
    let short = w.min(h).max(1);
    if short <= THUMB {
        return (w.max(1), h.max(1));
    }
    let k = f64::from(THUMB) / f64::from(short);
    (
        ((f64::from(w) * k).round() as u32).max(1),
        ((f64::from(h) * k).round() as u32).max(1),
    )
}

/// A folder path in one spelling: backslashes, no trailing separator (except after a drive).
fn normalize(p: &Path) -> PathBuf {
    let s = p.to_string_lossy().replace('/', "\\");
    let trimmed = s.trim_end_matches('\\');
    let s = if trimmed.ends_with(':') {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    };
    PathBuf::from(s)
}

/// Whether two folder paths name the same folder (spelling and case aside).
fn same_folder(a: &Path, b: &Path) -> bool {
    normalize(a)
        .to_string_lossy()
        .eq_ignore_ascii_case(&normalize(b).to_string_lossy())
}

/// Average color of an image (0xRRGGBB).
fn average_color(img: &lumita_media::Image) -> i64 {
    let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
    for px in img.pixels.as_chunks::<4>().0.iter().step_by(7) {
        b += u64::from(px[0]);
        g += u64::from(px[1]);
        r += u64::from(px[2]);
        n += 1;
    }
    let n = n.max(1);
    ((r / n) << 16 | (g / n) << 8 | (b / n)) as i64
}

/// Watch the sources for changes: set `changed` when anything under them changes.
fn watch(watched: &Mutex<Vec<PathBuf>>, changed: &AtomicBool, quit: &AtomicBool) {
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
        FILE_NOTIFY_CHANGE_SIZE, FindCloseChangeNotification, FindFirstChangeNotificationW,
        FindNextChangeNotification,
    };
    use windows::Win32::System::Threading::WaitForMultipleObjects;
    use windows::core::HSTRING;
    let mut current: Vec<PathBuf> = Vec::new();
    let mut handles: Vec<HANDLE> = Vec::new();
    let close = |hs: &mut Vec<HANDLE>| {
        for h in hs.drain(..) {
            unsafe {
                let _ = FindCloseChangeNotification(h);
            }
        }
    };
    let mut last_check = Instant::now() - Duration::from_secs(10);
    while !quit.load(Ordering::Acquire) {
        if last_check.elapsed() > Duration::from_secs(2) {
            last_check = Instant::now();
            let want = watched.lock().map(|w| w.clone()).unwrap_or_default();
            if want != current {
                close(&mut handles);
                for p in &want {
                    let h = unsafe {
                        FindFirstChangeNotificationW(
                            &HSTRING::from(p.as_os_str()),
                            true,
                            FILE_NOTIFY_CHANGE_FILE_NAME
                                | FILE_NOTIFY_CHANGE_DIR_NAME
                                | FILE_NOTIFY_CHANGE_SIZE
                                | FILE_NOTIFY_CHANGE_LAST_WRITE,
                        )
                    };
                    if let Ok(h) = h {
                        handles.push(h);
                    }
                }
                current = want;
            }
        }
        if handles.is_empty() {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        let r = unsafe { WaitForMultipleObjects(&handles, false, 500) };
        if r == WAIT_TIMEOUT {
            continue;
        }
        let i = (r.0 - WAIT_OBJECT_0.0) as usize;
        if let Some(h) = handles.get(i) {
            changed.store(true, Ordering::Release);
            unsafe {
                let _ = FindNextChangeNotification(*h);
            }
        }
    }
    close(&mut handles);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_spellings_compare_equal() {
        let a = Path::new(r"C:\Users\a\Pictures");
        assert!(same_folder(a, Path::new("C:/Users/a/Pictures/")));
        assert!(same_folder(a, Path::new(r"c:\users\A\pictures")));
        assert!(!same_folder(a, Path::new(r"C:\Users\a\Pictures2")));
        assert_eq!(normalize(Path::new("E:/")), PathBuf::from(r"E:\"));
    }

    #[test]
    fn dates_round_trip() {
        let s = exif_secs("2024:02:23 13:19:05").unwrap();
        assert_eq!(civil(s), (2024, 2, 23, 13, 19, 5));
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert!(exif_secs("0000:00:00 00:00:00").is_none());
        assert!(exif_secs("2024:13:01 00:00:00").is_none());
        assert!(exif_secs("junk").is_none());
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumita-lib-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn wait_for(lib: &Library, done: impl Fn(&Library) -> bool) {
        let t = Instant::now();
        while !done(lib) {
            assert!(
                t.elapsed() < Duration::from_secs(20),
                "timed out: {:?}, {} tiles, sources {:?}",
                lib.progress(),
                lib.tiles(&Collection::All).len(),
                lib.sources()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn photo(codec: &lumita_media::Codec, path: &Path, shade: u8) {
        let img = lumita_media::Image {
            width: 64,
            height: 48,
            stride: 256,
            pixels: vec![shade; 64 * 48 * 4],
        };
        codec.save_png(&img, path).unwrap();
    }

    #[test]
    fn index_rename_favorite_and_remove() {
        let root = temp("index");
        let src = root.join("Photos");
        std::fs::create_dir_all(src.join("Trip")).unwrap();
        let codec = lumita_media::Codec::new().unwrap();
        photo(&codec, &src.join("a.png"), 80);
        photo(&codec, &src.join("Trip").join("b.png"), 200);
        std::fs::write(src.join("notes.txt"), "not a photo").unwrap();

        let lib = Library::open(&root.join("data"), || {}).unwrap();
        lib.set_sources(vec![src.clone()]);
        wait_for(&lib, |l| {
            let p = l.progress();
            p.total == 2 && p.indexed == 2
        });
        let tiles = lib.tiles(&Collection::All);
        assert_eq!(tiles.len(), 2);
        assert!(
            tiles
                .iter()
                .all(|t| (t.width, t.height) == (64, 48) && t.thumb.is_some())
        );
        // Thumbnails come back from the pack.
        let (pack, off, len) = tiles[0].thumb.unwrap();
        let jpeg = read_thumb(&lib.pack_path(pack), off, len).unwrap();
        let img = codec.decode_bytes(&jpeg).unwrap();
        assert_eq!((img.width, img.height), (64, 48));
        // Folders.
        let folders = lib.folders();
        assert_eq!(folders.len(), 2);
        assert_eq!(lib.tiles(&Collection::Folder(src.join("Trip"))).len(), 1);

        // A favorite survives a rename (same file ID).
        let b = lib.find(&src.join("Trip").join("b.png")).unwrap();
        lib.set_favorite(b, true);
        wait_for(&lib, |l| l.is_favorite(b));
        std::fs::rename(
            src.join("Trip").join("b.png"),
            src.join("Trip").join("c.png"),
        )
        .unwrap();
        lib.rescan();
        wait_for(&lib, |l| l.find(&src.join("Trip").join("c.png")) == Some(b));
        assert!(lib.is_favorite(b));
        assert_eq!(lib.tiles(&Collection::Favorites).len(), 1);

        // A thumbnail whose bytes are not what the index says (a copy taken mid-write, say) is
        // noticed on the next launch check and made again.
        let victim = lib.tiles(&Collection::All)[0].clone();
        let (pack, off, _) = victim.thumb.unwrap();
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .open(lib.pack_path(pack))
                .unwrap();
            f.seek(SeekFrom::Start(off)).unwrap();
            f.write_all(b"garbage!").unwrap();
        }
        lib.rescan();
        wait_for(&lib, |l| {
            l.tiles(&Collection::All)
                .iter()
                .find(|t| t.id == victim.id)
                .is_some_and(|t| t.thumb.is_some_and(|th| th != victim.thumb.unwrap()))
        });
        let healed = lib
            .tiles(&Collection::All)
            .into_iter()
            .find(|t| t.id == victim.id)
            .unwrap();
        let (p2, o2, l2) = healed.thumb.unwrap();
        let jpeg = read_thumb(&lib.pack_path(p2), o2, l2).unwrap();
        assert!(
            codec.decode_bytes(&jpeg).is_ok(),
            "the remade thumbnail decodes"
        );

        // Deleted files leave the grid.
        std::fs::remove_file(src.join("a.png")).unwrap();
        lib.rescan();
        wait_for(&lib, |l| l.tiles(&Collection::All).len() == 1);
        drop(lib);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn decoder_fix_retries_files_without_a_thumbnail_once() {
        let root = temp("retry");
        let src = root.join("Photos");
        std::fs::create_dir_all(&src).unwrap();
        let codec = lumita_media::Codec::new().unwrap();
        photo(&codec, &src.join("a.png"), 90);
        let data = root.join("data");
        let lib = Library::open(&data, || {}).unwrap();
        lib.set_sources(vec![src.clone()]);
        wait_for(&lib, |l| {
            l.tiles(&Collection::All)
                .first()
                .is_some_and(|t| t.thumb.is_some())
        });
        drop(lib);

        // As an older Lumita left it: indexed, but its decoder could not make the thumbnail.
        {
            let db = rusqlite::Connection::open(data.join("library.db")).unwrap();
            db.execute_batch(
                "UPDATE assets SET thumb_pack = NULL, thumb_off = NULL, thumb_len = NULL;
                 PRAGMA user_version = 0;",
            )
            .unwrap();
        }
        // The launch check (opening the library rescans) makes it again.
        let lib = Library::open(&data, || {}).unwrap();
        wait_for(&lib, |l| {
            l.tiles(&Collection::All)
                .first()
                .is_some_and(|t| t.thumb.is_some())
        });
        drop(lib);
        let v: i64 = rusqlite::Connection::open(data.join("library.db"))
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, DECODER_REVISION);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn albums_and_edits_in_place() {
        let root = temp("albums");
        let src = root.join("Photos");
        std::fs::create_dir_all(&src).unwrap();
        let codec = lumita_media::Codec::new().unwrap();
        for (name, shade) in [("a.png", 40), ("b.png", 120), ("c.png", 220)] {
            photo(&codec, &src.join(name), shade);
        }
        let lib = Library::open(&root.join("data"), || {}).unwrap();
        lib.set_sources(vec![src.clone()]);
        wait_for(&lib, |l| l.progress().indexed == 3);
        let id = |n: &str| lib.find(&src.join(n)).unwrap();
        let (a, b, c) = (id("a.png"), id("b.png"), id("c.png"));

        lib.new_album("Trip", vec![a, b]);
        wait_for(&lib, |l| l.albums().len() == 1);
        let trip = lib.albums()[0].clone();
        assert_eq!((trip.name.as_str(), trip.count), ("Trip", 2));
        lib.add_to_album(trip.id, vec![b, c]); // b again: no duplicate
        wait_for(&lib, |l| l.albums()[0].count == 3);
        lib.new_album("Beach", vec![]);
        wait_for(&lib, |l| l.albums().len() == 2);
        assert_eq!(
            lib.albums()
                .iter()
                .map(|x| x.name.as_str())
                .collect::<Vec<_>>(),
            ["Beach", "Trip"],
            "by name"
        );
        lib.remove_from_album(trip.id, vec![a]);
        wait_for(&lib, |l| l.tiles(&Collection::Album(trip.id)).len() == 2);
        assert_eq!(lib.albums_of(b), vec![trip.id]);
        lib.rename_album(trip.id, "Summer");
        wait_for(&lib, |l| l.albums().iter().any(|x| x.name == "Summer"));

        // Saving an edit swaps in a new file at the same path: still the same photo, with its
        // favorite mark and album, and its thumbnail is made again.
        lib.set_favorite(b, true);
        wait_for(&lib, |l| l.is_favorite(b));
        let before = lib
            .tiles(&Collection::All)
            .into_iter()
            .find(|t| t.id == b)
            .unwrap();
        let edited = lumita_media::Image {
            width: 48,
            height: 64,
            stride: 192,
            pixels: vec![10; 48 * 64 * 4],
        };
        let bytes = codec.encode(&edited, true, 0.0, None).unwrap();
        lumita_media::export::replace(&src.join("b.png"), &bytes).unwrap();
        lib.rescan();
        wait_for(&lib, |l| {
            l.tiles(&Collection::All)
                .iter()
                .find(|t| t.id == b)
                .is_some_and(|t| (t.width, t.height) == (48, 64) && t.thumb != before.thumb)
        });
        assert_eq!(lib.find(&src.join("b.png")), Some(b));
        assert!(lib.is_favorite(b));
        assert_eq!(lib.albums_of(b), vec![trip.id]);
        assert_eq!(lib.tiles(&Collection::All).len(), 3);

        lib.delete_album(trip.id);
        wait_for(&lib, |l| l.albums().len() == 1);
        assert!(lib.albums_of(b).is_empty());
        assert_eq!(lib.tiles(&Collection::All).len(), 3, "photos stay");
        drop(lib);
        let _ = std::fs::remove_dir_all(&root);
    }
}
