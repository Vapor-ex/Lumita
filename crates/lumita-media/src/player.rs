//! Video playback (design §5.8, #20). One thread reads the file and decodes: video on the GPU
//! (D3D11VA) when the codec and GPU allow, else on the CPU with several threads; frames are
//! scaled to the size they are shown at and queued a few ahead. Audio is resampled to the output
//! device's format and played through WASAPI ([`crate::audio`]); its clock drives the pictures.
//! Without sound, a wall clock does. A small presenter thread wakes the viewer exactly when the
//! next picture is due.

#![deny(clippy::undocumented_unsafe_blocks)] // FFI: every unsafe block states its invariant

use std::collections::VecDeque;
use std::ffi::{CString, c_int};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::audio::{AudioOut, CHANNELS};
use crate::ffmpeg::{self, AV_NOPTS_VALUE, AVSEEK_FLAG_BACKWARD, Api, sys::*};
use crate::video::VideoInfo;
use crate::{Image, Orientation};

/// Pictures decoded ahead.
const QUEUE: usize = 6;
/// Audio decoded ahead (seconds).
const AUDIO_AHEAD: f64 = 0.4;

/// A picture and when it is shown (media seconds).
pub struct Frame {
    pub time: f64,
    pub image: Image,
}

#[derive(Default)]
struct State {
    frames: VecDeque<Frame>,
    playing: bool,
    /// A seek to perform: (seconds, exact).
    seek: Option<(f64, bool)>,
    /// Pictures before this time are dropped after a seek (exact seeks).
    min_time: f64,
    /// While paused, the next picture is shown (the first one, and the first after a seek).
    show_one: bool,
    /// The decoder reached the end of the file.
    eof: bool,
    /// Wall clock: media time at `since` (used without sound, or once the sound has ended).
    wall: (f64, Option<Instant>),
    /// The box pictures are scaled to fit (stored orientation).
    target: (u32, u32),
    quit: bool,
    /// Whether the decoder uses the GPU (for logs and tests).
    hardware: bool,
}

struct Shared {
    state: Mutex<State>,
    /// Wakes the decoder (queue has room, seek, quit) and the presenter (play, new frames).
    changed: Condvar,
}

pub struct Player {
    info: VideoInfo,
    shared: Arc<Shared>,
    audio: Option<AudioOut>,
    threads: Vec<JoinHandle<()>>,
    looped: Arc<AtomicBool>,
}

impl Drop for Player {
    fn drop(&mut self) {
        if let Ok(mut s) = self.shared.state.lock() {
            s.quit = true;
        }
        self.shared.changed.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Clips up to this long loop; longer videos stop at the end (design §5.8).
pub const LOOP_UP_TO: f64 = 30.0;

impl Player {
    /// Open `path` for playback, paused at the start. Pictures are scaled to fit `w × h` (in
    /// display orientation). `wake` is called whenever a new picture is due.
    pub fn open(
        path: &Path,
        w: u32,
        h: u32,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let api = ffmpeg::api().ok_or("video support (FFmpeg) is not installed")?;
        let mut dec = Decoder::open(api, path)?;
        let info = dec.info.clone();
        let target = if info.orientation.swaps_axes() {
            (h, w)
        } else {
            (w, h)
        };
        let audio = if dec.audio.is_some() {
            AudioOut::open()
        } else {
            None
        };
        if let Some(a) = &audio {
            dec.set_audio_rate(a.rate)?;
        } else {
            dec.drop_audio();
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                target,
                hardware: dec.hardware,
                show_one: true,
                ..Default::default()
            }),
            changed: Condvar::new(),
        });
        let looped = Arc::new(AtomicBool::new(false));
        let feed = audio.as_ref().map(|a| (a.feed.clone(), a.rate));
        let mut threads = Vec::new();
        {
            let shared = shared.clone();
            let feed = feed.clone();
            let looped = looped.clone();
            let duration = info.duration;
            threads.push(
                std::thread::Builder::new()
                    .name("lumita-video".into())
                    .spawn(move || dec.run(&shared, feed, duration, &looped))
                    .map_err(|e| e.to_string())?,
            );
        }
        {
            let shared = shared.clone();
            threads.push(
                std::thread::Builder::new()
                    .name("lumita-present".into())
                    .spawn(move || present(&shared, feed, wake))
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(Self {
            info,
            shared,
            audio,
            threads,
            looped,
        })
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    pub fn orientation(&self) -> Orientation {
        self.info.orientation
    }

    /// Whether frames are decoded on the GPU.
    pub fn hardware(&self) -> bool {
        self.shared.state.lock().is_ok_and(|s| s.hardware)
    }

    pub fn is_playing(&self) -> bool {
        self.shared.state.lock().is_ok_and(|s| s.playing)
    }

    pub fn play(&self) {
        self.set_playing(true);
    }

    pub fn pause(&self) {
        self.set_playing(false);
    }

    fn set_playing(&self, on: bool) {
        let now = self.position();
        if let Ok(mut s) = self.shared.state.lock() {
            if on && s.eof && s.frames.is_empty() {
                // Play again from the start after the end.
                s.seek = Some((0.0, true));
            }
            s.playing = on;
            s.wall = (now, on.then(Instant::now));
        }
        if let Some(a) = &self.audio
            && let Ok(mut f) = a.feed.lock()
        {
            f.playing = on;
        }
        self.shared.changed.notify_all();
    }

    pub fn muted(&self) -> bool {
        self.audio
            .as_ref()
            .is_some_and(|a| a.feed.lock().is_ok_and(|f| f.muted))
    }

    pub fn set_muted(&self, muted: bool) {
        if let Some(a) = &self.audio
            && let Ok(mut f) = a.feed.lock()
        {
            f.muted = muted;
        }
    }

    pub fn has_sound(&self) -> bool {
        self.audio.is_some()
    }

    /// Go to `secs`: `exact` decodes on to that frame; otherwise the keyframe before it shows at
    /// once (scrubbing).
    pub fn seek(&self, secs: f64, exact: bool) {
        let secs = secs.clamp(0.0, self.info.duration.max(0.0));
        if let Ok(mut s) = self.shared.state.lock() {
            s.seek = Some((secs, exact));
            s.show_one = true;
            s.frames.clear();
            s.eof = false;
            s.wall = (secs, s.playing.then(Instant::now));
        }
        if let Some(a) = &self.audio
            && let Ok(mut f) = a.feed.lock()
        {
            f.reset(secs);
        }
        self.shared.changed.notify_all();
    }

    /// The media time on screen now (seconds).
    pub fn position(&self) -> f64 {
        let feed = self.audio.as_ref().map(|a| (a.feed.clone(), a.rate));
        self.shared
            .state
            .lock()
            .map(|s| clock(&s, feed.as_ref()))
            .unwrap_or(0.0)
    }

    /// Whether playback reached the end (long videos stop there).
    pub fn ended(&self) -> bool {
        self.shared
            .state
            .lock()
            .is_ok_and(|s| s.eof && s.frames.is_empty() && !s.playing)
    }

    /// Whether the clip looped since the last call (short clips loop at the end).
    pub fn take_looped(&self) -> bool {
        self.looped.swap(false, Ordering::AcqRel)
    }

    /// The newest picture that is due now, dropping older ones; while paused, the first queued
    /// picture (after a seek).
    pub fn take_frame(&self) -> Option<Frame> {
        let feed = self.audio.as_ref().map(|a| (a.feed.clone(), a.rate));
        let mut s = self.shared.state.lock().ok()?;
        let now = clock(&s, feed.as_ref());
        let mut out = None;
        if !s.playing {
            if s.show_one {
                out = s.frames.pop_front();
                s.show_one = out.is_none();
            }
        } else {
            while s.frames.front().is_some_and(|f| f.time <= now + 0.004) {
                out = s.frames.pop_front();
            }
        }
        if out.is_some() {
            self.shared.changed.notify_all();
        }
        out
    }

    /// Scale pictures to fit `w × h` (display orientation) from now on (window resized).
    pub fn set_size(&self, w: u32, h: u32) {
        let t = if self.info.orientation.swaps_axes() {
            (h, w)
        } else {
            (w, h)
        };
        if let Ok(mut s) = self.shared.state.lock() {
            s.target = t;
        }
    }
}

/// The playback clock: the sound's, while there is sound; else the wall clock.
fn clock(s: &State, feed: Option<&(Arc<Mutex<crate::audio::Feed>>, u32)>) -> f64 {
    let wall = match s.wall {
        (t, Some(since)) => t + since.elapsed().as_secs_f64(),
        (t, None) => t,
    };
    if let Some((f, rate)) = feed
        && let Ok(f) = f.lock()
    {
        // The sound leads once it plays; before its first sample, hold at the start.
        if let Some(t) = f.clock(*rate)
            && !(s.eof && f.ring.is_empty())
        {
            return t;
        }
        if s.playing && f.clock(*rate).is_none() && !s.eof {
            return f.base;
        }
    }
    wall
}

/// Wake the viewer when the next queued picture is due. A picture the viewer has not taken yet
/// (a wake can be missed while it is busy) is announced again after a short while.
fn present(shared: &Shared, feed: Option<(Arc<Mutex<crate::audio::Feed>>, u32)>, wake: impl Fn()) {
    const AGAIN: Duration = Duration::from_millis(30);
    let mut last: Option<(f64, Instant)> = None;
    let Ok(mut s) = shared.state.lock() else {
        return;
    };
    loop {
        if s.quit {
            return;
        }
        let due = match s.frames.front().map(|f| f.time) {
            Some(t) if !s.playing => s.show_one.then_some((t, Duration::ZERO)),
            Some(t) => {
                let now = clock(&s, feed.as_ref());
                Some((t, Duration::from_secs_f64((t - now - 0.004).max(0.0))))
            }
            None => None,
        };
        let wait = match due {
            Some((t, Duration::ZERO)) => {
                let fresh = last.is_none_or(|(lt, at)| lt != t || at.elapsed() >= AGAIN);
                if fresh {
                    last = Some((t, Instant::now()));
                    drop(s);
                    wake();
                    s = match shared.state.lock() {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                    continue;
                }
                Duration::from_millis(2)
            }
            Some((_, until)) => until.min(Duration::from_millis(50)),
            None => Duration::from_millis(50),
        };
        s = match shared.changed.wait_timeout(s, wait) {
            Ok((g, _)) => g,
            Err(_) => return,
        };
    }
}

struct AudioDec {
    dec: *mut AVCodecContext,
    stream: c_int,
    tb: f64,
    swr: *mut SwrContext,
    rate: u32,
}

struct Decoder {
    api: &'static Api,
    fmt: *mut AVFormatContext,
    dec: *mut AVCodecContext,
    stream: c_int,
    tb: f64,
    hw: *mut AVBufferRef,
    hardware: bool,
    audio: Option<AudioDec>,
    pkt: *mut AVPacket,
    /// Video packets read while the picture queue was full (reading goes on to feed the sound);
    /// compressed, so small, unlike decoded pictures.
    pending: VecDeque<*mut AVPacket>,
    frame: *mut AVFrame,
    sw: *mut AVFrame,
    sws: Option<(*mut SwsContext, [c_int; 5])>,
    info: VideoInfo,
}

// SAFETY: a `Decoder` owns FFmpeg contexts that may move between threads but not be shared; it
// is created on the caller's thread, moved once into the decode thread, and used only there
// (it is not `Sync`, and nothing else keeps its pointers).
unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        let api = self.api;
        // SAFETY: every context and buffer was allocated by FFmpeg for this decoder and is freed
        // once; the free functions null the pointer they are given.
        unsafe {
            if let Some((sws, _)) = self.sws.take() {
                (api.sws_freeContext)(sws);
            }
            self.drop_audio();
            self.clear_pending();
            (api.av_frame_free)(&mut self.frame);
            (api.av_frame_free)(&mut self.sw);
            (api.av_packet_free)(&mut self.pkt);
            (api.avcodec_free_context)(&mut self.dec);
            (api.av_buffer_unref)(&mut self.hw);
            (api.avformat_close_input)(&mut self.fmt);
        }
    }
}

/// FFmpeg asks which pixel format to decode to: the GPU's when offered.
///
/// # Safety
/// Called by FFmpeg with `fmts` pointing to a list terminated by `AV_PIX_FMT_NONE` (its
/// `get_format` contract).
unsafe extern "C" fn pick_format(
    _ctx: *mut AVCodecContext,
    mut fmts: *const AVPixelFormat,
) -> AVPixelFormat {
    // SAFETY: reads stop at the `AV_PIX_FMT_NONE` terminator FFmpeg guarantees.
    unsafe {
        let first = *fmts;
        while *fmts != AVPixelFormat::AV_PIX_FMT_NONE {
            if *fmts == AVPixelFormat::AV_PIX_FMT_D3D11 {
                return AVPixelFormat::AV_PIX_FMT_D3D11;
            }
            fmts = fmts.add(1);
        }
        first
    }
}

fn q(r: AVRational) -> f64 {
    if r.den == 0 {
        0.0
    } else {
        f64::from(r.num) / f64::from(r.den)
    }
}

impl Decoder {
    fn open(api: &'static Api, path: &Path) -> Result<Self, String> {
        // VideoFile reads the header (size, rotation, duration) the same way.
        let info = crate::video::VideoFile::open(path)?.info().clone();
        let url =
            CString::new(path.to_str().ok_or("path is not Unicode")?).map_err(|e| e.to_string())?;
        // SAFETY: the format context is owned by `me` as soon as it is open, so every early
        // return frees it through `Drop`. Streams are read by indices `av_find_best_stream`
        // returned (checked non-negative); the GPU device reference is counted.
        unsafe {
            let mut fmt = std::ptr::null_mut();
            if (api.avformat_open_input)(
                &mut fmt,
                url.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) < 0
            {
                return Err("open failed".into());
            }
            let mut me = Self {
                api,
                fmt,
                dec: std::ptr::null_mut(),
                stream: -1,
                tb: 0.0,
                hw: std::ptr::null_mut(),
                hardware: false,
                audio: None,
                pkt: (api.av_packet_alloc)(),
                pending: VecDeque::new(),
                frame: (api.av_frame_alloc)(),
                sw: (api.av_frame_alloc)(),
                sws: None,
                info,
            };
            (api.avformat_find_stream_info)(fmt, std::ptr::null_mut());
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
            me.stream = v;
            let st = *(*fmt).streams.add(v as usize);
            me.tb = q((*st).time_base);
            let codec = (api.avcodec_find_decoder)((*(*st).codecpar).codec_id);
            if codec.is_null() {
                return Err("no decoder for this video format".into());
            }
            me.dec = (api.avcodec_alloc_context3)(codec);
            (api.avcodec_parameters_to_context)(me.dec, (*st).codecpar);
            // The GPU decoder when there is one; CPU threads otherwise (and for the fallback).
            let mut hw = std::ptr::null_mut();
            if (api.av_hwdevice_ctx_create)(
                &mut hw,
                AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            ) >= 0
            {
                (*me.dec).hw_device_ctx = (api.av_buffer_ref)(hw);
                (*me.dec).get_format = Some(pick_format);
                me.hw = hw;
            }
            (*me.dec).thread_count = 0; // automatic
            if (api.avcodec_open2)(me.dec, codec, std::ptr::null_mut()) < 0 {
                return Err("decoder failed".into());
            }
            // Audio, if any.
            let a = (api.av_find_best_stream)(
                fmt,
                AVMediaType::AVMEDIA_TYPE_AUDIO,
                -1,
                v,
                std::ptr::null_mut(),
                0,
            );
            if a >= 0 {
                let ast = *(*fmt).streams.add(a as usize);
                let acodec = (api.avcodec_find_decoder)((*(*ast).codecpar).codec_id);
                if !acodec.is_null() {
                    let adec = (api.avcodec_alloc_context3)(acodec);
                    (api.avcodec_parameters_to_context)(adec, (*ast).codecpar);
                    if (api.avcodec_open2)(adec, acodec, std::ptr::null_mut()) >= 0 {
                        me.audio = Some(AudioDec {
                            dec: adec,
                            stream: a,
                            tb: q((*ast).time_base),
                            swr: std::ptr::null_mut(),
                            rate: 48_000,
                        });
                    } else {
                        let mut adec = adec;
                        (api.avcodec_free_context)(&mut adec);
                    }
                }
            }
            Ok(me)
        }
    }

    /// Resample the sound to the device's rate (stereo float).
    fn set_audio_rate(&mut self, rate: u32) -> Result<(), String> {
        let api = self.api;
        let Some(a) = &mut self.audio else {
            return Ok(());
        };
        a.rate = rate;
        // SAFETY: `out` is initialised by `av_channel_layout_default` before use and uninitialised
        // after; the resampler is created for this audio decoder's own layout and format.
        unsafe {
            let mut out = std::mem::zeroed::<AVChannelLayout>();
            (api.av_channel_layout_default)(&mut out, CHANNELS as c_int);
            let r = (api.swr_alloc_set_opts2)(
                &mut a.swr,
                &out,
                AVSampleFormat::AV_SAMPLE_FMT_FLT,
                rate as c_int,
                &(*a.dec).ch_layout,
                (*a.dec).sample_fmt,
                (*a.dec).sample_rate,
                0,
                std::ptr::null_mut(),
            );
            (api.av_channel_layout_uninit)(&mut out);
            if r < 0 || (api.swr_init)(a.swr) < 0 {
                return Err("audio resampler failed".into());
            }
        }
        Ok(())
    }

    fn clear_pending(&mut self) {
        for mut p in self.pending.drain(..) {
            // SAFETY: each pending packet is our own clone, freed once.
            unsafe { (self.api.av_packet_free)(&mut p) };
        }
    }

    /// Decode waiting video packets while the picture queue has room (`all`: regardless, at the
    /// end of the file).
    fn decode_pending(&mut self, shared: &Shared, target: (u32, u32), all: bool) {
        loop {
            let room = shared.state.lock().is_ok_and(|s| s.frames.len() < QUEUE);
            if !(room || all) {
                return;
            }
            let Some(mut p) = self.pending.pop_front() else {
                return;
            };
            // SAFETY: `p` is our own packet clone, sent to our decoder and then freed once.
            unsafe {
                (self.api.avcodec_send_packet)(self.dec, p);
                (self.api.av_packet_free)(&mut p);
                self.receive_video(shared, target);
            }
        }
    }

    fn drop_audio(&mut self) {
        if let Some(mut a) = self.audio.take() {
            // SAFETY: the audio decoder and resampler belong to this decoder; freed once.
            unsafe {
                (self.api.swr_free)(&mut a.swr);
                (self.api.avcodec_free_context)(&mut a.dec);
            }
        }
    }

    fn run(
        mut self,
        shared: &Shared,
        feed: Option<(Arc<Mutex<crate::audio::Feed>>, u32)>,
        duration: f64,
        looped: &AtomicBool,
    ) {
        let api = self.api;
        loop {
            // Wait for room (pictures and sound ahead), a seek, or quitting.
            let (seek, target) = {
                let Ok(mut s) = shared.state.lock() else {
                    return;
                };
                loop {
                    if s.quit {
                        return;
                    }
                    let audio_full = feed.as_ref().is_none_or(|(f, rate)| {
                        f.lock().is_ok_and(|f| f.buffered(*rate) >= AUDIO_AHEAD)
                    });
                    let video_full = s.frames.len() >= QUEUE;
                    if s.seek.is_some() || !(video_full && audio_full) && !s.eof {
                        break;
                    }
                    s = match shared.changed.wait_timeout(s, Duration::from_millis(20)) {
                        Ok((g, _)) => g,
                        Err(_) => return,
                    };
                }
                let seek = s.seek.take();
                if let Some((t, exact)) = seek {
                    s.min_time = if exact { t } else { 0.0 };
                    s.eof = false;
                }
                (seek, s.target)
            };
            // SAFETY: all contexts are this decoder's own and open; `pkt` is unreferenced after
            // each use (or cloned into `pending`, which owns the clone).
            unsafe {
                if let Some((t, _)) = seek {
                    self.clear_pending();
                    let ts = (t / self.tb) as i64;
                    (api.av_seek_frame)(self.fmt, self.stream, ts, AVSEEK_FLAG_BACKWARD);
                    (api.avcodec_flush_buffers)(self.dec);
                    if let Some(a) = &self.audio {
                        (api.avcodec_flush_buffers)(a.dec);
                    }
                }
                // Waiting video first, as far as the picture queue has room.
                self.decode_pending(shared, target, false);
                // One packet.
                let r = (api.av_read_frame)(self.fmt, self.pkt);
                if r < 0 {
                    // End: drain the decoder, then loop short clips or stop.
                    self.decode_pending(shared, target, true);
                    (api.avcodec_send_packet)(self.dec, std::ptr::null());
                    self.receive_video(shared, target);
                    (api.avcodec_flush_buffers)(self.dec);
                    // The end: the clock runs on the wall from here (the sound has run out), and
                    // the last pictures and samples play out before anything else happens.
                    if let Ok(mut s) = shared.state.lock() {
                        s.eof = true;
                    }
                    shared.changed.notify_all();
                    if !play_out(shared, feed.as_ref()) {
                        continue; // a seek or quit came in meanwhile
                    }
                    let Ok(mut s) = shared.state.lock() else {
                        return;
                    };
                    if duration <= LOOP_UP_TO && s.playing {
                        // Short clips loop: start over, exactly like a seek to the start.
                        s.seek = Some((0.0, true));
                        s.frames.clear();
                        s.eof = false;
                        s.wall = (0.0, Some(Instant::now()));
                        if let Some((f, _)) = &feed
                            && let Ok(mut f) = f.lock()
                        {
                            f.reset(0.0);
                        }
                        looped.store(true, Ordering::Release);
                    } else {
                        // Longer videos stop on the last picture; Play starts over.
                        s.playing = false;
                        s.wall = (duration, None);
                        if let Some((f, _)) = &feed
                            && let Ok(mut f) = f.lock()
                        {
                            f.playing = false;
                        }
                    }
                    drop(s);
                    shared.changed.notify_all();
                    continue;
                }
                let idx = (*self.pkt).stream_index;
                let full = shared.state.lock().is_ok_and(|s| s.frames.len() >= QUEUE);
                if idx == self.stream && (full || !self.pending.is_empty()) {
                    // No room for more pictures: keep the packet (compressed) for later.
                    self.pending.push_back((api.av_packet_clone)(self.pkt));
                    (api.av_packet_unref)(self.pkt);
                } else if idx == self.stream {
                    (api.avcodec_send_packet)(self.dec, self.pkt);
                    (api.av_packet_unref)(self.pkt);
                    self.receive_video(shared, target);
                } else if let (Some(a), Some((f, _))) = (&self.audio, &feed)
                    && idx == a.stream
                {
                    (api.avcodec_send_packet)(a.dec, self.pkt);
                    (api.av_packet_unref)(self.pkt);
                    self.receive_audio(shared, f);
                } else {
                    (api.av_packet_unref)(self.pkt);
                }
            }
        }
    }

    /// Queue every picture the decoder has ready.
    fn receive_video(&mut self, shared: &Shared, target: (u32, u32)) {
        let api = self.api;
        // SAFETY: frames come from our decoder; a GPU frame is copied into `sw` (our own frame)
        // before scaling, and each frame is unreferenced after use.
        unsafe {
            while (api.avcodec_receive_frame)(self.dec, self.frame) >= 0 {
                let pts = (*self.frame).best_effort_timestamp;
                let time = if pts == AV_NOPTS_VALUE {
                    0.0
                } else {
                    pts as f64 * self.tb
                };
                let min = shared.state.lock().map(|s| s.min_time).unwrap_or(0.0);
                let half = self.info.fps.map_or(0.0, |f| 0.5 / f);
                if time + half < min {
                    (api.av_frame_unref)(self.frame);
                    continue;
                }
                // GPU frames come back to memory for scaling (NV12).
                let src = if (*self.frame).format == AVPixelFormat::AV_PIX_FMT_D3D11.0 {
                    (api.av_frame_unref)(self.sw);
                    if (api.av_hwframe_transfer_data)(self.sw, self.frame, 0) < 0 {
                        (api.av_frame_unref)(self.frame);
                        continue;
                    }
                    if let Ok(mut s) = shared.state.lock() {
                        s.hardware = true;
                    }
                    self.sw
                } else {
                    self.frame
                };
                let image = self.scale(src, target);
                (api.av_frame_unref)(self.frame);
                let Some(image) = image else { continue };
                if let Ok(mut s) = shared.state.lock() {
                    if s.seek.is_some() {
                        return; // a newer seek: these pictures are stale
                    }
                    s.frames.push_back(Frame { time, image });
                }
                shared.changed.notify_all();
            }
        }
    }

    /// Scale a picture to fit `target` as BGRA (the scaler is kept while the sizes stay).
    fn scale(&mut self, f: *const AVFrame, target: (u32, u32)) -> Option<Image> {
        let api = self.api;
        // SAFETY: `f` is a decoded frame held by the caller (`frame` or `sw`). The scaler reads
        // its planes with their own strides and writes `dh` rows of `stride` bytes into `pixels`,
        // allocated for exactly that.
        unsafe {
            let f = &*f;
            let (w, h) = (f.width.max(1) as f64, f.height.max(1) as f64);
            let k = (f64::from(target.0.max(1)) / w)
                .min(f64::from(target.1.max(1)) / h)
                .min(1.0);
            let (dw, dh) = (
                ((w * k).round() as c_int).max(1),
                ((h * k).round() as c_int).max(1),
            );
            let key = [f.width, f.height, f.format, dw, dh];
            if self.sws.as_ref().is_none_or(|(_, k)| *k != key) {
                if let Some((old, _)) = self.sws.take() {
                    (api.sws_freeContext)(old);
                }
                let sws = (api.sws_getContext)(
                    f.width,
                    f.height,
                    AVPixelFormat(f.format),
                    dw,
                    dh,
                    AVPixelFormat::AV_PIX_FMT_BGRA,
                    SwsFlags::SWS_BILINEAR.0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                if sws.is_null() {
                    return None;
                }
                self.sws = Some((sws, key));
            }
            let (sws, _) = self.sws?;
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
            Some(Image {
                width: dw as u32,
                height: dh as u32,
                stride,
                pixels,
            })
        }
    }

    /// Resample every decoded block of sound into the device feed.
    fn receive_audio(&mut self, shared: &Shared, feed: &Mutex<crate::audio::Feed>) {
        let api = self.api;
        let Some(a) = &self.audio else { return };
        // SAFETY: frames come from our audio decoder; the resampler writes at most `out_max`
        // packed stereo f32 frames into `buf`, allocated for `out_max * CHANNELS` floats, and
        // reads `nb_samples` from the frame's own planes.
        unsafe {
            while (api.avcodec_receive_frame)(a.dec, self.frame) >= 0 {
                let f = &*self.frame;
                let pts = f.best_effort_timestamp;
                let time = if pts == AV_NOPTS_VALUE {
                    None
                } else {
                    Some(pts as f64 * a.tb)
                };
                let min = shared.state.lock().map(|s| s.min_time).unwrap_or(0.0);
                let out_max = (i64::from(f.nb_samples) * i64::from(a.rate)
                    / i64::from(f.sample_rate.max(1))) as usize
                    + 256;
                let mut buf = vec![0f32; out_max * CHANNELS];
                let out = [buf.as_mut_ptr() as *mut u8];
                let n = (api.swr_convert)(
                    a.swr,
                    out.as_ptr(),
                    out_max as c_int,
                    f.extended_data as *const *const u8,
                    f.nb_samples,
                );
                (api.av_frame_unref)(self.frame);
                if n <= 0 {
                    continue;
                }
                buf.truncate(n as usize * CHANNELS);
                let Ok(mut fd) = feed.lock() else { return };
                // After an exact seek, sound before the target is skipped; the clock starts
                // at the first sample kept.
                if let Some(t) = time {
                    let end = t + n as f64 / f64::from(a.rate);
                    if end <= min {
                        continue;
                    }
                    if t < min {
                        let skip = ((min - t) * f64::from(a.rate)) as usize * CHANNELS;
                        buf.drain(..skip.min(buf.len()));
                    }
                    if fd.ring.is_empty() && fd.clock(a.rate).is_none() {
                        fd.base = t.max(min);
                    }
                }
                fd.ring.extend(buf);
            }
        }
    }
}

/// At the end of the file: wait until every queued picture was shown and the sound played out
/// (at most 3 s, paused time not counted). `false` if a seek or quit came first.
fn play_out(shared: &Shared, feed: Option<&(Arc<Mutex<crate::audio::Feed>>, u32)>) -> bool {
    let mut waited = Duration::ZERO;
    let step = Duration::from_millis(5);
    while waited < Duration::from_secs(3) {
        let Ok(s) = shared.state.lock() else {
            return false;
        };
        if s.quit || s.seek.is_some() {
            return false;
        }
        let sound_done = feed.is_none_or(|(f, _)| f.lock().is_ok_and(|f| f.ring.is_empty()));
        if s.frames.is_empty() && sound_done {
            return true;
        }
        let playing = s.playing;
        drop(s);
        std::thread::sleep(step);
        if playing {
            waited += step;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::testing::write_test_video;

    fn clip(name: &str, frames: i64, fps: i32) -> Option<std::path::PathBuf> {
        if !ffmpeg::available() {
            eprintln!("FFmpeg DLLs not found: player test skipped");
            return None;
        }
        let dir = std::env::temp_dir().join(format!("lumita-player-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        write_test_video(&p, frames, fps).unwrap();
        Some(p)
    }

    #[test]
    fn plays_in_time_seeks_and_loops() {
        let Some(path) = clip("play.mp4", 30, 30) else {
            return;
        };
        // The viewer takes a picture whenever it is woken; the test does the same.
        let (tx, woken) = std::sync::mpsc::channel::<()>();
        let tx = Mutex::new(tx);
        let p = Player::open(&path, 80, 60, move || {
            let _ = tx.lock().map(|t| t.send(()));
        })
        .unwrap();
        assert!(!p.is_playing());
        assert!(!p.has_sound());
        // Paused at the start: the first picture arrives, scaled to fit.
        let start = Instant::now();
        let first = loop {
            if let Some(f) = p.take_frame() {
                break f;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "no first frame");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(first.time < 0.05);
        assert_eq!((first.image.width, first.image.height), (80, 60));

        // Play for about half a second: pictures follow the clock, roughly 15 of 30 frames.
        p.play();
        while woken.try_recv().is_ok() {}
        let mut seen = 0;
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(500) {
            if woken.recv_timeout(Duration::from_millis(100)).is_ok()
                && let Some(f) = p.take_frame()
            {
                seen += 1;
                assert!(
                    f.time <= p.position() + 0.05,
                    "{} > {}",
                    f.time,
                    p.position()
                );
            }
        }
        assert!(
            (10..=18).contains(&seen),
            "{seen} frames in 0.5 s at 30 fps"
        );

        // Exact seek while paused: the picture at 0.5 s.
        p.pause();
        p.seek(0.5, true);
        let t0 = Instant::now();
        let f = loop {
            if let Some(f) = p.take_frame() {
                break f;
            }
            assert!(t0.elapsed() < Duration::from_secs(5), "no frame after seek");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!((f.time - 0.5).abs() < 0.04, "{}", f.time);

        // A 1 s clip loops when it reaches the end while playing, and keeps playing from the
        // start: pictures near 0 s come again, and it loops a second time.
        p.play();
        for round in 0..2 {
            let t0 = Instant::now();
            while !p.take_looped() {
                let _ = woken.recv_timeout(Duration::from_millis(20));
                let _ = p.take_frame();
                assert!(
                    t0.elapsed() < Duration::from_secs(4),
                    "did not loop ({round})"
                );
            }
            let t0 = Instant::now();
            loop {
                let _ = woken.recv_timeout(Duration::from_millis(20));
                if p.take_frame().is_some_and(|f| f.time < 0.5) {
                    break;
                }
                assert!(
                    t0.elapsed() < Duration::from_secs(3),
                    "stuck after loop {round}"
                );
            }
        }
    }
}
