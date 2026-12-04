//! Diagnostic: open and decode every photo and video in a folder the way the viewer does, and
//! report what fails and what is slow. Cloud files that are not on this PC are counted, never
//! read (reading would download them).
//!
//!     cargo run --release -p lumita-media --example scan -- <folder> [limit]

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use lumita_media::Codec;

// FILE_ATTRIBUTE_OFFLINE, _RECALL_ON_OPEN, _RECALL_ON_DATA_ACCESS.
const NOT_LOCAL: u32 = 0x1000 | 0x4_0000 | 0x40_0000;

fn ext(p: &Path) -> String {
    p.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("folder"));
    let limit: usize = args
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(usize::MAX);
    let codec = Codec::new().unwrap();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    entries.sort();
    let (mut ok, mut cloud, mut failed, mut videos) = (0, 0, 0, 0);
    let mut by_ext = std::collections::BTreeMap::<String, (u32, u32)>::new();
    for p in entries.iter().take(limit) {
        let e = ext(p);
        let attrs = std::fs::metadata(p)
            .map(|m| m.file_attributes())
            .unwrap_or(0);
        if attrs & NOT_LOCAL != 0 {
            cloud += 1;
            let t = Instant::now();
            match lumita_media::shell::thumbnail(p, 256) {
                Ok(img) => println!(
                    "CLOUD {}: shell thumbnail {}x{} in {:.0} ms",
                    name(p),
                    img.width,
                    img.height,
                    ms(t)
                ),
                Err(err) => println!("CLOUD {}: no shell thumbnail: {err}", name(p)),
            }
            let still = lumita_media::shell::is_cloud_only(p);
            println!("      still cloud-only after the thumbnail: {still}");
            by_ext.entry(format!("{e} (cloud only)")).or_default().0 += 1;
            continue;
        }
        if ["mov", "mp4", "m4v"].contains(&e.as_str()) {
            videos += 1;
            let t = Instant::now();
            let r = lumita_media::video::VideoFile::open(p)
                .map_err(|e| e.to_string())
                .and_then(|mut v| {
                    v.frame_at(0.0, false, 128, 128)
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                });
            match r {
                Ok(_) => by_ext.entry(e).or_default().0 += 1,
                Err(err) => {
                    by_ext.entry(e).or_default().1 += 1;
                    println!("VIDEO FAIL {} ({:.0} ms): {err}", name(p), ms(t));
                }
            }
            continue;
        }
        let t = Instant::now();
        let r = codec.open(p).and_then(|ph| {
            let (w, h) = ph.display_size();
            codec.decode_screen(&ph, 2400, 1600).map(|img| (w, h, img))
        });
        match r {
            Ok((w, h, img)) => {
                ok += 1;
                by_ext.entry(e).or_default().0 += 1;
                let took = ms(t);
                if took > 400.0 {
                    println!(
                        "SLOW {} {w}x{h} -> {}x{}: {took:.0} ms",
                        name(p),
                        img.width,
                        img.height
                    );
                }
            }
            Err(err) => {
                failed += 1;
                by_ext.entry(e).or_default().1 += 1;
                println!("FAIL {} ({:.0} ms): {err}", name(p), ms(t));
            }
        }
    }
    println!("\nphotos ok {ok}, failed {failed}, videos {videos}, cloud-only {cloud}");
    for (e, (good, bad)) in by_ext {
        println!("  {e:>18}: {good} ok, {bad} failed");
    }
}

fn name(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}
