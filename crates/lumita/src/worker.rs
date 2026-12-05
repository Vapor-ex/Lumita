//! The decode workers (design §11): decoding never runs on the UI thread. A few threads share
//! one queue, served by priority (the photo on screen first, filmstrip thumbnails last) and in
//! request order within a priority. Requests carry a generation; when the user moves on, the UI
//! bumps the generation and stale requests are skipped instead of decoded (the UI asks again for
//! what is still wanted). Results go back over a channel, and the UI is woken with a message.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use lumita_media::{Codec, Image, Orientation};

/// What to decode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Embedded preview, or a small decode when the file has none.
    Preview,
    /// Screen-size decode fitting `w × h` physical pixels.
    Screen(u32, u32),
    /// The whole photo at full resolution (capped at the GPU's texture limit), for zooming in.
    Full,
    /// Filmstrip thumbnail fitting `n × n` (videos: the poster frame).
    Thumb(u32),
    /// A video's frame strip: `tiles` frames fitting `px × px`, each sent back as a `StripFrame`.
    #[allow(dead_code)] // requested by the viewer once video playback is wired in (#20, #71)
    Strip { tiles: usize, px: u32 },
    /// One frame of a strip: its place and its time (milliseconds).
    StripFrame { i: usize, of: usize, ms: u64 },
    /// A library thumbnail (JPEG) at `offset` in the pack file named by the request's path.
    Packed { id: i64, offset: u64, len: u32 },
}

/// The largest texture side every Direct3D 11 GPU supports.
const FULL_MAX: u32 = 16384;

/// Whether `path` is a video (by extension).
pub fn is_video(path: &std::path::Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["mp4", "mov", "m4v"]
            .iter()
            .any(|x| x.eq_ignore_ascii_case(e))
    })
}

#[derive(Clone, Debug)]
pub struct Request {
    pub generation: u64,
    pub path: PathBuf,
    pub kind: Kind,
}

pub struct Decoded {
    pub path: PathBuf,
    pub kind: Kind,
    pub image: Image,
    pub orientation: Orientation,
    /// The source's size as displayed (after orientation); `None` for the shell's thumbnail of
    /// a cloud file, whose real size is not known until it is downloaded.
    pub size: Option<(u32, u32)>,
}

/// A request that could not be served (unreadable file, cloud file that cannot be downloaded).
pub struct Failed {
    pub path: PathBuf,
    pub kind: Kind,
    pub error: String,
}

pub type Outcome = Result<Decoded, Failed>;

impl Kind {
    /// Lower is sooner: previews (instant feedback), then sharp photos, then full resolution and
    /// video strips (asked for on demand), then thumbnails.
    fn priority(&self) -> u8 {
        match self {
            Kind::Preview => 0,
            Kind::Screen(..) | Kind::Packed { .. } => 1,
            Kind::Full | Kind::Strip { .. } | Kind::StripFrame { .. } => 2,
            Kind::Thumb(_) => 3,
        }
    }
}

#[derive(Default)]
struct Queue {
    /// (priority, sequence, request); the smallest (priority, sequence) goes first.
    items: Vec<(u8, u64, Request)>,
    next_seq: u64,
    /// The display profile and how many times it changed (each thread follows the latest).
    profile: (u64, Option<PathBuf>),
    closed: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
}

pub struct Worker {
    shared: Arc<Shared>,
    pub results: Receiver<Outcome>,
    generation: Arc<AtomicU64>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Ok(mut q) = self.shared.queue.lock() {
            q.closed = true;
        }
        self.shared.ready.notify_all();
    }
}

/// Decode threads: half the cores, two to four (each decode is itself single-threaded).
fn thread_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get() / 2)
        .unwrap_or(2)
        .clamp(2, 4)
}

/// Decode one photo request.
fn decode_photo(codec: &Codec, req: &Request) -> windows::core::Result<Decoded> {
    let photo = codec.open(&req.path)?;
    let image = match req.kind {
        Kind::Preview => codec
            .embedded_preview(&photo)
            .map(Ok)
            .unwrap_or_else(|| codec.decode_scaled(&photo, 320, 320)),
        Kind::Screen(w, h) => codec.decode_screen(&photo, w, h),
        Kind::Full => codec.decode_scaled(&photo, FULL_MAX, FULL_MAX),
        Kind::Thumb(n) => codec
            .embedded_preview(&photo)
            .map(Ok)
            .unwrap_or_else(|| codec.decode_scaled(&photo, n, n)),
        Kind::Strip { .. } | Kind::StripFrame { .. } | Kind::Packed { .. } => {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        }
    }?;
    Ok(Decoded {
        path: req.path.clone(),
        kind: req.kind.clone(),
        image,
        orientation: photo.orientation,
        size: Some(photo.display_size()),
    })
}

/// A cloud file's thumbnail from the shell (the provider's own; nothing is downloaded).
fn cloud_thumbnail(req: &Request) -> Option<Decoded> {
    let px = match req.kind {
        Kind::Thumb(n) => n,
        Kind::Preview => 512,
        _ => return None,
    };
    let image = lumita_media::shell::thumbnail(&req.path, px).ok()?;
    Some(Decoded {
        path: req.path.clone(),
        kind: req.kind.clone(),
        image,
        orientation: Orientation::Normal,
        size: None,
    })
}

fn run(
    shared: Arc<Shared>,
    current: Arc<AtomicU64>,
    out: Sender<Outcome>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let Ok(mut codec) = Codec::new() else { return };
    let mut profile_seen = 0;
    loop {
        let (req, profile) = {
            let Ok(mut q) = shared.queue.lock() else {
                return;
            };
            loop {
                if q.closed {
                    return;
                }
                if let Some(best) = q
                    .items
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, (p, seq, _))| (*p, *seq))
                    .map(|(i, _)| i)
                {
                    let (_, _, req) = q.items.swap_remove(best);
                    let profile = (q.profile.0 != profile_seen).then(|| q.profile.clone());
                    break (req, profile);
                }
                let Ok(next) = shared.ready.wait(q) else {
                    return;
                };
                q = next;
            }
        };
        if let Some((version, icc)) = profile {
            let _ = codec.set_display_profile(icc.as_deref());
            profile_seen = version;
        }
        // Skip work the UI no longer wants: the user moved on.
        if req.generation < current.load(Ordering::Acquire) {
            continue;
        }
        // Library thumbnails: read from their pack, decode (they are small JPEGs).
        if let Kind::Packed { offset, len, .. } = req.kind {
            let image = lumita_core::library::read_thumb(&req.path, offset, len)
                .ok()
                .and_then(|jpeg| codec.decode_bytes(&jpeg).ok());
            let result = match image {
                Some(image) => Ok(Decoded {
                    path: req.path.clone(),
                    kind: req.kind.clone(),
                    image,
                    orientation: Orientation::Normal,
                    size: None,
                }),
                // Reported, so the library makes this thumbnail again.
                None => Err(Failed {
                    path: req.path.clone(),
                    kind: req.kind.clone(),
                    error: "library thumbnail unreadable".into(),
                }),
            };
            if out.send(result).is_err() {
                return;
            }
            wake();
            continue;
        }
        // Thumbnails and previews of cloud files come from the shell: reading the file would
        // download it. Opening one (the sharp stage) downloads it, as any app would.
        let cloud = matches!(req.kind, Kind::Thumb(_) | Kind::Preview)
            && lumita_media::shell::is_cloud_only(&req.path);
        let done: Vec<Outcome> = if cloud {
            cloud_thumbnail(&req).into_iter().map(Ok).collect()
        } else if is_video(&req.path) {
            let frames = decode_video(&req);
            if frames.is_empty() && matches!(req.kind, Kind::Screen(..)) {
                vec![Err(Failed {
                    path: req.path.clone(),
                    kind: req.kind.clone(),
                    error: "video could not be read".into(),
                })]
            } else {
                frames.into_iter().map(Ok).collect()
            }
        } else {
            vec![decode_photo(&codec, &req).map_err(|e| Failed {
                path: req.path.clone(),
                kind: req.kind.clone(),
                error: e.message(),
            })]
        };
        for d in done {
            if out.send(d).is_err() {
                return;
            }
            wake();
        }
    }
}

/// Video requests: the poster frame for previews and thumbnails, a screen-size first frame, or
/// the frame strip (keyframes, so it is quick). Color management of video comes with playback.
fn decode_video(req: &Request) -> Vec<Decoded> {
    use lumita_media::video::VideoFile;
    let Ok(mut v) = VideoFile::open(&req.path) else {
        return Vec::new();
    };
    let info = v.info();
    let orientation = info.orientation;
    let size = Some(orientation.display_size(info.width, info.height));
    let one = |image: Image, kind: Kind| Decoded {
        path: req.path.clone(),
        kind,
        image,
        orientation,
        size,
    };
    match req.kind {
        Kind::Preview => v
            .frame_at(0.0, false, 320, 320)
            .map(|(img, _)| vec![one(img, Kind::Preview)])
            .unwrap_or_default(),
        Kind::Thumb(n) => v
            .frame_at(0.0, false, n, n)
            .map(|(img, _)| vec![one(img, Kind::Thumb(n))])
            .unwrap_or_default(),
        Kind::Screen(w, h) => v
            .frame_at(0.0, true, w, h)
            .map(|(img, _)| vec![one(img, Kind::Screen(w, h))])
            .unwrap_or_default(),
        Kind::Strip { tiles, px } => v
            .strip(tiles, px)
            .into_iter()
            .enumerate()
            .map(|(i, (t, img))| {
                one(
                    img,
                    Kind::StripFrame {
                        i,
                        of: tiles,
                        ms: (t * 1000.0) as u64,
                    },
                )
            })
            .collect(),
        // Videos are not zoomed (the poster frame stands in until playback, #20).
        Kind::Full | Kind::StripFrame { .. } | Kind::Packed { .. } => Vec::new(),
    }
}

impl Worker {
    /// Start the workers. `wake` is called after each result (posts a message to the window).
    pub fn start(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::default()),
            ready: Condvar::new(),
        });
        let (out, results) = channel();
        let generation = Arc::new(AtomicU64::new(0));
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        for i in 0..thread_count() {
            let (shared, current, out, wake) = (
                shared.clone(),
                generation.clone(),
                out.clone(),
                wake.clone(),
            );
            std::thread::Builder::new()
                .name(format!("lumita-decode-{i}"))
                .spawn(move || run(shared, current, out, wake))
                .expect("start decode thread");
        }
        Self {
            shared,
            results,
            generation,
        }
    }

    /// Start a new generation (the user moved to another photo): older requests are dropped.
    pub fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn request(&self, r: Request) {
        if let Ok(mut q) = self.shared.queue.lock() {
            // Requests from older generations will be skipped anyway: drop them now, so the
            // queue stays short while the user scrolls fast.
            let g = self.generation();
            q.items.retain(|(_, _, old)| old.generation >= g);
            let seq = q.next_seq;
            q.next_seq += 1;
            q.items.push((r.kind.priority(), seq, r));
        }
        self.shared.ready.notify_one();
    }

    pub fn set_display_profile(&self, icc: Option<PathBuf>) {
        if let Ok(mut q) = self.shared.queue.lock() {
            q.profile = (q.profile.0 + 1, icc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn photo(dir: &std::path::Path, name: &str) -> PathBuf {
        // A tiny PNG made by hand-free means: use the media crate's encoder through WIC.
        let p = dir.join(name);
        let codec = Codec::new().unwrap();
        let img = Image {
            width: 64,
            height: 48,
            stride: 256,
            pixels: vec![200; 64 * 48 * 4],
        };
        codec.save_png(&img, &p).unwrap();
        p
    }

    #[test]
    fn decodes_in_the_background_and_skips_stale_work() {
        let dir = std::env::temp_dir().join(format!("lumita-worker-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = photo(&dir, "a.png");
        let b = photo(&dir, "b.png");
        let woken = Arc::new(AtomicU64::new(0));
        let w2 = woken.clone();
        let w = Worker::start(move || {
            w2.fetch_add(1, Ordering::Relaxed);
        });

        let g = w.next_generation();
        w.request(Request {
            generation: g,
            path: a.clone(),
            kind: Kind::Screen(32, 32),
        });
        let r = w
            .results
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            (r.path.clone(), r.kind.clone()),
            (a.clone(), Kind::Screen(32, 32))
        );
        assert_eq!((r.image.width, r.image.height), (64, 48)); // at least the target size

        // Requests from an old generation are skipped, thumbnails too (the UI asks again for
        // the ones still visible); the current generation is served.
        let old = g;
        let now = w.next_generation();
        for kind in [Kind::Screen(32, 32), Kind::Thumb(16)] {
            w.request(Request {
                generation: old,
                path: b.clone(),
                kind,
            });
        }
        w.request(Request {
            generation: now,
            path: b.clone(),
            kind: Kind::Thumb(16),
        });
        let r = w
            .results
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            (r.path.clone(), r.kind.clone()),
            (b.clone(), Kind::Thumb(16))
        );
        assert!(w.results.recv_timeout(Duration::from_millis(300)).is_err());
        assert_eq!(woken.load(Ordering::Relaxed), 2);

        w.request(Request {
            generation: w.generation(),
            path: dir.join("missing.jpg"),
            kind: Kind::Preview,
        });
        w.request(Request {
            generation: w.generation(),
            path: a.clone(),
            kind: Kind::Preview,
        });
        // Unreadable files come back as failures (the viewer says so), in any order with the rest.
        let mut got: Vec<Outcome> = (0..2)
            .map(|_| w.results.recv_timeout(Duration::from_secs(10)).unwrap())
            .collect();
        got.sort_by_key(|o| o.is_ok());
        assert!(matches!(&got[0], Err(f) if f.path.ends_with("missing.jpg")));
        assert!(matches!(&got[1], Ok(d) if d.kind == Kind::Preview && d.size == Some((64, 48))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn priorities() {
        assert!(Kind::Preview.priority() < Kind::Screen(1, 1).priority());
        assert!(Kind::Screen(1, 1).priority() < Kind::Full.priority());
        assert!(Kind::Full.priority() < Kind::Thumb(1).priority());
        assert!((2..=4).contains(&thread_count()));
    }

    #[test]
    fn video_poster_and_strip() {
        if !lumita_media::ffmpeg::available() {
            eprintln!("FFmpeg DLLs not found: video worker test skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("lumita-worker-video-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("clip.mp4");
        lumita_media::video::testing::write_test_video(&clip, 30, 10).unwrap();
        let w = Worker::start(|| {});
        let g = w.next_generation();
        w.request(Request {
            generation: g,
            path: clip.clone(),
            kind: Kind::Thumb(64),
        });
        let r = w
            .results
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(r.kind, Kind::Thumb(64));
        assert_eq!((r.image.width, r.image.height), (64, 48));
        w.request(Request {
            generation: g,
            path: clip,
            kind: Kind::Strip { tiles: 4, px: 32 },
        });
        for i in 0..4 {
            let k = w
                .results
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .ok()
                .unwrap()
                .kind;
            assert!(
                matches!(k, Kind::StripFrame { i: j, of: 4, .. } if j == i),
                "{k:?}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
