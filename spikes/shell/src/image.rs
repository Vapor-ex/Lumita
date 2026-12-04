//! Decoding with WIC: header and orientation, the embedded preview, and a screen-size decode.

use windows::core::{w, Interface, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::D2D::IWICImagingFactory2;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::VT_UI2;

pub struct Photo {
    pub frame: IWICBitmapFrameDecode,
    /// Stored pixel size (before orientation).
    pub width: u32,
    pub height: u32,
    /// EXIF orientation 1..8.
    pub orientation: u16,
}

impl Photo {
    /// Size as displayed (after orientation).
    pub fn display_size(&self) -> (u32, u32) {
        if self.orientation >= 5 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

pub fn factory() -> Result<IWICImagingFactory2> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER) }
}

pub fn open(f: &IWICImagingFactory2, path: &str) -> Result<Photo> {
    unsafe {
        let dec = f.CreateDecoderFromFilename(&HSTRING::from(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let frame = dec.GetFrame(0)?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        let orientation = read_orientation(&frame).unwrap_or(1);
        Ok(Photo { frame, width: w, height: h, orientation })
    }
}

fn read_orientation(frame: &IWICBitmapFrameDecode) -> Option<u16> {
    unsafe {
        let q = frame.GetMetadataQueryReader().ok()?;
        for name in [w!("/app1/ifd/{ushort=274}"), w!("/ifd/{ushort=274}")] {
            let mut v = PROPVARIANT::default();
            if q.GetMetadataByName(PCWSTR(name.0), &mut v).is_ok() {
                let raw = &v.Anonymous.Anonymous;
                if raw.vt == VT_UI2 {
                    return Some(raw.Anonymous.uiVal);
                }
            }
        }
        None
    }
}

fn to_pbgra(f: &IWICImagingFactory2, src: &IWICBitmapSource) -> Result<IWICBitmapSource> {
    unsafe {
        let conv = f.CreateFormatConverter()?;
        conv.Initialize(src, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        // Materialize now so the cost lands in the decode step, not in the first draw.
        let bmp = f.CreateBitmapFromSource(&conv, WICBitmapCacheOnLoad)?;
        bmp.cast()
    }
}

/// The small preview most cameras embed (EXIF thumbnail). None if the file has none.
pub fn embedded_preview(f: &IWICImagingFactory2, p: &Photo) -> Option<IWICBitmapSource> {
    unsafe {
        let t = p.frame.GetThumbnail().ok()?;
        to_pbgra(f, &t).ok()
    }
}

/// Decode at (about) the given size. JPEG uses DCT scaling through IWICBitmapSourceTransform when the
/// target is at least 2× smaller, which is much faster than a full decode.
pub fn decode_scaled(f: &IWICImagingFactory2, p: &Photo, max_w: u32, max_h: u32) -> Result<IWICBitmapSource> {
    unsafe {
        let (w, h) = (p.width, p.height);
        let (mw, mh) = if p.orientation >= 5 { (max_h, max_w) } else { (max_w, max_h) };
        let scale = (mw as f64 / w as f64).min(mh as f64 / h as f64).min(1.0);
        let (tw, th) = (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1));
        let src: IWICBitmapSource = p.frame.cast()?;
        let scaled: IWICBitmapSource = if (tw, th) == (w, h) {
            src
        } else {
            let s = f.CreateBitmapScaler()?;
            s.Initialize(&src, tw, th, WICBitmapInterpolationModeHighQualityCubic)?;
            s.cast()?
        };
        to_pbgra(f, &scaled)
    }
}
