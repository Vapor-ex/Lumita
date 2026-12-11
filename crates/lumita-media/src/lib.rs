//! Decoding, color, thumbnails and metadata. No UI (docs/plan.md).

pub mod audio;
pub mod color;
pub mod decode;
pub mod edit;
pub mod exif;
pub mod export;
pub mod ffmpeg;
pub mod heif;
mod heif_rotate;
pub mod metadata;
pub mod orientation;
pub mod player;
pub mod raw;
pub mod rotate;
pub mod shell;
pub mod sniff;
pub mod tiles;
pub mod video;

pub use decode::{Codec, Container, Image, Photo};
pub use orientation::Orientation;
