//! Diagnostic: play a video for a few seconds (muted) the way the viewer does, and report the
//! decoder (GPU or CPU), the frame rate achieved and how the clock advanced.
//!
//!     cargo run --release -p lumita-media --example play -- <video> [seconds] [--sound]

use std::sync::Mutex;
use std::time::{Duration, Instant};

use lumita_media::player::Player;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = std::path::PathBuf::from(args.next().expect("video"));
    let secs: f64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(3.0);
    let sound = std::env::args().any(|a| a == "--sound");
    let (tx, woken) = std::sync::mpsc::channel::<()>();
    let tx = Mutex::new(tx);
    let opened = Instant::now();
    let p = Player::open(&path, 1920, 1080, move || {
        let _ = tx.lock().map(|t| t.send(()));
    })
    .expect("open");
    let info = p.info().clone();
    println!(
        "{}x{} {:.1} s, {:?} fps, sound: {}, opened in {:.0} ms",
        info.width,
        info.height,
        info.duration,
        info.fps,
        p.has_sound(),
        opened.elapsed().as_secs_f64() * 1000.0
    );
    p.set_muted(!sound);
    p.play();
    let start = Instant::now();
    let (mut frames, mut late, mut size) = (0u32, 0u32, (0, 0));
    while start.elapsed() < Duration::from_secs_f64(secs) {
        if woken.recv_timeout(Duration::from_millis(200)).is_ok()
            && let Some(f) = p.take_frame()
        {
            frames += 1;
            size = (f.image.width, f.image.height);
            if p.position() - f.time > 0.05 {
                late += 1;
            }
        }
    }
    let wall = start.elapsed().as_secs_f64();
    println!(
        "decoder: {}, {frames} frames in {wall:.2} s = {:.1} fps ({late} late by >50 ms), {}x{}",
        if p.hardware() { "GPU (D3D11VA)" } else { "CPU" },
        f64::from(frames) / wall,
        size.0,
        size.1
    );
    println!(
        "clock at {:.2} s after {wall:.2} s of wall time",
        p.position()
    );
}
