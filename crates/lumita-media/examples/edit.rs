//! Time an edit end to end: `cargo run --release -p lumita-media --example edit -- <photo> [out]`
//! (`<photo>` may be `synthetic.heic`: a 12 MP test HEIC is made first). Loads the original,
//! renders a straighten + crop + look at preview size and at full size, and encodes it in the
//! photo's own format (to `out`, if given).

use std::time::Instant;

use lumita_media::edit::{Adjust, Crop, Edit, Look, render, shade_image, transform};
use lumita_media::export::{self, Format};

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(mut path) = args.first().map(std::path::PathBuf::from) else {
        eprintln!("usage: edit <photo> [out]");
        return;
    };
    if path.as_os_str() == "synthetic.heic" {
        let (w, h) = (4032u32, 3024u32);
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let n = ((x * 7 + y * 13) % 31) as u8;
                pixels.extend([(x / 16) as u8 ^ n, (y / 12) as u8, 128 + n, 255]);
            }
        }
        let img = lumita_media::Image {
            width: w,
            height: h,
            stride: w * 4,
            pixels,
        };
        let t = Instant::now();
        let bytes = lumita_media::heif::encode(&img, 88, None, None).unwrap();
        println!("make heic {:>6.0} ms", ms(t));
        path = std::env::temp_dir().join("lumita-synthetic.heic");
        std::fs::write(&path, bytes).unwrap();
    }
    let codec = lumita_media::Codec::new().unwrap();
    let t = Instant::now();
    let src = export::load(&codec, &path).unwrap();
    println!(
        "load      {:>6.0} ms  {}x{}",
        ms(t),
        src.image.width,
        src.image.height
    );
    let e = Edit {
        angle: 3.5,
        crop: Crop {
            x: 0.1,
            y: 0.1,
            w: 0.8,
            h: 0.8,
        },
        adjust: Adjust {
            exposure: 0.1,
            shadows: 0.3,
            vignette: 0.2,
            ..Adjust::default()
        },
        look: Look::Film,
        ..Edit::default()
    };
    let t = Instant::now();
    let geo = transform(&src.image, &e, e.crop, 1800, 1200);
    println!("geometry  {:>6.0} ms  {}x{}", ms(t), geo.width, geo.height);
    let t = Instant::now();
    let _ = shade_image(&geo, &e);
    println!("color     {:>6.0} ms", ms(t));
    let t = Instant::now();
    let img = render(&src.image, &e, e.crop, u32::MAX, u32::MAX);
    println!("full      {:>6.0} ms  {}x{}", ms(t), img.width, img.height);
    let format = Format::for_copy(&path);
    let t = Instant::now();
    let bytes = export::encode(&codec, &src, &e, format).unwrap();
    println!(
        "encode    {:>6.0} ms  {:?}, {} KB",
        ms(t),
        format,
        bytes.len() / 1024
    );
    if let Some(out) = args.get(1) {
        std::fs::write(out, bytes).unwrap();
    }
}
