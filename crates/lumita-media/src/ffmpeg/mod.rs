//! FFmpeg (LGPL build), loaded at run time the first time a video is opened (design §5.8, §9;
//! #20, #72). As with libheif, photo cold starts never load it and the CI check needs no native
//! libraries: `sys.rs` holds FFmpeg's types, generated for the pinned version, and the functions
//! are resolved with `GetProcAddress`. A version check refuses DLLs of another major version,
//! whose struct layouts would differ.

#[allow(unsafe_op_in_unsafe_fn, unnecessary_transmutes)]
pub mod sys;

use std::ffi::{c_char, c_int, c_uint, c_void};
use std::path::PathBuf;
use std::sync::OnceLock;

use sys::*;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LoadLibraryExW,
};
use windows::core::{HSTRING, PCSTR};

/// The FFmpeg major versions `sys.rs` was generated for (vcpkg.json pins FFmpeg 9.1).
const DLLS: [&str; 5] = [
    "avutil-61",
    "avcodec-63",
    "avformat-63",
    "swscale-10",
    "swresample-7",
];
const AVCODEC_MAJOR: c_uint = 63;

pub const AVERROR_EAGAIN: c_int = -11;
pub const AVERROR_EOF: c_int = -0x2046_4F45;
pub const AVSEEK_FLAG_BACKWARD: c_int = 1;
pub const AVIO_FLAG_WRITE: c_int = 2;
pub const AVFMT_GLOBALHEADER: c_int = 0x0040;
pub const AV_NOPTS_VALUE: i64 = i64::MIN;

type P = *mut c_void;

macro_rules! api {
    ($($lib:literal $name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        #[allow(non_snake_case)]
        pub struct Api { $(pub $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)* }
        impl Api {
            unsafe fn load(libs: &[HMODULE; 5]) -> Option<Self> {
                Some(Self { $($name: unsafe {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(
                        GetProcAddress(libs[$lib], PCSTR(concat!(stringify!($name), "\0").as_ptr()))?,
                    )
                },)* })
            }
        }
    };
}

api! {
    0 av_frame_alloc: fn() -> *mut AVFrame;
    0 av_frame_free: fn(*mut *mut AVFrame);
    0 av_frame_get_buffer: fn(*mut AVFrame, c_int) -> c_int;
    0 av_frame_ref: fn(*mut AVFrame, *const AVFrame) -> c_int;
    0 av_frame_unref: fn(*mut AVFrame);
    0 av_frame_make_writable: fn(*mut AVFrame) -> c_int;
    0 av_display_rotation_get: fn(*const i32) -> f64;
    0 av_log_set_level: fn(c_int);
    0 av_hwdevice_ctx_create: fn(*mut *mut AVBufferRef, AVHWDeviceType, *const c_char, P, c_int) -> c_int;
    0 av_buffer_ref: fn(*const AVBufferRef) -> *mut AVBufferRef;
    0 av_buffer_unref: fn(*mut *mut AVBufferRef);
    0 av_hwframe_transfer_data: fn(*mut AVFrame, *const AVFrame, c_int) -> c_int;
    0 av_channel_layout_default: fn(*mut AVChannelLayout, c_int);
    0 av_channel_layout_uninit: fn(*mut AVChannelLayout);
    1 avcodec_version: fn() -> c_uint;
    1 avcodec_find_decoder: fn(AVCodecID) -> *const AVCodec;
    1 avcodec_find_encoder: fn(AVCodecID) -> *const AVCodec;
    1 avcodec_alloc_context3: fn(*const AVCodec) -> *mut AVCodecContext;
    1 avcodec_free_context: fn(*mut *mut AVCodecContext);
    1 avcodec_parameters_to_context: fn(*mut AVCodecContext, *const AVCodecParameters) -> c_int;
    1 avcodec_parameters_from_context: fn(*mut AVCodecParameters, *const AVCodecContext) -> c_int;
    1 avcodec_open2: fn(*mut AVCodecContext, *const AVCodec, P) -> c_int;
    1 avcodec_send_packet: fn(*mut AVCodecContext, *const AVPacket) -> c_int;
    1 avcodec_receive_frame: fn(*mut AVCodecContext, *mut AVFrame) -> c_int;
    1 avcodec_send_frame: fn(*mut AVCodecContext, *const AVFrame) -> c_int;
    1 avcodec_receive_packet: fn(*mut AVCodecContext, *mut AVPacket) -> c_int;
    1 avcodec_flush_buffers: fn(*mut AVCodecContext);
    1 av_packet_alloc: fn() -> *mut AVPacket;
    1 av_packet_free: fn(*mut *mut AVPacket);
    1 av_packet_unref: fn(*mut AVPacket);
    1 av_packet_clone: fn(*const AVPacket) -> *mut AVPacket;
    1 av_packet_rescale_ts: fn(*mut AVPacket, AVRational, AVRational);
    1 av_packet_side_data_get: fn(*const AVPacketSideData, c_int, AVPacketSideDataType) -> *const AVPacketSideData;
    2 avformat_open_input: fn(*mut *mut AVFormatContext, *const c_char, P, P) -> c_int;
    2 avformat_find_stream_info: fn(*mut AVFormatContext, P) -> c_int;
    2 av_find_best_stream: fn(*mut AVFormatContext, AVMediaType, c_int, c_int, P, c_int) -> c_int;
    2 av_read_frame: fn(*mut AVFormatContext, *mut AVPacket) -> c_int;
    2 av_seek_frame: fn(*mut AVFormatContext, c_int, i64, c_int) -> c_int;
    2 avformat_close_input: fn(*mut *mut AVFormatContext);
    2 avformat_alloc_output_context2: fn(*mut *mut AVFormatContext, P, *const c_char, *const c_char) -> c_int;
    2 avformat_new_stream: fn(*mut AVFormatContext, *const AVCodec) -> *mut AVStream;
    2 avformat_write_header: fn(*mut AVFormatContext, P) -> c_int;
    2 av_interleaved_write_frame: fn(*mut AVFormatContext, *mut AVPacket) -> c_int;
    2 av_write_trailer: fn(*mut AVFormatContext) -> c_int;
    2 avformat_free_context: fn(*mut AVFormatContext);
    2 avio_open: fn(*mut *mut AVIOContext, *const c_char, c_int) -> c_int;
    2 avio_closep: fn(*mut *mut AVIOContext) -> c_int;
    3 sws_getContext: fn(c_int, c_int, AVPixelFormat, c_int, c_int, AVPixelFormat, c_int, P, P, *const f64) -> *mut SwsContext;
    3 sws_scale: fn(*mut SwsContext, *const *const u8, *const c_int, c_int, c_int, *const *mut u8, *const c_int) -> c_int;
    3 sws_freeContext: fn(*mut SwsContext);
    4 swr_alloc_set_opts2: fn(*mut *mut SwrContext, *const AVChannelLayout, AVSampleFormat, c_int, *const AVChannelLayout, AVSampleFormat, c_int, c_int, P) -> c_int;
    4 swr_init: fn(*mut SwrContext) -> c_int;
    4 swr_convert: fn(*mut SwrContext, *const *mut u8, c_int, *const *const u8, c_int) -> c_int;
    4 swr_free: fn(*mut *mut SwrContext);
}

// SAFETY: function pointers into DLLs that stay loaded for the process's lifetime.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

/// The loaded FFmpeg, or `None` if its DLLs are missing or of another version.
pub fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        let dir = crate::heif::native_dirs()
            .into_iter()
            .find(|d| d.join(format!("{}.dll", DLLS[1])).is_file())?;
        let load = |name: &str| -> Option<HMODULE> {
            let p: PathBuf = dir.join(format!("{name}.dll"));
            unsafe {
                LoadLibraryExW(
                    &HSTRING::from(p.as_os_str()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
                )
                .ok()
            }
        };
        let libs = [
            load(DLLS[0])?,
            load(DLLS[1])?,
            load(DLLS[2])?,
            load(DLLS[3])?,
            load(DLLS[4])?,
        ];
        let api = unsafe { Api::load(&libs)? };
        if unsafe { (api.avcodec_version)() } >> 16 != AVCODEC_MAJOR {
            return None;
        }
        unsafe { (api.av_log_set_level)(-8) }; // AV_LOG_QUIET: no console output
        Some(api)
    })
    .as_ref()
}

/// Whether video support is available.
pub fn available() -> bool {
    api().is_some()
}
