//! Diagnostic: index a folder into a library at a given data folder and report progress.
//!
//!     cargo run --release -p lumita-core --example index -- <data dir> <source> [seconds]

use std::time::{Duration, Instant};

fn main() {
    let mut args = std::env::args().skip(1);
    let data = std::path::PathBuf::from(args.next().expect("data dir"));
    let source = std::path::PathBuf::from(args.next().expect("source"));
    let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(60);
    let lib = lumita_core::library::Library::open(&data, || {}).expect("open");
    let start = Instant::now();
    lib.set_sources(vec![source]);
    let mut last = Instant::now();
    let mut scanned_at = None;
    while start.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_millis(200));
        let p = lib.progress();
        if scanned_at.is_none() && p.total > 0 && !p.scanning {
            scanned_at = Some(start.elapsed());
            println!(
                "scan done: {} files in {:.1} s",
                p.total,
                start.elapsed().as_secs_f64()
            );
        }
        if last.elapsed() > Duration::from_secs(5) {
            last = Instant::now();
            println!(
                "{:5.1} s: {} / {} indexed",
                start.elapsed().as_secs_f64(),
                p.indexed,
                p.total
            );
        }
        if p.total > 0 && p.indexed == p.total {
            break;
        }
    }
    let p = lib.progress();
    let t = start.elapsed().as_secs_f64();
    println!(
        "end {t:.1} s: {} / {} indexed; folders {}",
        p.indexed,
        p.total,
        lib.folders().len()
    );
}
