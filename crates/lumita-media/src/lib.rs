//! Decoding, color, thumbnails and metadata. No UI (docs/plan.md).

pub mod color;
pub mod decode;
pub mod heif;
pub mod metadata;
pub mod orientation;
pub mod rotate;
pub mod tiles;

pub use decode::{Codec, Container, Image, Photo};
pub use orientation::Orientation;
