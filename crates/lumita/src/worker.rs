//! The decode worker (design §11): decoding never runs on the UI thread. Requests carry a
//! generation; when the user moves on, the UI bumps the generation and stale requests are skipped
//! instead of decoded. Results go back over a channel, and the UI is woken with a window message.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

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
}

enum Message {
    Decode(Request),
    DisplayProfile(Option<PathBuf>),
}

pub struct Worker {
    tx: Sender<Message>,
    pub results: Receiver<Decoded>,
    generation: Arc<AtomicU64>,
}

/// Video requests: the poster frame for previews and thumbnails, a screen-size first frame, or
/// the frame strip (keyframes, so it is quick). Color management of video comes with playback.
fn decode_video(req: &Request) -> Vec<Decoded> {
    use lumita_media::video::VideoFile;
    let Ok(mut v) = VideoFile::open(&req.path) else {
        return Vec::new();
    };
    let orientation = v.info().orientation;
    let one = |image: Image, kind: Kind| Decoded {
        path: req.path.clone(),
        kind,
        image,
        orientation,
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
        Kind::Full | Kind::StripFrame { .. } => Vec::new(),
    }
}

impl Worker {
    /// Start the worker. `wake` is called after each result (posts a message to the window).
    pub fn start(wake: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = channel::<Message>();
        let (out, results) = channel();
        let generation = Arc::new(AtomicU64::new(0));
        let current = generation.clone();
        std::thread::Builder::new()
            .name("lumita-decode".into())
            .spawn(move || {
                let Ok(mut codec) = Codec::new() else { return };
                while let Ok(msg) = rx.recv() {
                    let req = match msg {
                        Message::DisplayProfile(p) => {
                            let _ = codec.set_display_profile(p.as_deref());
                            continue;
                        }
                        Message::Decode(r) => r,
                    };
                    // Skip work the UI no longer wants (the thumbnails of a whole folder are
                    // cheap to re-request; photos the user scrolled past are not decoded).
                    if req.generation < current.load(Ordering::Acquire)
                        && !matches!(req.kind, Kind::Thumb(_))
                    {
                        continue;
                    }
                    if is_video(&req.path) {
                        for d in decode_video(&req) {
                            if out.send(d).is_err() {
                                return;
                            }
                            wake();
                        }
                        continue;
                    }
                    let Ok(photo) = codec.open(&req.path) else {
                        continue;
                    };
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
                        Kind::Strip { .. } | Kind::StripFrame { .. } => continue,
                    };
                    let Ok(image) = image else { continue };
                    let done = Decoded {
                        path: req.path,
                        kind: req.kind,
                        image,
                        orientation: photo.orientation,
                    };
                    if out.send(done).is_err() {
                        break;
                    }
                    wake();
                }
            })
            .expect("start decode thread");
        Self {
            tx,
            results,
            generation,
        }
    }

    /// Start a new generation (the user moved to another photo): older photo requests are dropped.
    pub fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn request(&self, r: Request) {
        let _ = self.tx.send(Message::Decode(r));
    }

    pub fn set_display_profile(&self, icc: Option<PathBuf>) {
        let _ = self.tx.send(Message::DisplayProfile(icc));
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
        let r = w.results.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(
            (r.path.clone(), r.kind.clone()),
            (a.clone(), Kind::Screen(32, 32))
        );
        assert_eq!((r.image.width, r.image.height), (64, 48)); // at least the target size

        // A request from an old generation is skipped; thumbnails are always served.
        let old = g;
        w.next_generation();
        w.request(Request {
            generation: old,
            path: b.clone(),
            kind: Kind::Screen(32, 32),
        });
        w.request(Request {
            generation: old,
            path: b.clone(),
            kind: Kind::Thumb(16),
        });
        let r = w.results.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(r.kind, Kind::Thumb(16));
        assert!(w.results.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(woken.load(Ordering::Relaxed), 2);

        // Unreadable files are skipped, not fatal.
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
        let r = w.results.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(r.kind, Kind::Preview);
        std::fs::remove_dir_all(&dir).unwrap();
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
        let r = w.results.recv_timeout(Duration::from_secs(10)).unwrap();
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
                .kind;
            assert!(
                matches!(k, Kind::StripFrame { i: j, of: 4, .. } if j == i),
                "{k:?}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
