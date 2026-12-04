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
    /// Filmstrip thumbnail fitting `n × n`.
    Thumb(u32),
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
                    let Ok(photo) = codec.open(&req.path) else {
                        continue;
                    };
                    let image = match req.kind {
                        Kind::Preview => codec
                            .embedded_preview(&photo)
                            .map(Ok)
                            .unwrap_or_else(|| codec.decode_scaled(&photo, 320, 320)),
                        Kind::Screen(w, h) => codec.decode_screen(&photo, w, h),
                        Kind::Thumb(n) => codec
                            .embedded_preview(&photo)
                            .map(Ok)
                            .unwrap_or_else(|| codec.decode_scaled(&photo, n, n)),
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
}
