//! Decoding with Windows Imaging Component (WIC): header and orientation, the embedded preview,
//! the screen-size decode (scaled JPEG decoding at 1/2, 1/4, 1/8) and full-resolution tiles
//! (design §5.2, §9). Output is CPU pixels in premultiplied BGRA, ready for a GPU upload.

use std::path::Path;

use windows::Win32::Graphics::Imaging::D2D::IWICImagingFactory2;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Variant::VT_UI2;
use windows::core::{GUID, HSTRING, Interface, PCWSTR, Result, w};

use crate::color;
use crate::orientation::Orientation;
use crate::tiles::Rect;

/// Decoded pixels: 32 bits per pixel, premultiplied BGRA, rows `stride` bytes apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub pixels: Vec<u8>,
}

impl Image {
    /// The pixel at `(x, y)` as `[b, g, r, a]`.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = (y * self.stride + x * 4) as usize;
        [
            self.pixels[i],
            self.pixels[i + 1],
            self.pixels[i + 2],
            self.pixels[i + 3],
        ]
    }
}

/// The file's container format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Jpeg,
    Png,
    Gif,
    Bmp,
    Tiff,
    WebP,
    Heif,
    Other,
}

impl Container {
    fn from_guid(g: GUID) -> Self {
        match g {
            g if g == GUID_ContainerFormatJpeg => Self::Jpeg,
            g if g == GUID_ContainerFormatPng => Self::Png,
            g if g == GUID_ContainerFormatGif => Self::Gif,
            g if g == GUID_ContainerFormatBmp => Self::Bmp,
            g if g == GUID_ContainerFormatTiff => Self::Tiff,
            g if g == GUID_ContainerFormatWebp => Self::WebP,
            g if g == GUID_ContainerFormatHeif => Self::Heif,
            _ => Self::Other,
        }
    }
}

/// HEIC through libheif: the file, and its full decode once needed (libde265 has no scaled
/// decoding, so every stage after the thumbnail starts from the full image).
struct HeifPart {
    file: crate::heif::HeifFile,
    full: std::cell::OnceCell<IWICBitmapSource>,
}

/// An opened photo: header read, pixels not yet decoded.
pub struct Photo {
    /// The WIC frame; `None` for HEIC, which libheif decodes.
    frame: Option<IWICBitmapFrameDecode>,
    heif: Option<HeifPart>,
    /// Stored pixel size (before orientation).
    pub width: u32,
    pub height: u32,
    pub orientation: Orientation,
    pub container: Container,
    /// Embedded ICC profile; `None` means sRGB.
    profile: Option<IWICColorContext>,
    /// The file (for RAW: its embedded JPEG) that `frame` reads from memory (must outlive it).
    _bytes: Option<Vec<u8>>,
}

impl Photo {
    /// Size as displayed (after orientation).
    pub fn display_size(&self) -> (u32, u32) {
        self.orientation.display_size(self.width, self.height)
    }

    /// Camera, lens, exposure and place for the info panel.
    pub fn info(&self) -> crate::metadata::Info {
        match (&self.frame, &self.heif) {
            (Some(f), _) => unsafe { f.GetMetadataQueryReader() }
                .ok()
                .map(|q| crate::metadata::read_info(&q))
                .unwrap_or_default(),
            // HEIC: libheif hands over the EXIF block; WIC cannot read HEIC metadata.
            (None, Some(h)) => h
                .file
                .exif()
                .map(|t| crate::metadata::tiff_info(&t))
                .unwrap_or_default(),
            _ => Default::default(),
        }
    }

    /// EXIF date taken, `"YYYY:MM:DD HH:MM:SS"` (sorts as text), if the file has one.
    pub fn date_taken(&self) -> Option<String> {
        match (&self.frame, &self.heif) {
            (Some(f), _) => read_date_taken(f),
            (None, Some(h)) => h
                .file
                .exif()
                .and_then(|t| crate::metadata::tiff_date_taken(&t)),
            _ => None,
        }
    }

    /// Whether the photo carries its own color profile (for example Display P3).
    pub fn has_profile(&self) -> bool {
        self.profile.is_some()
    }
}

/// The JPEG reduction (1, 2, 4 or 8) to decode at for a target of `tw × th` stored pixels: the
/// largest one that still gives at least the target size, so quality never drops below it.
pub fn jpeg_reduction(w: u32, h: u32, tw: u32, th: u32) -> u32 {
    [8, 4, 2]
        .into_iter()
        .find(|&d| w.div_ceil(d) >= tw && h.div_ceil(d) >= th)
        .unwrap_or(1)
}

/// The WIC factory for one thread.
pub struct Codec {
    f: IWICImagingFactory2,
    /// The display's profile; `None` means sRGB.
    display: Option<IWICColorContext>,
}

impl Codec {
    /// Initializes COM on this thread (multithreaded, if not already initialized) and WIC.
    pub fn new() -> Result<Self> {
        unsafe {
            // S_FALSE or RPC_E_CHANGED_MODE: COM is already usable on this thread.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let f = CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER)?;
            Ok(Self { f, display: None })
        }
    }

    /// Convert to the display profile in this ICC file from now on (`None`: the display is
    /// sRGB). Call again when the window moves to another monitor.
    pub fn set_display_profile(&mut self, icc_file: Option<&Path>) -> Result<()> {
        self.display = icc_file.map(|p| color::from_file(&self.f, p)).transpose()?;
        Ok(())
    }

    /// Like [`Codec::set_display_profile`], from ICC bytes.
    pub fn set_display_profile_bytes(&mut self, icc: Option<&[u8]>) -> Result<()> {
        self.display = icc.map(|b| color::from_bytes(&self.f, b)).transpose()?;
        Ok(())
    }

    /// Read the header: size, orientation, format. Fast; no pixels are decoded.
    pub fn open(&self, path: &Path) -> Result<Photo> {
        // By content, not name: a JPEG saved as .HEIC opens as the JPEG it is (sniff.rs).
        let kind = crate::sniff::kind(path);
        if kind == crate::sniff::Kind::Heif {
            return self.open_heif(path);
        }
        if kind == crate::sniff::Kind::Other && crate::raw::is_raw(path) {
            return self.open_raw(path);
        }
        // Read the file into memory and decode from there, so Lumita never holds the file open:
        // rotating, deleting or another app saving the photo would otherwise fail with a sharing
        // violation while it is on screen.
        let bytes = std::fs::read(path).map_err(|e| {
            windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e.to_string())
        })?;
        unsafe {
            let stream = self.f.CreateStream()?;
            stream.InitializeFromMemory(&bytes)?;
            let dec = self.f.CreateDecoderFromStream(
                &stream,
                std::ptr::null(),
                WICDecodeMetadataCacheOnDemand,
            )?;
            let container = Container::from_guid(dec.GetContainerFormat()?);
            let frame = dec.GetFrame(0)?;
            let (mut w, mut h) = (0, 0);
            frame.GetSize(&mut w, &mut h)?;
            let orientation = Orientation::from_exif(read_orientation(&frame).unwrap_or(1));
            let profile = color::embedded_profile(&self.f, &frame);
            Ok(Photo {
                frame: Some(frame),
                heif: None,
                width: w,
                height: h,
                orientation,
                container,
                profile,
                // The stream reads from this buffer; moving the Vec keeps its heap allocation.
                _bytes: Some(bytes),
            })
        }
    }

    /// The EXIF date taken from the start of the file only (EXIF sits near the beginning of a
    /// JPEG), for sorting a folder without reading every photo whole. `None` for files without
    /// one, and for cloud files that are not on this PC (reading would download them).
    pub fn date_taken_of(&self, path: &Path) -> Option<String> {
        use std::io::Read;
        if crate::shell::is_cloud_only(path) {
            return None;
        }
        let mut head = Vec::with_capacity(128 * 1024);
        std::fs::File::open(path)
            .ok()?
            .take(128 * 1024)
            .read_to_end(&mut head)
            .ok()?;
        unsafe {
            let stream = self.f.CreateStream().ok()?;
            stream.InitializeFromMemory(&head).ok()?;
            let dec = self
                .f
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .ok()?;
            let frame = dec.GetFrame(0).ok()?;
            read_date_taken(&frame)
        }
    }

    /// RAW: the camera's embedded JPEG preview (LibRaw), opened like any JPEG, so scaled JPEG
    /// decoding, tiles and color management apply; the orientation comes from the RAW file.
    fn open_raw(&self, path: &Path) -> Result<Photo> {
        let fail = |e: String| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e);
        let raw = std::fs::read(path).map_err(|e| fail(e.to_string()))?;
        let jpeg = crate::raw::embedded_jpeg(&raw).map_err(fail)?;
        unsafe {
            let stream = self.f.CreateStream()?;
            stream.InitializeFromMemory(&jpeg)?;
            let dec = self.f.CreateDecoderFromStream(
                &stream,
                std::ptr::null(),
                WICDecodeMetadataCacheOnDemand,
            )?;
            let frame = dec.GetFrame(0)?;
            let (mut w, mut h) = (0, 0);
            frame.GetSize(&mut w, &mut h)?;
            let orientation = crate::raw::tiff_orientation(&raw)
                .or_else(|| read_orientation(&frame).map(Orientation::from_exif))
                .unwrap_or_default();
            let profile = color::embedded_profile(&self.f, &frame);
            Ok(Photo {
                frame: Some(frame),
                heif: None,
                width: w,
                height: h,
                orientation,
                container: Container::Jpeg,
                profile,
                // The stream reads from this buffer; moving the Vec keeps its heap allocation.
                _bytes: Some(jpeg),
            })
        }
    }

    /// HEIC/HEIF through libheif, which applies the file's rotation itself.
    fn open_heif(&self, path: &Path) -> Result<Photo> {
        let file = crate::heif::HeifFile::open(path)
            .map_err(|e| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e))?;
        let (width, height) = file.size();
        let profile = file
            .icc_profile()
            .and_then(|icc| color::from_bytes(&self.f, &icc).ok());
        Ok(Photo {
            frame: None,
            heif: Some(HeifPart {
                file,
                full: std::cell::OnceCell::new(),
            }),
            width,
            height,
            orientation: Orientation::Normal,
            container: Container::Heif,
            profile,
            _bytes: None,
        })
    }

    /// Pixels as a WIC source (for HEIC, decoded by libheif on first use).
    fn source(&self, p: &Photo) -> Result<IWICBitmapSource> {
        if let Some(f) = &p.frame {
            return f.cast();
        }
        let h = p
            .heif
            .as_ref()
            .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
        if let Some(s) = h.full.get() {
            return Ok(s.clone());
        }
        let img = h
            .file
            .decode()
            .map_err(|e| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e))?;
        let src: IWICBitmapSource = self.bitmap(&img)?.cast()?;
        let _ = h.full.set(src.clone());
        Ok(src)
    }

    fn bitmap(&self, img: &Image) -> Result<IWICBitmap> {
        unsafe {
            self.f.CreateBitmapFromMemory(
                img.width,
                img.height,
                &GUID_WICPixelFormat32bppPBGRA,
                img.stride,
                &img.pixels,
            )
        }
    }

    /// The small preview most cameras embed (EXIF thumbnail; HEIC thumbnail item), in stored
    /// orientation. `None` if the file has none.
    pub fn embedded_preview(&self, p: &Photo) -> Option<Image> {
        unsafe {
            let t: IWICBitmapSource = match (&p.frame, &p.heif) {
                (Some(f), _) => f.GetThumbnail().ok()?,
                (None, Some(h)) => self.bitmap(&h.file.thumbnail()?).ok()?.cast().ok()?,
                _ => return None,
            };
            self.finish(&t, Some(p)).ok()
        }
    }

    /// The stored-orientation target size for a `max_w × max_h` box in display orientation,
    /// never enlarged.
    fn target(p: &Photo, max_w: u32, max_h: u32) -> (u32, u32) {
        let (mw, mh) = if p.orientation.swaps_axes() {
            (max_h, max_w)
        } else {
            (max_w, max_h)
        };
        let (w, h) = (f64::from(p.width), f64::from(p.height));
        let scale = (f64::from(mw) / w).min(f64::from(mh) / h).min(1.0);
        (
            ((w * scale).round() as u32).max(1),
            ((h * scale).round() as u32).max(1),
        )
    }

    /// The cheapest decode that is at least `tw × th`: JPEG at a reduced scale when possible.
    fn reduced_source(&self, p: &Photo, tw: u32, th: u32) -> Result<IWICBitmapSource> {
        let (w, h) = (p.width, p.height);
        if p.container == Container::Jpeg {
            let d = jpeg_reduction(w, h, tw, th);
            if d > 1
                && let Some(reduced) = self.dct_scaled(p, w.div_ceil(d), h.div_ceil(d))
            {
                return Ok(reduced);
            }
        }
        self.source(p)
    }

    /// The viewer's screen-size stage: the photo decoded to **at least** fit `max_w × max_h`
    /// (display orientation) and at most about 2× larger, for the GPU to scale the rest of the
    /// way, which is cheaper than scaling on the CPU. In stored orientation; draw it with
    /// [`Orientation::matrix`].
    pub fn decode_screen(&self, p: &Photo, max_w: u32, max_h: u32) -> Result<Image> {
        let (tw, th) = Self::target(p, max_w, max_h);
        unsafe {
            let mut src = self.reduced_source(p, tw, th)?;
            let (mut sw, mut sh) = (0, 0);
            src.GetSize(&mut sw, &mut sh)?;
            // HEIC is decoded whole (libde265 cannot scale), so shrink it whenever it is clearly
            // larger: 12 MP at full size fills the GPU memory budget three times faster. Other
            // formats only when much larger; the GPU does the rest of the way.
            let limit = if p.container == Container::Heif {
                tw + tw / 4
            } else {
                tw * 2
            };
            if sw > limit {
                let s = self.f.CreateBitmapScaler()?;
                s.Initialize(&src, tw, th, WICBitmapInterpolationModeFant)?;
                src = s.cast()?;
            }
            self.finish(&src, Some(p))
        }
    }

    /// Decode the whole photo to exactly fit `max_w × max_h` (display orientation), never
    /// enlarged, for thumbnails and exports. In stored orientation.
    pub fn decode_scaled(&self, p: &Photo, max_w: u32, max_h: u32) -> Result<Image> {
        let (tw, th) = Self::target(p, max_w, max_h);
        unsafe {
            let mut src = self.reduced_source(p, tw, th)?;
            let (mut sw, mut sh) = (0, 0);
            src.GetSize(&mut sw, &mut sh)?;
            if (sw, sh) != (tw, th) {
                let s = self.f.CreateBitmapScaler()?;
                s.Initialize(&src, tw, th, WICBitmapInterpolationModeFant)?;
                src = s.cast()?;
            }
            self.finish(&src, Some(p))
        }
    }

    /// JPEG decoding at a reduced size through the decoder's own scaling (IDCT at 1/2, 1/4, 1/8).
    fn dct_scaled(&self, p: &Photo, w: u32, h: u32) -> Option<IWICBitmapSource> {
        unsafe {
            let t: IWICBitmapSourceTransform = p.frame.as_ref()?.cast().ok()?;
            let (mut cw, mut ch) = (w, h);
            t.GetClosestSize(&mut cw, &mut ch).ok()?;
            let mut fmt = GUID_WICPixelFormat24bppBGR;
            t.GetClosestPixelFormat(&mut fmt).ok()?;
            let bpp = match fmt {
                f if f == GUID_WICPixelFormat24bppBGR => 3,
                f if f == GUID_WICPixelFormat32bppBGR || f == GUID_WICPixelFormat32bppBGRA => 4,
                f if f == GUID_WICPixelFormat8bppGray => 1,
                _ => return None,
            };
            let stride = (cw * bpp).next_multiple_of(4);
            let mut buf = vec![0u8; (stride * ch) as usize];
            t.CopyPixels(
                std::ptr::null(),
                cw,
                ch,
                &fmt,
                WICBitmapTransformRotate0,
                stride,
                &mut buf,
            )
            .ok()?;
            let bmp = self
                .f
                .CreateBitmapFromMemory(cw, ch, &fmt, stride, &buf)
                .ok()?;
            bmp.cast().ok()
        }
    }

    /// Decode one region at full resolution, in stored pixels (a tile, see [`crate::tiles`]).
    pub fn decode_region(&self, p: &Photo, r: Rect) -> Result<Image> {
        unsafe {
            let c = self.f.CreateBitmapClipper()?;
            let rect = WICRect {
                X: r.x as i32,
                Y: r.y as i32,
                Width: r.w as i32,
                Height: r.h as i32,
            };
            c.Initialize(&self.source(p)?, &rect)?;
            self.finish(&c.cast()?, Some(p))
        }
    }

    /// Write pixels to a PNG file (lossless; for exports and tests).
    pub fn save_png(&self, img: &Image, path: &Path) -> Result<()> {
        unsafe {
            let stream = self.f.CreateStream()?;
            stream.InitializeFromFilename(
                &HSTRING::from(path.as_os_str()),
                windows::Win32::Foundation::GENERIC_WRITE.0,
            )?;
            let enc = self
                .f
                .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.ok_or(windows::Win32::Foundation::E_FAIL)?;
            frame.Initialize(None)?;
            frame.SetSize(img.width, img.height)?;
            let src = self.f.CreateBitmapFromMemory(
                img.width,
                img.height,
                &GUID_WICPixelFormat32bppPBGRA,
                img.stride,
                &img.pixels,
            )?;
            let mut pf = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut pf)?;
            frame.WriteSource(&src, std::ptr::null())?;
            frame.Commit()?;
            enc.Commit()
        }
    }

    /// Encode as JPEG in memory for library thumbnails: quality 0.85 keeps them crisp at about a
    /// third less space than 0.9, and they decode fast.
    pub fn encode_jpeg(&self, img: &Image) -> Result<Vec<u8>> {
        self.encode(img, false, 0.85, None)
    }

    /// The whole photo upright, in its own color space (not converted for the display): what an
    /// edit is saved from.
    pub fn decode_original(&self, p: &Photo) -> Result<Image> {
        let img = self.to_image(&self.source(p)?)?;
        if p.orientation == Orientation::Normal {
            return Ok(img);
        }
        unsafe {
            let r = self.f.CreateBitmapFlipRotator()?;
            r.Initialize(&self.bitmap(&img)?, transform_options(p.orientation))?;
            self.to_image(&r.cast()?)
        }
    }

    /// The photo's embedded ICC profile, if it has one (to carry into an edited copy).
    pub fn profile_bytes(&self, p: &Photo) -> Option<Vec<u8>> {
        let c = p.profile.as_ref()?;
        unsafe {
            if c.GetType().ok()? != WICColorContextProfile {
                return None;
            }
            // The binding cannot ask for the size with a null buffer: grow until it fits.
            let mut len = 64 * 1024;
            while len <= 16 * 1024 * 1024 {
                let mut buf = vec![0u8; len];
                let mut n = 0u32;
                if c.GetProfileBytes(&mut buf, &mut n).is_ok() && n as usize <= len {
                    buf.truncate(n as usize);
                    return Some(buf);
                }
                len = (n as usize).max(len * 2);
            }
            None
        }
    }

    /// Encode as JPEG (`quality` 0..1) or PNG in memory. A PNG carries `icc` as its profile (a
    /// JPEG's metadata is added afterwards, see [`crate::exif`]).
    pub fn encode(
        &self,
        img: &Image,
        png: bool,
        quality: f32,
        icc: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        use windows::Win32::System::Com::StructuredStorage::IPropertyBag2;
        use windows::Win32::System::Com::{STATFLAG_NONAME, STREAM_SEEK_SET};
        use windows::Win32::UI::Shell::SHCreateMemStream;
        unsafe {
            let mem = SHCreateMemStream(None).ok_or(windows::Win32::Foundation::E_OUTOFMEMORY)?;
            let container = if png {
                GUID_ContainerFormatPng
            } else {
                GUID_ContainerFormatJpeg
            };
            let enc = self.f.CreateEncoder(&container, std::ptr::null())?;
            enc.Initialize(&mem, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            let mut props: Option<IPropertyBag2> = None;
            enc.CreateNewFrame(&mut frame, &mut props)?;
            let frame = frame.ok_or(windows::Win32::Foundation::E_FAIL)?;
            if let (Some(bag), false) = (&props, png) {
                let mut name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
                // The type must be declared (VT_R4): left empty, the encoder reads the quality
                // as almost zero and the thumbnails come out banded.
                let opt = windows::Win32::System::Com::StructuredStorage::PROPBAG2 {
                    dwType: windows::Win32::System::Ole::PROPBAG2_TYPE_DATA.0 as u32,
                    vt: windows::Win32::System::Variant::VT_R4,
                    pstrName: windows::core::PWSTR(name.as_mut_ptr()),
                    ..Default::default()
                };
                let value = windows::Win32::System::Variant::VARIANT::from(quality.clamp(0.0, 1.0));
                let _ = bag.Write(1, &opt, &value);
            }
            frame.Initialize(props.as_ref())?;
            frame.SetSize(img.width, img.height)?;
            if let (true, Some(icc)) = (png, icc) {
                let ctx = color::from_bytes(&self.f, icc)?;
                frame.SetColorContexts(&[Some(ctx)])?;
            }
            let src = self.f.CreateBitmapFromMemory(
                img.width,
                img.height,
                &GUID_WICPixelFormat32bppPBGRA,
                img.stride,
                &img.pixels,
            )?;
            // Photos are opaque; a PNG keeps its transparency.
            let mut pf = if png {
                GUID_WICPixelFormat32bppBGRA
            } else {
                GUID_WICPixelFormat24bppBGR
            };
            frame.SetPixelFormat(&mut pf)?;
            let conv = self.f.CreateFormatConverter()?;
            conv.Initialize(
                &src,
                &pf,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            frame.WriteSource(&conv, std::ptr::null())?;
            frame.Commit()?;
            enc.Commit()?;
            let mut stat = Default::default();
            mem.Stat(&mut stat, STATFLAG_NONAME)?;
            let mut out = vec![0u8; stat.cbSize as usize];
            mem.Seek(0, STREAM_SEEK_SET, None)?;
            let mut read = 0u32;
            mem.Read(
                out.as_mut_ptr() as *mut _,
                out.len() as u32,
                Some(&mut read),
            )
            .ok()?;
            out.truncate(read as usize);
            Ok(out)
        }
    }

    /// Decode JPEG (or any WIC format) bytes from memory as premultiplied BGRA, unconverted
    /// (library thumbnails were converted when they were made).
    pub fn decode_bytes(&self, bytes: &[u8]) -> Result<Image> {
        unsafe {
            let stream = self.f.CreateStream()?;
            stream.InitializeFromMemory(bytes)?;
            let dec = self.f.CreateDecoderFromStream(
                &stream,
                std::ptr::null(),
                WICDecodeMetadataCacheOnDemand,
            )?;
            let frame: IWICBitmapSource = dec.GetFrame(0)?.cast()?;
            self.to_image(&frame)
        }
    }

    /// Turn stored pixels upright (for thumbnails and exports; the viewer rotates on the GPU).
    pub fn upright(&self, img: &Image, o: Orientation) -> Result<Image> {
        if o == Orientation::Normal {
            return Ok(img.clone());
        }
        unsafe {
            let src = self.f.CreateBitmapFromMemory(
                img.width,
                img.height,
                &GUID_WICPixelFormat32bppPBGRA,
                img.stride,
                &img.pixels,
            )?;
            let r = self.f.CreateBitmapFlipRotator()?;
            r.Initialize(&src, transform_options(o))?;
            self.finish(&r.cast()?, None)
        }
    }

    /// Color-convert pixels of photo `p` (if needed) and copy them out as premultiplied BGRA.
    ///
    /// A color profile never stops a photo from showing. Windows' color engine is stricter than
    /// most apps: it rejects some embedded profiles that browsers and Apple's apps accept, such as
    /// the compact sRGB profile some Apple apps write (a version 2 header with version 4 'mluc'
    /// and 'para' tags). Such a photo is shown as sRGB; if even that conversion fails (a broken
    /// display profile), the pixels are shown unconverted.
    fn finish(&self, src: &IWICBitmapSource, p: Option<&Photo>) -> Result<Image> {
        let source_profile = p.and_then(|p| p.profile.as_ref());
        if source_profile.is_none() && self.display.is_none() {
            return self.to_image(src); // sRGB on sRGB: nothing to convert
        }
        let to = match &self.display {
            Some(c) => c.clone(),
            None => color::srgb(&self.f)?,
        };
        if let Some(from) = source_profile
            && let Ok(img) = self.convert(src, from, &to)
        {
            return Ok(img);
        }
        // No embedded profile, or Windows rejected it: treat the photo as sRGB.
        match self.convert(src, &color::srgb(&self.f)?, &to) {
            Ok(img) => Ok(img),
            Err(_) => self.to_image(src),
        }
    }

    /// Convert `src` from one color profile to another and copy it out.
    fn convert(
        &self,
        src: &IWICBitmapSource,
        from: &IWICColorContext,
        to: &IWICColorContext,
    ) -> Result<Image> {
        unsafe {
            let bgra = self.f.CreateFormatConverter()?;
            bgra.Initialize(
                src,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            let t = self.f.CreateColorTransformer()?;
            t.Initialize(&bgra, from, to, &GUID_WICPixelFormat32bppBGRA)?;
            self.to_image(&t.cast()?)
        }
    }

    fn to_image(&self, src: &IWICBitmapSource) -> Result<Image> {
        unsafe {
            let conv = self.f.CreateFormatConverter()?;
            conv.Initialize(
                src,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            let (mut w, mut h) = (0, 0);
            conv.GetSize(&mut w, &mut h)?;
            let stride = w * 4;
            let mut pixels = vec![0u8; (stride * h) as usize];
            conv.CopyPixels(std::ptr::null(), stride, &mut pixels)?;
            Ok(Image {
                width: w,
                height: h,
                stride,
                pixels,
            })
        }
    }
}

/// WIC flip/rotate options that turn stored pixels upright. WIC flips first, then rotates.
fn transform_options(o: Orientation) -> WICBitmapTransformOptions {
    use Orientation::*;
    match o {
        Normal => WICBitmapTransformRotate0,
        MirrorHorizontal => WICBitmapTransformFlipHorizontal,
        Rotate180 => WICBitmapTransformRotate180,
        MirrorVertical => WICBitmapTransformFlipVertical,
        Transpose => WICBitmapTransformOptions(
            WICBitmapTransformRotate270.0 | WICBitmapTransformFlipHorizontal.0,
        ),
        Rotate90 => WICBitmapTransformRotate90,
        Transverse => WICBitmapTransformOptions(
            WICBitmapTransformRotate90.0 | WICBitmapTransformFlipHorizontal.0,
        ),
        Rotate270 => WICBitmapTransformRotate270,
    }
}

/// EXIF DateTimeOriginal ("YYYY:MM:DD HH:MM:SS", camera local time), if present.
fn read_date_taken(frame: &IWICBitmapFrameDecode) -> Option<String> {
    use windows::Win32::System::Variant::VT_LPSTR;
    unsafe {
        let q = frame.GetMetadataQueryReader().ok()?;
        for name in [
            w!("/app1/ifd/exif/{ushort=36867}"),
            w!("/ifd/exif/{ushort=36867}"),
        ] {
            let mut v = PROPVARIANT::default();
            if q.GetMetadataByName(PCWSTR(name.0), &mut v).is_ok() {
                let raw = &v.Anonymous.Anonymous;
                if raw.vt == VT_LPSTR && !raw.Anonymous.pszVal.is_null() {
                    let s = raw.Anonymous.pszVal.to_string().ok()?;
                    let s = s.trim_end_matches('\0').trim().to_string();
                    // Cameras without a clock write blanks or zeros.
                    if s.len() >= 19 && !s.starts_with("0000") && !s.starts_with(' ') {
                        return Some(s[..19].to_string());
                    }
                }
            }
        }
        None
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::orientation::tests::reference;
    use crate::tiles::tiles;
    use std::path::PathBuf;
    use windows::Win32::Foundation::GENERIC_WRITE;

    /// Library thumbnails keep their tones: a smooth gradient survives JPEG encoding at the
    /// thumbnail quality with thousands of colours and little error (a misread quality setting
    /// once produced 200-colour, banded thumbnails).
    #[test]
    fn jpeg_thumbnails_are_not_banded() {
        let c = Codec::new().unwrap();
        let (w, h) = (384u32, 256u32);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                pixels[o] = (x * 255 / (w - 1)) as u8;
                pixels[o + 1] = (y * 255 / (h - 1)) as u8;
                pixels[o + 2] = ((x + y) * 255 / (w + h - 2)) as u8;
                pixels[o + 3] = 255;
            }
        }
        let img = Image {
            width: w,
            height: h,
            stride: w * 4,
            pixels,
        };
        let jpeg = c.encode_jpeg(&img).unwrap();
        let back = c.decode_bytes(&jpeg).unwrap();
        let colours: std::collections::HashSet<[u8; 3]> = back
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| [p[0], p[1], p[2]])
            .collect();
        assert!(colours.len() > 5000, "only {} colours", colours.len());
        let err: u64 = img
            .pixels
            .iter()
            .zip(&back.pixels)
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum::<u64>()
            / img.pixels.len() as u64;
        assert!(err <= 3, "mean error {err}");
    }

    /// Expected color of the test gradient at stored pixel `(x, y)` of a `w × h` photo: red rises
    /// left to right, green top to bottom, blue constant.
    pub(crate) fn gradient(x: u32, y: u32, w: u32, h: u32) -> [u8; 3] {
        [(x * 255 / (w - 1)) as u8, (y * 255 / (h - 1)) as u8, 96]
    }

    fn bgr_buffer(w: u32, h: u32) -> (Vec<u8>, u32) {
        let stride = (w * 3).next_multiple_of(4);
        let mut buf = vec![0u8; (stride * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = gradient(x, y, w, h);
                let i = (y * stride + x * 3) as usize;
                buf[i..i + 3].copy_from_slice(&[b, g, r]);
            }
        }
        (buf, stride)
    }

    /// Write a test JPEG (gradient, EXIF orientation, optional embedded thumbnail) or PNG.
    pub(crate) fn write_test_photo(path: &Path, w: u32, h: u32, orientation: u16, thumb: bool) {
        let codec = Codec::new().unwrap();
        let f = &codec.f;
        let png = path.extension().is_some_and(|e| e == "png");
        unsafe {
            let stream = f.CreateStream().unwrap();
            stream
                .InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_WRITE.0)
                .unwrap();
            let fmt = if png {
                GUID_ContainerFormatPng
            } else {
                GUID_ContainerFormatJpeg
            };
            let enc = f.CreateEncoder(&fmt, std::ptr::null()).unwrap();
            enc.Initialize(&stream, WICBitmapEncoderNoCache).unwrap();
            let mut frame = None;
            enc.CreateNewFrame(&mut frame, std::ptr::null_mut())
                .unwrap();
            let frame = frame.unwrap();
            frame.Initialize(None).unwrap();
            frame.SetSize(w, h).unwrap();
            let mut pf = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut pf).unwrap();
            if !png {
                let q = frame.GetMetadataQueryWriter().unwrap();
                let v = PROPVARIANT::from(orientation);
                q.SetMetadataByName(w!("/app1/ifd/{ushort=274}"), &v)
                    .unwrap();
                if thumb {
                    let (tw, th) = (160, 120);
                    let (tb, ts) = bgr_buffer(tw, th);
                    let t = f
                        .CreateBitmapFromMemory(tw, th, &GUID_WICPixelFormat24bppBGR, ts, &tb)
                        .unwrap();
                    frame.SetThumbnail(&t).unwrap();
                }
            }
            let (buf, stride) = bgr_buffer(w, h);
            frame.WritePixels(h, stride, &buf).unwrap();
            frame.Commit().unwrap();
            enc.Commit().unwrap();
        }
    }

    pub(crate) struct TempDir(pub PathBuf);
    impl TempDir {
        pub(crate) fn new(name: &str) -> Self {
            let p =
                std::env::temp_dir().join(format!("lumita-media-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn near(px: [u8; 4], rgb: [u8; 3], tol: i32) -> bool {
        let [b, g, r, a] = px;
        a == 255
            && (r as i32 - rgb[0] as i32).abs() <= tol
            && (g as i32 - rgb[1] as i32).abs() <= tol
            && (b as i32 - rgb[2] as i32).abs() <= tol
    }

    #[test]
    fn jpeg_saved_as_heic_opens_rotates_and_edits_as_jpeg() {
        let d = TempDir::new("renamed");
        let jpg = d.0.join("a.jpg");
        write_test_photo(&jpg, 64, 48, 1, false);
        let heic = d.0.join("IMG_9992.HEIC");
        std::fs::rename(&jpg, &heic).unwrap();
        // No heif.dll needed: the content is a JPEG.
        let c = Codec::new().unwrap();
        let p = c.open(&heic).unwrap();
        assert_eq!((p.width, p.height), (64, 48));
        assert!(c.decode_scaled(&p, 32, 24).is_ok());
        assert!(crate::export::load(&c, &heic).is_ok());
        assert!(crate::rotate::can_rotate(&heic));
    }

    #[test]
    fn reduction_never_goes_below_target() {
        assert_eq!(jpeg_reduction(4000, 3000, 500, 375), 8);
        assert_eq!(jpeg_reduction(4000, 3000, 501, 375), 4);
        assert_eq!(jpeg_reduction(4000, 3000, 1000, 750), 4);
        assert_eq!(jpeg_reduction(4000, 3000, 1800, 1350), 2);
        assert_eq!(jpeg_reduction(4000, 3000, 2001, 1500), 1);
        assert_eq!(jpeg_reduction(4000, 3000, 4000, 3000), 1);
    }

    #[test]
    fn header_preview_and_scaled_decode() {
        let d = TempDir::new("jpeg");
        let path = d.0.join("phone.jpg");
        let (w, h) = (4000, 3000);
        write_test_photo(&path, w, h, 6, true);
        let c = Codec::new().unwrap();
        let p = c.open(&path).unwrap();
        assert_eq!((p.width, p.height, p.container), (w, h, Container::Jpeg));
        assert_eq!(p.orientation, Orientation::Rotate90);
        assert_eq!(p.display_size(), (3000, 4000));

        let pv = c.embedded_preview(&p).expect("embedded preview");
        assert_eq!((pv.width, pv.height), (160, 120));

        // Screen-size box in display orientation (portrait): 600 × 800 → stored 800 × 600.
        let img = c.decode_scaled(&p, 600, 800).unwrap();
        assert_eq!((img.width, img.height), (800, 600));
        for (x, y) in [(10, 10), (400, 300), (790, 590)] {
            let e = gradient(x * w / 800, y * h / 600, w, h);
            assert!(
                near(img.pixel(x, y), e, 12),
                "({x},{y}) {:?} vs {e:?}",
                img.pixel(x, y)
            );
        }
        // Screen stage: at least the target, at most 2× (here the 1/4 decode, 1000 × 750).
        let scr = c.decode_screen(&p, 600, 800).unwrap();
        assert_eq!((scr.width, scr.height), (1000, 750));
        assert!(near(scr.pixel(500, 375), gradient(2000, 1500, w, h), 12));
        // Never enlarged.
        let full = c.decode_scaled(&p, 10_000, 10_000).unwrap();
        assert_eq!((full.width, full.height), (w, h));
    }

    #[test]
    fn tiles_match_the_full_decode() {
        let d = TempDir::new("tiles");
        let path = d.0.join("big.jpg");
        let (w, h) = (1500, 1100);
        write_test_photo(&path, w, h, 1, false);
        let c = Codec::new().unwrap();
        let p = c.open(&path).unwrap();
        assert!(c.embedded_preview(&p).is_none());
        let full = c.decode_scaled(&p, w, h).unwrap();
        for t in tiles(w, h, Rect::new(0, 0, w, h), 0) {
            let img = c.decode_region(&p, t).unwrap();
            assert_eq!((img.width, img.height), (t.w, t.h));
            for (x, y) in [(0, 0), (t.w - 1, t.h - 1), (t.w / 2, t.h / 3)] {
                assert_eq!(
                    img.pixel(x, y),
                    full.pixel(t.x + x, t.y + y),
                    "{t:?} ({x},{y})"
                );
            }
        }
    }

    #[test]
    fn png_has_no_preview_and_upright_orientation() {
        let d = TempDir::new("png");
        let path = d.0.join("shot.png");
        write_test_photo(&path, 300, 200, 1, false);
        let c = Codec::new().unwrap();
        let p = c.open(&path).unwrap();
        assert_eq!(
            (p.container, p.orientation),
            (Container::Png, Orientation::Normal)
        );
        assert!(c.embedded_preview(&p).is_none());
        let img = c.decode_scaled(&p, 150, 150).unwrap();
        assert_eq!((img.width, img.height), (150, 100));
        assert!(near(img.pixel(0, 0), gradient(0, 0, 300, 200), 4));
    }

    #[test]
    fn upright_matches_exif_definitions() {
        let (w, h) = (5u32, 3u32);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                pixels[i..i + 4].copy_from_slice(&[x as u8 * 40, y as u8 * 80, 7, 255]);
            }
        }
        let img = Image {
            width: w,
            height: h,
            stride: w * 4,
            pixels,
        };
        let c = Codec::new().unwrap();
        for o in Orientation::ALL {
            let up = c.upright(&img, o).unwrap();
            assert_eq!((up.width, up.height), o.display_size(w, h), "{o:?}");
            for y in 0..h {
                for x in 0..w {
                    let (dx, dy) = reference(o, x, y, w, h);
                    assert_eq!(up.pixel(dx, dy), img.pixel(x, y), "{o:?} ({x},{y})");
                }
            }
        }
    }

    /// Timing check, run by hand: `cargo test -p lumita-media --release -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn scaled_jpeg_decode_is_faster() {
        let d = TempDir::new("bench");
        let path = d.0.join("12mp.jpg");
        write_test_photo(&path, 4032, 3024, 1, true);
        let c = Codec::new().unwrap();
        let time = |f: &dyn Fn()| {
            let t = std::time::Instant::now();
            for _ in 0..5 {
                f();
            }
            t.elapsed().as_secs_f64() * 1000.0 / 5.0
        };
        let p = c.open(&path).unwrap();
        let open = time(&|| drop(c.open(&path).unwrap()));
        let preview = time(&|| drop(c.embedded_preview(&p).unwrap()));
        let eighth = time(&|| drop(c.decode_scaled(&p, 504, 378).unwrap()));
        let screen = time(&|| drop(c.decode_scaled(&p, 1664, 1248).unwrap()));
        let full = time(&|| drop(c.decode_scaled(&p, 4032, 3024).unwrap()));
        let half = time(&|| drop(c.decode_scaled(&p, 2016, 1512).unwrap()));
        let quarter = time(&|| drop(c.decode_scaled(&p, 1008, 756).unwrap()));
        let screen_gpu = time(&|| drop(c.decode_screen(&p, 1664, 1248).unwrap()));
        println!("exact 1/2 {half:.1}, exact 1/4 {quarter:.1}, decode_screen 1664 {screen_gpu:.1}");
        let tile = time(&|| {
            drop(
                c.decode_region(&p, Rect::new(2048, 1536, 512, 512))
                    .unwrap(),
            )
        });
        println!(
            "12 MP JPEG, ms: open {open:.1}, preview {preview:.1}, 1/8 {eighth:.1}, screen (1/2 + Fant) {screen:.1}, full {full:.1}, tile {tile:.1}"
        );
        assert!(eighth < full / 3.0);
    }

    #[test]
    fn info_from_exif() {
        use windows::Win32::System::Com::CoTaskMemAlloc;
        use windows::Win32::System::Variant::{VARENUM, VT_LPSTR, VT_UI8, VT_VECTOR};
        unsafe fn text(s: &str) -> PROPVARIANT {
            let bytes: Vec<u8> = s.bytes().chain(std::iter::once(0)).collect();
            let mem = unsafe { CoTaskMemAlloc(bytes.len()) } as *mut u8;
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), mem, bytes.len()) };
            let mut v = PROPVARIANT::default();
            unsafe {
                (*v.Anonymous.Anonymous).vt = VT_LPSTR;
                (*v.Anonymous.Anonymous).Anonymous.pszVal = windows::core::PSTR(mem);
            }
            v
        }
        fn rat(n: u32, d: u32) -> u64 {
            (u64::from(d) << 32) | u64::from(n)
        }
        unsafe fn one(r: u64) -> PROPVARIANT {
            let mut v = PROPVARIANT::default();
            unsafe {
                (*v.Anonymous.Anonymous).vt = VT_UI8;
                (*v.Anonymous.Anonymous).Anonymous.uhVal = r;
            }
            v
        }
        unsafe fn many(rs: &[u64]) -> PROPVARIANT {
            let mem = unsafe { CoTaskMemAlloc(rs.len() * 8) } as *mut u64;
            unsafe { std::ptr::copy_nonoverlapping(rs.as_ptr(), mem, rs.len()) };
            let mut v = PROPVARIANT::default();
            unsafe {
                (*v.Anonymous.Anonymous).vt = VARENUM(VT_VECTOR.0 | VT_UI8.0);
                (*v.Anonymous.Anonymous).Anonymous.cauh.cElems = rs.len() as u32;
                (*v.Anonymous.Anonymous).Anonymous.cauh.pElems = mem;
            }
            v
        }
        let d = TempDir::new("info");
        let path = d.0.join("cam.jpg");
        let codec = Codec::new().unwrap();
        unsafe {
            let f = &codec.f;
            let stream = f.CreateStream().unwrap();
            stream
                .InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_WRITE.0)
                .unwrap();
            let enc = f
                .CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())
                .unwrap();
            enc.Initialize(&stream, WICBitmapEncoderNoCache).unwrap();
            let mut frame = None;
            enc.CreateNewFrame(&mut frame, std::ptr::null_mut())
                .unwrap();
            let frame = frame.unwrap();
            frame.Initialize(None).unwrap();
            frame.SetSize(16, 16).unwrap();
            let mut pf = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut pf).unwrap();
            let q = frame.GetMetadataQueryWriter().unwrap();
            let set = |name: &str, v: PROPVARIANT| {
                q.SetMetadataByName(&HSTRING::from(name), &v).unwrap();
            };
            set("/app1/ifd/{ushort=271}", text("Canon"));
            set("/app1/ifd/{ushort=272}", text("Canon EOS R6"));
            set("/app1/ifd/exif/{ushort=33437}", one(rat(28, 10)));
            set("/app1/ifd/exif/{ushort=33434}", one(rat(1, 250)));
            set("/app1/ifd/gps/{ushort=1}", text("S"));
            set(
                "/app1/ifd/gps/{ushort=2}",
                many(&[rat(33, 1), rat(51, 1), rat(36, 1)]),
            );
            let (buf, stride) = bgr_buffer(16, 16);
            frame.WritePixels(16, stride, &buf).unwrap();
            frame.Commit().unwrap();
            enc.Commit().unwrap();
        }
        let info = codec.open(&path).unwrap().info();
        assert_eq!(info.camera().as_deref(), Some("Canon EOS R6"));
        assert_eq!(info.exposure().as_deref(), Some("ƒ/2.8 · 1/250 s"));
        let lat = info.latitude.unwrap();
        assert!((lat + 33.86).abs() < 1e-9, "{lat}");
        assert_eq!(info.longitude, None);
    }

    #[test]
    fn date_taken_from_exif() {
        use windows::Win32::System::Com::CoTaskMemAlloc;
        use windows::Win32::System::Variant::VT_LPSTR;
        let d = TempDir::new("date");
        let path = d.0.join("dated.jpg");
        let codec = Codec::new().unwrap();
        unsafe {
            let f = &codec.f;
            let stream = f.CreateStream().unwrap();
            stream
                .InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_WRITE.0)
                .unwrap();
            let enc = f
                .CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())
                .unwrap();
            enc.Initialize(&stream, WICBitmapEncoderNoCache).unwrap();
            let mut frame = None;
            enc.CreateNewFrame(&mut frame, std::ptr::null_mut())
                .unwrap();
            let frame = frame.unwrap();
            frame.Initialize(None).unwrap();
            frame.SetSize(16, 16).unwrap();
            let mut pf = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut pf).unwrap();
            let text = b"2025:07:14 18:30:05\0";
            let mem = CoTaskMemAlloc(text.len()) as *mut u8;
            std::ptr::copy_nonoverlapping(text.as_ptr(), mem, text.len());
            let mut v = PROPVARIANT::default();
            (*v.Anonymous.Anonymous).vt = VT_LPSTR;
            (*v.Anonymous.Anonymous).Anonymous.pszVal = windows::core::PSTR(mem);
            let q = frame.GetMetadataQueryWriter().unwrap();
            q.SetMetadataByName(w!("/app1/ifd/exif/{ushort=36867}"), &v)
                .unwrap();
            let (buf, stride) = bgr_buffer(16, 16);
            frame.WritePixels(16, stride, &buf).unwrap();
            frame.Commit().unwrap();
            enc.Commit().unwrap();
        }
        let p = codec.open(&path).unwrap();
        assert_eq!(p.date_taken().as_deref(), Some("2025:07:14 18:30:05"));
        let plain = d.0.join("plain.png");
        write_test_photo(&plain, 16, 16, 1, false);
        assert_eq!(codec.open(&plain).unwrap().date_taken(), None);
    }

    #[test]
    fn missing_file_is_an_error() {
        let c = Codec::new().unwrap();
        assert!(c.open(Path::new(r"C:\definitely\not\here.jpg")).is_err());
    }
}
