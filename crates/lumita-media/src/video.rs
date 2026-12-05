//! Video files through FFmpeg (design §5.8; #20, #72): duration, size and rotation, frames at a
//! time (fast keyframe seek for scrubbing, exact seek on release), and the evenly spaced frames of
//! the filmstrip's frame strip. Playback with D3D11VA and audio builds on this (#20).

#![deny(clippy::undocumented_unsafe_blocks)] // FFI: every unsafe block states its invariant

use std::ffi::{CString, c_int};
use std::path::Path;

use crate::ffmpeg::{self, AV_NOPTS_VALUE, AVERROR_EAGAIN, AVSEEK_FLAG_BACKWARD, Api, sys::*};
use crate::{Image, Orientation};

#[derive(Clone, Debug, PartialEq)]
pub struct VideoInfo {
    /// Stored frame size (before rotation).
    pub width: u32,
    pub height: u32,
    /// Seconds.
    pub duration: f64,
    /// Frames per second (average), if known.
    pub fps: Option<f64>,
    /// How to turn frames upright (phones record sideways and tag a rotation).
    pub orientation: Orientation,
    pub has_audio: bool,
}

impl VideoInfo {
    pub fn display_size(&self) -> (u32, u32) {
        self.orientation.display_size(self.width, self.height)
    }
}

/// The orientation for a display matrix rotation (degrees counter-clockwise, as FFmpeg reports).
pub fn orientation_from_rotation(ccw_degrees: f64) -> Orientation {
    if !ccw_degrees.is_finite() {
        return Orientation::Normal;
    }
    let cw = ((-ccw_degrees / 90.0).round() as i64).rem_euclid(4);
    match cw {
        1 => Orientation::Rotate90,
        2 => Orientation::Rotate180,
        3 => Orientation::Rotate270,
        _ => Orientation::Normal,
    }
}

/// When the strip's `n` frames are taken: the middle of each of `n` equal parts.
pub fn strip_times(duration: f64, n: usize) -> Vec<f64> {
    (0..n)
        .map(|i| duration * (i as f64 + 0.5) / n as f64)
        .collect()
}

pub struct VideoFile {
    api: &'static Api,
    fmt: *mut AVFormatContext,
    dec: *mut AVCodecContext,
    stream: c_int,
    time_base: AVRational,
    pkt: *mut AVPacket,
    frame: *mut AVFrame,
    /// The last frame before the target, kept for exact seeks that run into the end.
    last: *mut AVFrame,
    info: VideoInfo,
}

// SAFETY: FFmpeg's format and codec contexts may move between threads but must not be used
// from two at once; `VideoFile` is not `Sync` and its methods take `&mut self`, so only its
// current owner (one decode worker) uses it.
unsafe impl Send for VideoFile {}

impl Drop for VideoFile {
    fn drop(&mut self) {
        // SAFETY: each object was allocated by FFmpeg in `open` and is freed once; the free
        // functions take a pointer to the pointer and null it, so a failed `open` (some still
        // null) is fine.
        unsafe {
            (self.api.av_frame_free)(&mut self.frame);
            (self.api.av_frame_free)(&mut self.last);
            (self.api.av_packet_free)(&mut self.pkt);
            (self.api.avcodec_free_context)(&mut self.dec);
            (self.api.avformat_close_input)(&mut self.fmt);
        }
    }
}

fn err(what: &str, code: c_int) -> String {
    format!("{what} failed ({code})")
}

impl VideoFile {
    pub fn open(path: &Path) -> Result<Self, String> {
        let api = ffmpeg::api().ok_or("video support (FFmpeg) is not installed")?;
        // FFmpeg's file protocol takes UTF-8 paths on Windows.
        let url =
            CString::new(path.to_str().ok_or("path is not Unicode")?).map_err(|e| e.to_string())?;
        // SAFETY: `fmt` is owned by `me` right after opening, so every early return drops it
        // through `Drop`. Stream and parameter pointers are read only while `fmt` is open, and
        // the stream index comes from `av_find_best_stream` (checked non-negative).
        unsafe {
            let mut fmt = std::ptr::null_mut();
            let r = (api.avformat_open_input)(
                &mut fmt,
                url.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if r < 0 {
                return Err(err("open", r));
            }
            let mut me = Self {
                api,
                fmt,
                dec: std::ptr::null_mut(),
                stream: -1,
                time_base: AVRational { num: 1, den: 1 },
                pkt: (api.av_packet_alloc)(),
                frame: (api.av_frame_alloc)(),
                last: (api.av_frame_alloc)(),
                info: VideoInfo {
                    width: 0,
                    height: 0,
                    duration: 0.0,
                    fps: None,
                    orientation: Orientation::Normal,
                    has_audio: false,
                },
            };
            let r = (api.avformat_find_stream_info)(fmt, std::ptr::null_mut());
            if r < 0 {
                return Err(err("stream info", r));
            }
            let v = (api.av_find_best_stream)(
                fmt,
                AVMediaType::AVMEDIA_TYPE_VIDEO,
                -1,
                -1,
                std::ptr::null_mut(),
                0,
            );
            if v < 0 {
                return Err("no video stream".into());
            }
            me.info.has_audio = (api.av_find_best_stream)(
                fmt,
                AVMediaType::AVMEDIA_TYPE_AUDIO,
                -1,
                v,
                std::ptr::null_mut(),
                0,
            ) >= 0;
            me.stream = v;
            let st = *(*fmt).streams.add(v as usize);
            let par = (*st).codecpar;
            me.time_base = (*st).time_base;
            let codec = (api.avcodec_find_decoder)((*par).codec_id);
            if codec.is_null() {
                return Err("no decoder for this video format".into());
            }
            me.dec = (api.avcodec_alloc_context3)(codec);
            (api.avcodec_parameters_to_context)(me.dec, par);
            let r = (api.avcodec_open2)(me.dec, codec, std::ptr::null_mut());
            if r < 0 {
                return Err(err("decoder", r));
            }
            me.info.width = (*par).width.max(0) as u32;
            me.info.height = (*par).height.max(0) as u32;
            me.info.duration = if (*fmt).duration > 0 {
                (*fmt).duration as f64 / 1_000_000.0
            } else if (*st).duration > 0 {
                (*st).duration as f64 * q(me.time_base)
            } else {
                0.0
            };
            // The stream's base rate; the average can be skewed by how the duration is counted.
            me.info.fps = [(*st).r_frame_rate, (*st).avg_frame_rate]
                .into_iter()
                .find(|r| r.num > 0 && r.den > 0)
                .map(q);
            let sd = (api.av_packet_side_data_get)(
                (*par).coded_side_data,
                (*par).nb_coded_side_data,
                AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
            );
            if !sd.is_null() && (*sd).size >= 36 {
                let deg = (api.av_display_rotation_get)((*sd).data as *const i32);
                me.info.orientation = orientation_from_rotation(deg);
            }
            Ok(me)
        }
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    /// The frame shown at `secs`, scaled to fit `max_w × max_h` (stored orientation, never
    /// enlarged), and its time. `exact: false` returns the keyframe at or before `secs` (fast,
    /// for scrubbing); `exact: true` decodes on to the frame that covers `secs`.
    pub fn frame_at(
        &mut self,
        secs: f64,
        exact: bool,
        max_w: u32,
        max_h: u32,
    ) -> Result<(Image, f64), String> {
        let api = self.api;
        let secs = secs.clamp(0.0, self.info.duration.max(0.0));
        let tb = q(self.time_base);
        let target = (secs / tb) as i64;
        let half_frame = self.info.fps.map_or(0.0, |f| 0.5 / f);
        // SAFETY: the contexts are open (`&mut self`). `last` keeps a counted reference to the
        // previous frame, so the frame returned at the end of the file is still valid (it was
        // once released early: the 0.1 crash at EOF).
        unsafe {
            (api.av_seek_frame)(self.fmt, self.stream, target, AVSEEK_FLAG_BACKWARD);
            (api.avcodec_flush_buffers)(self.dec);
            let mut last: Option<f64> = None;
            (api.av_frame_unref)(self.last);
            let mut draining = false;
            loop {
                // Pull every frame the decoder has, then feed it another packet.
                loop {
                    let r = (api.avcodec_receive_frame)(self.dec, self.frame);
                    if r == AVERROR_EAGAIN {
                        break;
                    }
                    if r < 0 {
                        // End of stream: the last decoded frame is the answer.
                        return match last {
                            Some(t) => Ok((self.convert(self.last, max_w, max_h)?, t)),
                            None => Err(err("decode", r)),
                        };
                    }
                    let pts = (*self.frame).best_effort_timestamp;
                    let t = if pts == AV_NOPTS_VALUE {
                        secs
                    } else {
                        pts as f64 * tb
                    };
                    if !exact || t + half_frame >= secs {
                        let img = self.convert(self.frame, max_w, max_h)?;
                        return Ok((img, t));
                    }
                    (api.av_frame_unref)(self.last);
                    (api.av_frame_ref)(self.last, self.frame);
                    last = Some(t);
                }
                if draining {
                    return Err("no frame".into());
                }
                let r = (api.av_read_frame)(self.fmt, self.pkt);
                if r < 0 {
                    (api.avcodec_send_packet)(self.dec, std::ptr::null()); // flush
                    draining = true;
                    continue;
                }
                if (*self.pkt).stream_index == self.stream {
                    (api.avcodec_send_packet)(self.dec, self.pkt);
                }
                (api.av_packet_unref)(self.pkt);
            }
        }
    }

    /// The frame strip: `n` frames at evenly spaced times (keyframes, so it is quick), each
    /// fitting `tile × tile`.
    pub fn strip(&mut self, n: usize, tile: u32) -> Vec<(f64, Image)> {
        strip_times(self.info.duration, n)
            .into_iter()
            .filter_map(|t| self.frame_at(t, false, tile, tile).ok())
            .map(|(img, t)| (t, img))
            .collect()
    }

    /// A decoded frame as BGRA, scaled to fit the box.
    fn convert(&self, frame: *const AVFrame, max_w: u32, max_h: u32) -> Result<Image, String> {
        let api = self.api;
        // SAFETY: `frame` is a decoded frame owned by `self` (checked for data). The scaler reads
        // its planes with their own strides and writes exactly `dh` rows of `stride` bytes into
        // `pixels`, allocated for that size; it is freed before returning.
        unsafe {
            let f = &*frame;
            if f.data[0].is_null() {
                return Err("empty frame".into());
            }
            let (w, h) = (f.width.max(1) as f64, f.height.max(1) as f64);
            let k = (f64::from(max_w) / w).min(f64::from(max_h) / h).min(1.0);
            let (dw, dh) = (
                ((w * k).round() as c_int).max(1),
                ((h * k).round() as c_int).max(1),
            );
            let sws = (api.sws_getContext)(
                f.width,
                f.height,
                AVPixelFormat(f.format),
                dw,
                dh,
                AVPixelFormat::AV_PIX_FMT_BGRA,
                SwsFlags::SWS_AREA.0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            if sws.is_null() {
                return Err("no pixel converter for this format".into());
            }
            let stride = dw as u32 * 4;
            let mut pixels = vec![0u8; (stride * dh as u32) as usize];
            let dst = [
                pixels.as_mut_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ];
            let dst_stride = [stride as c_int, 0, 0, 0];
            (api.sws_scale)(
                sws,
                f.data.as_ptr() as *const *const u8,
                f.linesize.as_ptr(),
                0,
                f.height,
                dst.as_ptr(),
                dst_stride.as_ptr(),
            );
            (api.sws_freeContext)(sws);
            // Video is opaque: BGRA from swscale already has alpha 255 (premultiplied as is).
            Ok(Image {
                width: dw as u32,
                height: dh as u32,
                stride,
                pixels,
            })
        }
    }
}

fn q(r: AVRational) -> f64 {
    if r.den == 0 {
        0.0
    } else {
        f64::from(r.num) / f64::from(r.den)
    }
}

/// Test helpers, also used by other crates' tests.
#[doc(hidden)]
pub mod testing {
    use super::*;
    use crate::ffmpeg::{AVERROR_EOF, AVFMT_GLOBALHEADER, AVIO_FLAG_WRITE};

    /// Write a test MP4 (MPEG-4 Part 2, FFmpeg's built-in encoder): `frames` frames at `fps`,
    /// one keyframe per second, frame `i` filled with brightness `20 + 7·i`.
    pub fn write_test_video(path: &Path, frames: i64, fps: i32) -> Result<(), String> {
        let api = ffmpeg::api().ok_or("no ffmpeg")?;
        let url = CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: (test helper) the frame's planes are written within `linesize × rows` as
        // allocated by `av_frame_get_buffer`; every context is freed before returning.
        unsafe {
            let mut oc = std::ptr::null_mut();
            (api.avformat_alloc_output_context2)(
                &mut oc,
                std::ptr::null_mut(),
                std::ptr::null(),
                url.as_ptr(),
            );
            if oc.is_null() {
                return Err("muxer".into());
            }
            let codec = (api.avcodec_find_encoder)(AVCodecID::AV_CODEC_ID_MPEG4);
            if codec.is_null() {
                return Err("mpeg4 encoder".into());
            }
            let st = (api.avformat_new_stream)(oc, std::ptr::null());
            let c = (api.avcodec_alloc_context3)(codec);
            (*c).width = 160;
            (*c).height = 120;
            (*c).time_base = AVRational { num: 1, den: fps };
            (*c).framerate = AVRational { num: fps, den: 1 };
            (*c).pix_fmt = AVPixelFormat::AV_PIX_FMT_YUV420P;
            (*c).gop_size = fps;
            if (*(*oc).oformat).flags & AVFMT_GLOBALHEADER != 0 {
                (*c).flags |= crate::ffmpeg::sys::AV_CODEC_FLAG_GLOBAL_HEADER as c_int;
            }
            let r = (api.avcodec_open2)(c, codec, std::ptr::null_mut());
            if r < 0 {
                return Err(err("encoder open", r));
            }
            (api.avcodec_parameters_from_context)((*st).codecpar, c);
            (*st).time_base = (*c).time_base;
            (api.avio_open)(&mut (*oc).pb, url.as_ptr(), AVIO_FLAG_WRITE);
            (api.avformat_write_header)(oc, std::ptr::null_mut());
            let mut frame = (api.av_frame_alloc)();
            (*frame).format = AVPixelFormat::AV_PIX_FMT_YUV420P.0;
            (*frame).width = 160;
            (*frame).height = 120;
            (api.av_frame_get_buffer)(frame, 0);
            let mut pkt = (api.av_packet_alloc)();
            let write = |f: *const AVFrame| {
                (api.avcodec_send_frame)(c, f);
                loop {
                    let r = (api.avcodec_receive_packet)(c, pkt);
                    if r == AVERROR_EAGAIN || r == AVERROR_EOF || r < 0 {
                        break;
                    }
                    (api.av_packet_rescale_ts)(pkt, (*c).time_base, (*st).time_base);
                    (*pkt).stream_index = (*st).index;
                    (api.av_interleaved_write_frame)(oc, pkt);
                }
            };
            for i in 0..frames {
                (api.av_frame_make_writable)(frame);
                let y = (20 + 7 * i).min(235) as u8;
                for (plane, value, rows) in [(0usize, y, 120), (1, 128, 60), (2, 128, 60)] {
                    let ls = (*frame).linesize[plane] as usize;
                    std::ptr::write_bytes((*frame).data[plane], value, ls * rows);
                }
                (*frame).pts = i;
                write(frame);
            }
            write(std::ptr::null());
            (api.av_write_trailer)(oc);
            (api.av_packet_free)(&mut pkt);
            (api.av_frame_free)(&mut frame);
            let mut c = c;
            (api.avcodec_free_context)(&mut c);
            (api.avio_closep)(&mut (*oc).pb);
            (api.avformat_free_context)(oc);
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::testing::write_test_video;
    use super::*;
    use std::path::PathBuf;

    /// Brightness of a frame's center (gray test frames: any channel).
    fn level(img: &Image) -> i32 {
        img.pixel(img.width / 2, img.height / 2)[1] as i32
    }

    /// Video-range Y to full-range RGB, as swscale converts it.
    fn expected(i: i64) -> i32 {
        let y = (20 + 7 * i).min(235) as f64;
        ((y - 16.0) * 255.0 / 219.0).round() as i32
    }

    #[test]
    fn rotation_mapping() {
        assert_eq!(orientation_from_rotation(-90.0), Orientation::Rotate90);
        assert_eq!(orientation_from_rotation(90.0), Orientation::Rotate270);
        assert_eq!(orientation_from_rotation(180.0), Orientation::Rotate180);
        assert_eq!(orientation_from_rotation(-0.0), Orientation::Normal);
        assert_eq!(orientation_from_rotation(f64::NAN), Orientation::Normal);
    }

    #[test]
    fn strip_times_are_centered() {
        assert_eq!(strip_times(10.0, 4), [1.25, 3.75, 6.25, 8.75]);
        assert!(strip_times(10.0, 0).is_empty());
    }

    #[test]
    fn open_seek_and_strip() {
        if !ffmpeg::available() {
            eprintln!(
                "FFmpeg DLLs not found: video test skipped (see docs/plan.md, Native libraries)"
            );
            return;
        }
        let dir: PathBuf =
            std::env::temp_dir().join(format!("lumita-video-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clip.mp4");
        write_test_video(&path, 30, 10).unwrap();

        let mut v = VideoFile::open(&path).unwrap();
        let info = v.info().clone();
        assert_eq!((info.width, info.height), (160, 120));
        assert!((info.duration - 3.0).abs() < 0.15, "{}", info.duration);
        assert_eq!(info.orientation, Orientation::Normal);
        assert!(!info.has_audio);
        assert!((info.fps.unwrap() - 10.0).abs() < 0.01, "{:?}", info.fps);

        // Exact seek: frame 15 at 1.5 s.
        let (img, t) = v.frame_at(1.5, true, 80, 80).unwrap();
        assert_eq!((img.width, img.height), (80, 60));
        assert!((t - 1.5).abs() < 0.06, "{t}");
        assert!(
            (level(&img) - expected(15)).abs() <= 4,
            "{} vs {}",
            level(&img),
            expected(15)
        );
        // Fast seek: the keyframe at or before 1.5 s (where keyframes fall is the encoder's
        // choice), and the pixels belong to the time reported.
        let (img, t) = v.frame_at(1.5, false, 80, 80).unwrap();
        assert!(t <= 1.5 + 1e-9, "{t}");
        let i = (t * 10.0).round() as i64;
        assert!((level(&img) - expected(i)).abs() <= 4);
        // Past the end: the last frame.
        let (_, t) = v.frame_at(99.0, true, 80, 80).unwrap();
        assert!(t > 2.8, "{t}");

        let strip = v.strip(3, 32);
        assert_eq!(strip.len(), 3);
        assert!(strip.windows(2).all(|w| w[0].0 <= w[1].0));
        assert_eq!((strip[0].1.width, strip[0].1.height), (32, 24));

        assert!(VideoFile::open(&dir.join("missing.mp4")).is_err());
        drop(v);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
