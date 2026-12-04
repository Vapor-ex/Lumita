//! Diagnostic: print what the info panel shows for photos.
//!
//!     cargo run --release -p lumita-media --example info -- <photo>...

fn main() {
    let codec = lumita_media::Codec::new().unwrap();
    for p in std::env::args().skip(1) {
        let path = std::path::Path::new(&p);
        match codec.open(path) {
            Ok(ph) => {
                let i = ph.info();
                println!(
                    "{}: {:?} | {:?} | lens {:?} | {:?} | date {:?}",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    i.camera(),
                    i.exposure(),
                    i.lens,
                    i.location().map(|_| "(location present)"),
                    ph.date_taken()
                );
            }
            Err(e) => println!("{p}: {e}"),
        }
    }
}
