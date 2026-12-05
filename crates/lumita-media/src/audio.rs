//! Sound for video playback (design §5.8): WASAPI shared mode on the default output, fed with
//! 32-bit float stereo at the device's rate (Windows converts as needed). The samples written so
//! far, minus what is still queued in the device, give the audio clock that drives A/V sync.

#![deny(clippy::undocumented_unsafe_blocks)] // FFI: every unsafe block states its invariant

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient,
    IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

/// Channels written to the device.
pub const CHANNELS: usize = 2;

/// Samples on their way to the device, and the clock they define.
#[derive(Default)]
pub struct Feed {
    /// Interleaved stereo samples not yet given to the device.
    pub ring: VecDeque<f32>,
    /// Media time (seconds) of the first sample after the last reset.
    pub base: f64,
    /// Frames given to the device since the last reset (real ones, not silence).
    written: u64,
    /// Frames still queued in the device (refreshed on every device period).
    queued: u64,
    pub playing: bool,
    pub muted: bool,
}

impl Feed {
    /// Drop queued samples and restart the clock at `base` (seek, loop).
    pub fn reset(&mut self, base: f64) {
        self.ring.clear();
        self.base = base;
        self.written = 0;
        self.queued = 0;
    }

    /// Seconds of media audible now, or `None` before any sample reached the device.
    pub fn clock(&self, rate: u32) -> Option<f64> {
        (self.written > 0).then(|| {
            let heard = self.written.saturating_sub(self.queued);
            self.base + heard as f64 / f64::from(rate)
        })
    }

    /// Seconds of audio buffered ahead (ring only).
    pub fn buffered(&self, rate: u32) -> f64 {
        (self.ring.len() / CHANNELS) as f64 / f64::from(rate)
    }
}

pub struct AudioOut {
    pub rate: u32,
    pub feed: Arc<Mutex<Feed>>,
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Device {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: HANDLE,
    frames: u32,
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: the audio client and the event handle are owned by `Device`; the handle is
        // closed once.
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

fn open_device() -> windows::core::Result<(Device, u32)> {
    // SAFETY: plain WASAPI setup on this thread (COM initialised first). The mix format is
    // read, then freed with `CoTaskMemFree` as the API requires.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let mix = client.GetMixFormat()?;
        let rate = (*mix).nSamplesPerSec;
        CoTaskMemFree(Some(mix as *const _));
        let format = WAVEFORMATEX {
            wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
            nChannels: CHANNELS as u16,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * 4 * CHANNELS as u32,
            nBlockAlign: 4 * CHANNELS as u16,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            1_000_000, // 100 ms, in 100 ns units
            0,
            &format,
            None,
        )?;
        let event = CreateEventW(None, false, false, None)?;
        client.SetEventHandle(event)?;
        let frames = client.GetBufferSize()?;
        let render: IAudioRenderClient = client.GetService()?;
        Ok((
            Device {
                client,
                render,
                event,
                frames,
            },
            rate,
        ))
    }
}

impl AudioOut {
    /// Open the default output. `None` if there is no audio device.
    pub fn open() -> Option<Self> {
        // The device is opened on its own thread (COM objects stay there); the rate comes back.
        let feed = Arc::new(Mutex::new(Feed::default()));
        let quit = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let (f, q) = (feed.clone(), quit.clone());
        let thread = std::thread::Builder::new()
            .name("lumita-audio".into())
            .spawn(move || {
                let Ok((dev, rate)) = open_device() else {
                    let _ = tx.send(None);
                    return;
                };
                let _ = tx.send(Some(rate));
                run(&dev, &f, &q);
            })
            .ok()?;
        let rate = rx.recv().ok().flatten()?;
        Some(Self {
            rate,
            feed,
            quit,
            thread: Some(thread),
        })
    }
}

fn run(dev: &Device, feed: &Mutex<Feed>, quit: &AtomicBool) {
    let mut started = false;
    while !quit.load(Ordering::Acquire) {
        // SAFETY: `GetBuffer(room)` returns space for `room` frames of the format set in
        // `open_device` (2 × f32 = 8 bytes each), so the slice of `room * CHANNELS` f32 covers
        // exactly that space; it is released with `ReleaseBuffer(room)` before the next call.
        unsafe {
            // Woken every device period (about 10 ms) once started; poll gently before.
            if started {
                if WaitForSingleObject(dev.event, 200) != WAIT_OBJECT_0 {
                    continue;
                }
            } else {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let Ok(mut f) = feed.lock() else { return };
            if f.playing != started {
                started = f.playing;
                let _ = if started {
                    dev.client.Start()
                } else {
                    dev.client.Stop()
                };
                if !started {
                    continue;
                }
            }
            if !started {
                continue;
            }
            let Ok(padding) = dev.client.GetCurrentPadding() else {
                continue;
            };
            f.queued = u64::from(padding).min(f.written);
            let room = (dev.frames - padding) as usize;
            if room == 0 {
                continue;
            }
            let Ok(buf) = dev.render.GetBuffer(room as u32) else {
                continue;
            };
            let have = (f.ring.len() / CHANNELS).min(room);
            let out = std::slice::from_raw_parts_mut(buf as *mut f32, room * CHANNELS);
            let muted = f.muted;
            for (i, s) in f.ring.drain(..have * CHANNELS).enumerate() {
                out[i] = if muted { 0.0 } else { s };
            }
            out[have * CHANNELS..].fill(0.0);
            f.written += have as u64;
            let flags = if have == 0 {
                AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
            } else {
                0
            };
            let _ = dev.render.ReleaseBuffer(room as u32, flags);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_counts_heard_samples() {
        let mut f = Feed::default();
        assert_eq!(f.clock(48_000), None);
        f.reset(10.0);
        f.written = 48_000;
        f.queued = 4_800;
        assert!((f.clock(48_000).unwrap() - 10.9).abs() < 1e-9);
        f.ring.extend([0.0; 9_600]);
        assert!((f.buffered(48_000) - 0.1).abs() < 1e-9);
        f.reset(3.0);
        assert_eq!(f.clock(48_000), None);
        assert!(f.ring.is_empty());
    }
}
