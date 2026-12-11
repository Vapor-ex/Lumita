//! What a photo file really is, judged by its first bytes. File names can lie: some apps save
//! JPEGs with a `.HEIC` name, and HEIC files sometimes arrive named `.jpg`. Opening, editing and
//! rotating go by content; saving still goes by name (so saving an edit makes the content match).

use std::io::Read;
use std::path::Path;

/// The formats Lumita treats differently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Jpeg,
    Png,
    /// HEIC/HEIF, read through libheif.
    Heif,
    /// Anything else (GIF, TIFF, WebP, RAW, …): Windows' decoders, or the RAW path, decide.
    Other,
}

/// The kind of the file at `path`, by content. Reads 12 bytes (which downloads a cloud-only
/// file, so call it only where the file is about to be read anyway). Falls back to the name
/// when the file cannot be read, so the decoder reports the real error.
pub fn kind(path: &Path) -> Kind {
    let mut head = Vec::with_capacity(12);
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.take(12).read_to_end(&mut head);
    }
    kind_of(&head, by_name(path))
}

/// The kind of a file whose name says `named`, from its first bytes.
pub fn kind_of(head: &[u8], named: Kind) -> Kind {
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Kind::Jpeg;
    }
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Kind::Png;
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        // An ISO media file: HEIF when its brand says so, or when its name does (libheif reads
        // more brands than this list; anything else ISO-based, like Canon's CR3, is not HEIF).
        let heif_brand = matches!(
            &head[8..12],
            b"heic"
                | b"heix"
                | b"heim"
                | b"heis"
                | b"hevc"
                | b"hevx"
                | b"hevm"
                | b"hevs"
                | b"mif1"
                | b"msf1"
        );
        return if heif_brand || named == Kind::Heif {
            Kind::Heif
        } else {
            Kind::Other
        };
    }
    if head.len() >= 12 { Kind::Other } else { named }
}

/// The kind a file's name suggests.
pub fn by_name(path: &Path) -> Kind {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("jpg" | "jpeg" | "jpe" | "jfif") => Kind::Jpeg,
        Some("png") => Kind::Png,
        Some("heic" | "heif" | "hif") => Kind::Heif,
        _ => Kind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JFIF: &[u8] = b"\xFF\xD8\xFF\xE0\x00\x10JFIF\x00\x01";
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0d";
    const HEIC: &[u8] = b"\x00\x00\x00\x18ftypheic";
    const CR3: &[u8] = b"\x00\x00\x00\x18ftypcrx ";
    const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00";

    #[test]
    fn content_wins_over_the_name() {
        // A JPEG an app saved as IMG_9992.HEIC.
        assert_eq!(kind_of(JFIF, Kind::Heif), Kind::Jpeg);
        // A HEIC that arrived named .jpg.
        assert_eq!(kind_of(HEIC, Kind::Jpeg), Kind::Heif);
        assert_eq!(kind_of(PNG, Kind::Jpeg), Kind::Png);
        assert_eq!(kind_of(GIF, Kind::Heif), Kind::Other);
    }

    #[test]
    fn iso_media_is_heif_only_by_brand_or_name() {
        assert_eq!(kind_of(CR3, Kind::Other), Kind::Other);
        assert_eq!(kind_of(CR3, Kind::Heif), Kind::Heif); // named .heic: let libheif try
    }

    #[test]
    fn unreadable_or_tiny_files_go_by_name() {
        assert_eq!(kind_of(&[], Kind::Heif), Kind::Heif);
        assert_eq!(kind_of(b"\x00\x01", Kind::Png), Kind::Png);
        assert_eq!(by_name(Path::new(r"C:\x\IMG_1.HEIC")), Kind::Heif);
        assert_eq!(by_name(Path::new("a.JPEG")), Kind::Jpeg);
        assert_eq!(by_name(Path::new("a.gif")), Kind::Other);
    }

    #[test]
    fn reads_the_file() {
        let d = std::env::temp_dir().join(format!("lumita-sniff-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("renamed.HEIC");
        std::fs::write(&p, [JFIF, &[0u8; 20]].concat()).unwrap();
        assert_eq!(kind(&p), Kind::Jpeg);
        assert_eq!(kind(&d.join("missing.heic")), Kind::Heif);
        let _ = std::fs::remove_dir_all(&d);
    }
}
