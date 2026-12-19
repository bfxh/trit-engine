//! Real-time audio output device backend for TRIT (zero third-party deps).
//!
//! `trit-audio` stays a deterministic, device-free PCM mixer. This crate adds
//! the missing output stage: a shared-mode WASAPI render stream on Windows
//! (event-driven, 200 ms device buffer) that pulls interleaved `f32` frames
//! from a callback on a dedicated MTA thread and writes them in the device's
//! mix format (`f32`, 16-bit PCM or 32-bit PCM, any channel count).
//!
//! On non-Windows targets [`DeviceStream::open_default`] returns
//! [`DeviceError::Unsupported`]; the pure buffer conversion helpers,
//! [`WavSink`] file output and the resampler remain testable everywhere.
//!
//! A device-free WAV writer ([`WavSink`]) shares the same `f32` callback shape
//! so headless tests can render the exact callback output to disk without an
//! endpoint.
//!
//! ```
//! use trit_audio_device::{DeviceStream, DeviceInfo};
//!
//! // Opening a real device is environment-dependent; the call returns an
//! // explicit error instead of panicking when no endpoint exists.
//! fn try_open() -> Result<DeviceInfo, trit_audio_device::DeviceError> {
//!     let stream = DeviceStream::open_default(|out, _rate, _channels| {
//!         for sample in out.iter_mut() {
//!             *sample = 0.0;
//!         }
//!     })?;
//!     Ok(stream.info().clone())
//! }
//! ```

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

/// Sample encoding used by the device mix format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    /// 32-bit IEEE float (`WAVE_FORMAT_IEEE_FLOAT`).
    F32,
    /// Signed 16-bit or 32-bit little-endian PCM (`WAVE_FORMAT_PCM`).
    Pcm,
}

/// Negotiated device mix format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Mix sample rate in Hz (for example 48 000).
    pub sample_rate: u32,
    /// Interleaved channel count (1 = mono, 2 = stereo, ...).
    pub channels: u16,
    /// Container bits per sample (8, 16, 24 or 32).
    pub bits_per_sample: u16,
    /// Sample encoding.
    pub format: SampleFormat,
    /// Device buffer length in frames (from `IAudioClient::GetBufferSize`).
    pub buffer_frames: u32,
}

/// Errors returned when opening or driving an output device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceError {
    /// The platform has no output backend in this build.
    Unsupported,
    /// No default render endpoint exists or it could not be opened.
    NoDevice(String),
    /// The device mix format is not supported by the converter.
    UnsupportedFormat(String),
    /// A WASAPI / COM call failed after the stream was opened.
    Backend(String),
}

impl std::fmt::Display for DeviceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => {
                f.write_str("audio output device backend is unsupported on this platform")
            }
            Self::NoDevice(message) => write!(f, "no audio output device: {message}"),
            Self::UnsupportedFormat(message) => {
                write!(f, "unsupported audio device format: {message}")
            }
            Self::Backend(message) => write!(f, "audio device backend error: {message}"),
        }
    }
}

impl std::error::Error for DeviceError {}

/// Running output stream. Dropping it (or calling [`DeviceStream::stop`])
/// signals the render thread and joins it.
pub struct DeviceStream {
    info: DeviceInfo,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl DeviceStream {
    /// Opens the default render endpoint and starts pulling audio from `fill`.
    ///
    /// `fill` is called on the audio thread with an interleaved `f32` buffer
    /// sized `frames * channels` at the device's `sample_rate` and `channels`.
    /// Samples should be in `-1.0..=1.0`; out-of-range values are clamped and
    /// non-finite values become silence when encoding.
    ///
    /// Blocks until the stream is initialized (or fails to initialize), so the
    /// returned `DeviceStream` is already rendering.
    pub fn open_default<F>(fill: F) -> Result<Self, DeviceError>
    where
        F: FnMut(&mut [f32], u32, u16) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<DeviceInfo, DeviceError>>(1);
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("trit-audio-device".to_owned())
            .spawn(move || wasapi::run_device(fill, thread_stop, ready_tx))
            .map_err(|error| DeviceError::NoDevice(format!("spawn audio thread: {error}")))?;
        match ready_rx.recv() {
            Ok(Ok(info)) => Ok(Self {
                info,
                stop,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                let _ = thread.join();
                Err(DeviceError::NoDevice(
                    "audio thread exited before reporting a format".to_owned(),
                ))
            }
        }
    }

    /// Negotiated device format.
    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    /// Stops rendering and joins the audio thread.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for DeviceStream {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Encodes interleaved `f32` samples into the device byte layout expected by
/// `IAudioRenderClient::GetBuffer` / WAV files. Out-of-range values are clamped
/// and non-finite values become silence.
pub fn encode_device_samples(
    samples: &[f32],
    format: SampleFormat,
    bits_per_sample: u16,
    out: &mut Vec<u8>,
) -> Result<(), DeviceError> {
    out.clear();
    match (format, bits_per_sample) {
        (SampleFormat::F32, 32) => {
            out.reserve(samples.len() * 4);
            for &sample in samples {
                out.extend_from_slice(&sanitize(sample).to_le_bytes());
            }
            Ok(())
        }
        (SampleFormat::Pcm, 16) => {
            out.reserve(samples.len() * 2);
            for &sample in samples {
                let quantized = (sanitize(sample) * 32_767.0).round() as i16;
                out.extend_from_slice(&quantized.to_le_bytes());
            }
            Ok(())
        }
        (SampleFormat::Pcm, 32) => {
            out.reserve(samples.len() * 4);
            for &sample in samples {
                let quantized = (f64::from(sanitize(sample)) * 2_147_483_647.0).round() as i32;
                out.extend_from_slice(&quantized.to_le_bytes());
            }
            Ok(())
        }
        (format, bits) => Err(DeviceError::UnsupportedFormat(format!(
            "{format:?} {bits}-bit device mix format is not supported"
        ))),
    }
}

fn sanitize(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Whether this build includes a real device backend (Windows WASAPI).
pub fn backend_available() -> bool {
    cfg!(windows)
}

/// Device-free WAV render target with the same callback shape as
/// [`DeviceStream`]. Useful for offline verification and headless tests.
#[derive(Clone, Debug)]
pub struct WavSink {
    info: DeviceInfo,
    pcm: Vec<u8>,
    frames: u64,
}

impl WavSink {
    /// Creates a 48 kHz stereo `f32` sink (or any mix format).
    pub fn new(sample_rate: u32, channels: u16) -> Result<Self, DeviceError> {
        if sample_rate == 0 || channels == 0 || channels > 8 {
            return Err(DeviceError::UnsupportedFormat(format!(
                "invalid sink format {sample_rate} Hz / {channels} channels"
            )));
        }
        Ok(Self {
            info: DeviceInfo {
                sample_rate,
                channels,
                bits_per_sample: 32,
                format: SampleFormat::F32,
                buffer_frames: 0,
            },
            pcm: Vec::new(),
            frames: 0,
        })
    }

    /// Renders `frames` of audio through `fill` and appends them.
    pub fn render<F>(&mut self, frames: u32, fill: &mut F) -> Result<(), DeviceError>
    where
        F: FnMut(&mut [f32], u32, u16),
    {
        let mut samples = vec![0.0_f32; frames as usize * usize::from(self.info.channels)];
        fill(&mut samples, self.info.sample_rate, self.info.channels);
        let mut bytes = Vec::new();
        encode_device_samples(
            &samples,
            self.info.format,
            self.info.bits_per_sample,
            &mut bytes,
        )?;
        self.pcm.extend_from_slice(&bytes);
        self.frames += u64::from(frames);
        Ok(())
    }

    /// Total rendered frames.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Raw little-endian `f32` interleaved payload.
    pub fn pcm_bytes(&self) -> &[u8] {
        &self.pcm
    }

    /// Encodes the rendered audio as a 32-bit IEEE float WAV file.
    pub fn to_wav(&self) -> Vec<u8> {
        let data_len = self.pcm.len() as u32;
        let channels = self.info.channels;
        let rate = self.info.sample_rate;
        let block_align = u32::from(channels) * 4;
        let byte_rate = rate * block_align;
        let mut out = Vec::with_capacity(44 + self.pcm.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&(block_align as u16).to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&self.pcm);
        out
    }
}

/// Streaming linear resampler that converts interleaved `from_rate`/`from_ch`
/// stereo/mono `f32` blocks into a target `to_rate`/`to_ch` layout on the
/// audio thread (used by the game window to feed 48 kHz stereo mixers into
/// any device rate up to 8 channels).
#[derive(Clone, Debug)]
pub struct StreamResampler {
    from_rate: u32,
    to_rate: u32,
    from_channels: u16,
    to_channels: u16,
    position: f64,
    carry: Vec<f32>,
    source: Vec<f32>,
}

impl StreamResampler {
    /// Creates a resampler from `from_rate`/`from_channels` to `to_rate`/`to_channels`.
    pub fn new(
        from_rate: u32,
        from_channels: u16,
        to_rate: u32,
        to_channels: u16,
    ) -> Result<Self, DeviceError> {
        if from_rate == 0 || to_rate == 0 || from_channels == 0 || to_channels == 0 {
            return Err(DeviceError::UnsupportedFormat(
                "resampler formats must be non-zero".to_owned(),
            ));
        }
        Ok(Self {
            from_rate,
            to_rate,
            from_channels,
            to_channels,
            position: 0.0,
            carry: Vec::new(),
            source: Vec::new(),
        })
    }

    /// Resamples `input` (interleaved `from_channels` frames) into `out`
    /// (interleaved `to_channels` frames). Extra device channels beyond the
    /// source layout are filled with silence; mono→stereo duplicates the
    /// sample and stereo→mono folds `(L + R) * 0.5`.
    pub fn process(&mut self, input: &[f32], out: &mut [f32]) {
        let from_ch = usize::from(self.from_channels);
        let to_ch = usize::from(self.to_channels);
        let in_frames = input.len() / from_ch;
        let out_frames = out.len() / to_ch;
        out.fill(0.0);
        if in_frames == 0 || out_frames == 0 {
            return;
        }
        self.source.clear();
        self.source.extend_from_slice(&self.carry);
        self.source.extend_from_slice(&input[..in_frames * from_ch]);
        let frames = self.source.len() / from_ch;
        let ratio = f64::from(self.from_rate) / f64::from(self.to_rate);
        for frame in 0..out_frames {
            let index = (self.position.floor().max(0.0) as usize).min(frames - 1);
            let frac = (self.position - index as f64).clamp(0.0, 1.0) as f32;
            let next = (index + 1).min(frames - 1);
            let mut mixed = [0.0_f32; 2];
            for (ch, slot) in mixed.iter_mut().enumerate().take(from_ch.min(2)) {
                let a = self.source[index * from_ch + ch];
                let b = self.source[next * from_ch + ch];
                *slot = a + (b - a) * frac;
            }
            let (left, right) = match from_ch {
                1 => (mixed[0], mixed[0]),
                _ => (mixed[0], mixed[1]),
            };
            match to_ch {
                1 => out[frame] = (left + right) * 0.5,
                _ => {
                    out[frame * to_ch] = left;
                    out[frame * to_ch + 1] = right;
                }
            }
            self.position += ratio;
        }
        // Drop fully consumed source frames and carry the remainder (with the
        // fractional offset) into the next block.
        let drop_frames = (self.position.floor().max(0.0) as usize).min(frames);
        self.carry.clear();
        if drop_frames < frames {
            self.carry
                .extend_from_slice(&self.source[drop_frames * from_ch..]);
            self.position -= drop_frames as f64;
        } else {
            self.position -= frames as f64;
        }
    }
}

#[cfg(windows)]
mod wasapi {
    use super::{encode_device_samples, DeviceError, DeviceInfo, SampleFormat};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::SyncSender;
    use std::sync::Arc;

    type Hresult = i32;
    type Handle = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const CLSID_MMDEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xBCDE_0395,
        data2: 0xE52F,
        data3: 0x467C,
        data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
    };
    const IID_IMMDEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xA956_64D2,
        data2: 0x9614,
        data3: 0x4F35,
        data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
    };
    const IID_IAUDIO_CLIENT: Guid = Guid {
        data1: 0x1CB9_AD4C,
        data2: 0xDBFA,
        data3: 0x4C32,
        data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
    };
    const IID_IAUDIO_RENDER_CLIENT: Guid = Guid {
        data1: 0xF294_ACFC,
        data2: 0x3146,
        data3: 0x4483,
        data4: [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2],
    };
    const CLSCTX_ALL: u32 = 23;
    const COINIT_MULTITHREADED: u32 = 0;
    const E_RENDER: i32 = 0;
    const E_CONSOLE: i32 = 0;
    const AUDCLNT_SHAREMODE_SHARED: i32 = 0;
    const AUDCLNT_STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
    const AUDCLNT_STREAMFLAGS_NOPERSIST: u32 = 0x0008_0000;
    const BUFFER_DURATION_100NS: i64 = 200 * 10_000;
    const WAIT_OBJECT_0: u32 = 0;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct WaveFormatEx {
        format_tag: u16,
        channels: u16,
        samples_per_sec: u32,
        avg_bytes_per_sec: u32,
        block_align: u16,
        bits_per_sample: u16,
        cb_size: u16,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *const c_void, coinit: u32) -> Hresult;
        fn CoUninitialize();
        fn CoCreateInstance(
            clsid: *const Guid,
            outer: *const c_void,
            clsctx: u32,
            iid: *const Guid,
            out: *mut *mut c_void,
        ) -> Hresult;
        fn CoTaskMemFree(ptr: *const c_void);
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateEventW(
            attributes: *const c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> Handle;
        fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    unsafe fn vtable(obj: *mut c_void) -> *const *const c_void {
        unsafe { *(obj as *const *const *const c_void) }
    }

    unsafe fn release(obj: *mut c_void) {
        if obj.is_null() {
            return;
        }
        unsafe {
            let func: extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(*vtable(obj).add(2));
            let _ = func(obj);
        }
    }

    fn check(hr: Hresult, what: &str) -> Result<(), DeviceError> {
        if hr >= 0 {
            Ok(())
        } else {
            Err(DeviceError::Backend(format!(
                "{what} failed: 0x{:08x}",
                hr as u32
            )))
        }
    }

    pub(super) fn run_device<F>(
        mut fill: F,
        stop: Arc<AtomicBool>,
        ready: SyncSender<Result<DeviceInfo, DeviceError>>,
    ) where
        F: FnMut(&mut [f32], u32, u16) + Send + 'static,
    {
        match unsafe { open_and_run(&mut fill, &stop, &ready) } {
            Ok(()) => {}
            Err(error) => {
                let _ = ready.send(Err(error));
            }
        }
    }

    unsafe fn open_and_run<F>(
        fill: &mut F,
        stop: &AtomicBool,
        ready: &SyncSender<Result<DeviceInfo, DeviceError>>,
    ) -> Result<(), DeviceError>
    where
        F: FnMut(&mut [f32], u32, u16),
    {
        unsafe {
            let hr = CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED);
            if hr < 0 {
                return Err(DeviceError::NoDevice(format!(
                    "CoInitializeEx failed: 0x{:08x}",
                    hr as u32
                )));
            }
            let result = run_stream(fill, stop, ready);
            CoUninitialize();
            result
        }
    }

    unsafe fn run_stream<F>(
        fill: &mut F,
        stop: &AtomicBool,
        ready: &SyncSender<Result<DeviceInfo, DeviceError>>,
    ) -> Result<(), DeviceError>
    where
        F: FnMut(&mut [f32], u32, u16),
    {
        unsafe {
            let mut enumerator: *mut c_void = std::ptr::null_mut();
            let hr = CoCreateInstance(
                &CLSID_MMDEVICE_ENUMERATOR,
                std::ptr::null(),
                CLSCTX_ALL,
                &IID_IMMDEVICE_ENUMERATOR,
                &mut enumerator,
            );
            check(hr, "CoCreateInstance(MMDeviceEnumerator)").map_err(|_| {
                DeviceError::NoDevice(format!(
                    "no audio endpoint enumerator (0x{:08x})",
                    hr as u32
                ))
            })?;

            let mut device: *mut c_void = std::ptr::null_mut();
            let get_default: extern "system" fn(
                *mut c_void,
                i32,
                i32,
                *mut *mut c_void,
            ) -> Hresult = std::mem::transmute(*vtable(enumerator).add(4));
            let hr = get_default(enumerator, E_RENDER, E_CONSOLE, &mut device);
            release(enumerator);
            if hr < 0 || device.is_null() {
                return Err(DeviceError::NoDevice(format!(
                    "GetDefaultAudioEndpoint failed: 0x{:08x}",
                    hr as u32
                )));
            }

            let mut client: *mut c_void = std::ptr::null_mut();
            let activate: extern "system" fn(
                *mut c_void,
                *const Guid,
                u32,
                *const c_void,
                *mut *mut c_void,
            ) -> Hresult = std::mem::transmute(*vtable(device).add(3));
            let hr = activate(
                device,
                &IID_IAUDIO_CLIENT,
                CLSCTX_ALL,
                std::ptr::null(),
                &mut client,
            );
            release(device);
            if hr < 0 || client.is_null() {
                return Err(DeviceError::NoDevice(format!(
                    "IMMDevice::Activate(IAudioClient) failed: 0x{:08x}",
                    hr as u32
                )));
            }

            // GetMixFormat (vtable index 8).
            let mut format_ptr: *mut WaveFormatEx = std::ptr::null_mut();
            let get_mix_format: extern "system" fn(*mut c_void, *mut *mut WaveFormatEx) -> Hresult =
                std::mem::transmute(*vtable(client).add(8));
            let hr = get_mix_format(client, &mut format_ptr);
            if hr < 0 || format_ptr.is_null() {
                release(client);
                return Err(DeviceError::Backend(format!(
                    "GetMixFormat failed: 0x{:08x}",
                    hr as u32
                )));
            }
            let wave = *format_ptr;
            let parsed = parse_format(format_ptr);
            let (format, bits_per_sample) = match parsed {
                Ok(parsed) => parsed,
                Err(error) => {
                    CoTaskMemFree(format_ptr as *const c_void);
                    release(client);
                    return Err(error);
                }
            };
            let sample_rate = wave.samples_per_sec;
            let channels = wave.channels;
            if sample_rate == 0 || channels == 0 {
                CoTaskMemFree(format_ptr as *const c_void);
                release(client);
                return Err(DeviceError::UnsupportedFormat(format!(
                    "invalid mix format: {sample_rate} Hz, {channels} channels"
                )));
            }

            let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            if event.is_null() {
                CoTaskMemFree(format_ptr as *const c_void);
                release(client);
                return Err(DeviceError::Backend("CreateEventW failed".to_owned()));
            }

            // Initialize (vtable index 3).
            let initialize: extern "system" fn(
                *mut c_void,
                i32,
                u32,
                i64,
                i64,
                *const WaveFormatEx,
                *const Guid,
            ) -> Hresult = std::mem::transmute(*vtable(client).add(3));
            let hr = initialize(
                client,
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_NOPERSIST,
                BUFFER_DURATION_100NS,
                0,
                format_ptr,
                std::ptr::null(),
            );
            CoTaskMemFree(format_ptr as *const c_void);
            if hr < 0 {
                CloseHandle(event);
                release(client);
                return Err(DeviceError::Backend(format!(
                    "IAudioClient::Initialize failed: 0x{:08x}",
                    hr as u32
                )));
            }
            // SetEventHandle (vtable index 13).
            let set_event: extern "system" fn(*mut c_void, Handle) -> Hresult =
                std::mem::transmute(*vtable(client).add(13));
            let hr = set_event(client, event);
            if hr < 0 {
                CloseHandle(event);
                release(client);
                return Err(DeviceError::Backend(format!(
                    "SetEventHandle failed: 0x{:08x}",
                    hr as u32
                )));
            }
            // GetBufferSize (vtable index 4).
            let mut buffer_frames = 0u32;
            let get_buffer_size: extern "system" fn(*mut c_void, *mut u32) -> Hresult =
                std::mem::transmute(*vtable(client).add(4));
            let hr = get_buffer_size(client, &mut buffer_frames);
            if hr < 0 || buffer_frames == 0 {
                CloseHandle(event);
                release(client);
                return Err(DeviceError::Backend(format!(
                    "GetBufferSize failed: 0x{:08x}",
                    hr as u32
                )));
            }
            // GetService(IAudioRenderClient) (vtable index 14).
            let mut render: *mut c_void = std::ptr::null_mut();
            let get_service: extern "system" fn(
                *mut c_void,
                *const Guid,
                *mut *mut c_void,
            ) -> Hresult = std::mem::transmute(*vtable(client).add(14));
            let hr = get_service(client, &IID_IAUDIO_RENDER_CLIENT, &mut render);
            if hr < 0 || render.is_null() {
                CloseHandle(event);
                release(client);
                return Err(DeviceError::Backend(format!(
                    "GetService(IAudioRenderClient) failed: 0x{:08x}",
                    hr as u32
                )));
            }
            // Start (vtable index 10).
            let start: extern "system" fn(*mut c_void) -> Hresult =
                std::mem::transmute(*vtable(client).add(10));
            let hr = start(client);
            if hr < 0 {
                release(render);
                CloseHandle(event);
                release(client);
                return Err(DeviceError::Backend(format!(
                    "IAudioClient::Start failed: 0x{:08x}",
                    hr as u32
                )));
            }

            let info = DeviceInfo {
                sample_rate,
                channels,
                bits_per_sample,
                format,
                buffer_frames,
            };
            let _ = ready.send(Ok(info));

            let bytes_per_frame = usize::from(bits_per_sample / 8) * usize::from(channels);
            let mut samples: Vec<f32> = Vec::new();
            let mut encoded: Vec<u8> = Vec::new();
            let mut result: Result<(), DeviceError> = Ok(());
            let get_padding: extern "system" fn(*mut c_void, *mut u32) -> Hresult =
                std::mem::transmute(*vtable(client).add(6));
            let render_get_buffer: extern "system" fn(*mut c_void, u32, *mut *mut u8) -> Hresult =
                std::mem::transmute(*vtable(render).add(3));
            let render_release_buffer: extern "system" fn(*mut c_void, u32, u32) -> Hresult =
                std::mem::transmute(*vtable(render).add(4));
            loop {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let wait = WaitForSingleObject(event, 50);
                if wait != WAIT_OBJECT_0 {
                    continue;
                }
                let mut padding = 0u32;
                let hr = get_padding(client, &mut padding);
                if hr < 0 {
                    result = Err(DeviceError::Backend(format!(
                        "GetCurrentPadding failed: 0x{:08x}",
                        hr as u32
                    )));
                    break;
                }
                let available = buffer_frames.saturating_sub(padding);
                if available == 0 {
                    continue;
                }
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let hr = render_get_buffer(render, available, &mut data_ptr);
                if hr < 0 || data_ptr.is_null() {
                    result = Err(DeviceError::Backend(format!(
                        "IAudioRenderClient::GetBuffer failed: 0x{:08x}",
                        hr as u32
                    )));
                    break;
                }
                let data_len = available as usize * bytes_per_frame;
                let data = std::slice::from_raw_parts_mut(data_ptr, data_len);
                samples.resize(available as usize * usize::from(channels), 0.0);
                fill(&mut samples, sample_rate, channels);
                if let Err(error) =
                    encode_device_samples(&samples, format, bits_per_sample, &mut encoded)
                {
                    result = Err(error);
                    let _ = render_release_buffer(render, 0, 0);
                    break;
                }
                let copy_len = data.len().min(encoded.len());
                data[..copy_len].copy_from_slice(&encoded[..copy_len]);
                for byte in data[copy_len..].iter_mut() {
                    *byte = 0;
                }
                let hr = render_release_buffer(render, available, 0);
                if hr < 0 {
                    result = Err(DeviceError::Backend(format!(
                        "ReleaseBuffer failed: 0x{:08x}",
                        hr as u32
                    )));
                    break;
                }
            }
            let stop_fn: extern "system" fn(*mut c_void) -> Hresult =
                std::mem::transmute(*vtable(client).add(11));
            let _ = stop_fn(client);
            release(render);
            CloseHandle(event);
            release(client);
            result
        }
    }

    unsafe fn parse_format(
        format_ptr: *const WaveFormatEx,
    ) -> Result<(SampleFormat, u16), DeviceError> {
        unsafe {
            let wave = *format_ptr;
            let format = match wave.format_tag {
                3 => SampleFormat::F32,
                1 => SampleFormat::Pcm,
                0xFFFE => {
                    // WAVEFORMATEXTENSIBLE.SubFormat starts at byte offset 24.
                    let sub_format =
                        std::ptr::read_unaligned((format_ptr as *const u8).add(24) as *const u32);
                    match sub_format {
                        3 => SampleFormat::F32,
                        1 => SampleFormat::Pcm,
                        other => {
                            return Err(DeviceError::UnsupportedFormat(format!(
                                "extensible mix format sub-format 0x{other:08x}"
                            )));
                        }
                    }
                }
                other => {
                    return Err(DeviceError::UnsupportedFormat(format!(
                        "mix format tag 0x{other:04x}"
                    )));
                }
            };
            let bits = wave.bits_per_sample;
            let supported = matches!(
                (format, bits),
                (SampleFormat::F32, 32) | (SampleFormat::Pcm, 16) | (SampleFormat::Pcm, 32)
            );
            if !supported {
                return Err(DeviceError::UnsupportedFormat(format!(
                    "{format:?} {bits}-bit"
                )));
            }
            Ok((format, bits))
        }
    }
}

#[cfg(not(windows))]
mod wasapi {
    use super::{DeviceError, DeviceInfo};
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::SyncSender;
    use std::sync::Arc;

    pub(super) fn run_device<F>(
        _fill: F,
        _stop: Arc<AtomicBool>,
        ready: SyncSender<Result<DeviceInfo, DeviceError>>,
    ) where
        F: FnMut(&mut [f32], u32, u16) + Send + 'static,
    {
        let _ = ready.send(Err(DeviceError::Unsupported));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_float_and_pcm_with_clamping() {
        let samples = [0.0_f32, 0.5, -0.5, 1.5, -2.0, f32::NAN, f32::INFINITY];
        let mut bytes = Vec::new();
        encode_device_samples(&samples, SampleFormat::F32, 32, &mut bytes).unwrap();
        assert_eq!(bytes.len(), samples.len() * 4);
        assert_eq!(f32::from_le_bytes(bytes[0..4].try_into().unwrap()), 0.0);
        assert_eq!(f32::from_le_bytes(bytes[4..8].try_into().unwrap()), 0.5);
        assert_eq!(f32::from_le_bytes(bytes[8..12].try_into().unwrap()), -0.5);
        assert_eq!(f32::from_le_bytes(bytes[12..16].try_into().unwrap()), 1.0);
        assert_eq!(f32::from_le_bytes(bytes[16..20].try_into().unwrap()), -1.0);
        assert_eq!(f32::from_le_bytes(bytes[20..24].try_into().unwrap()), 0.0);
        assert_eq!(f32::from_le_bytes(bytes[24..28].try_into().unwrap()), 0.0);

        encode_device_samples(&samples, SampleFormat::Pcm, 16, &mut bytes).unwrap();
        assert_eq!(bytes.len(), samples.len() * 2);
        assert_eq!(i16::from_le_bytes([bytes[0], bytes[1]]), 0);
        assert_eq!(i16::from_le_bytes([bytes[2], bytes[3]]), 16_384);
        assert_eq!(i16::from_le_bytes([bytes[4], bytes[5]]), -16_384);
        assert_eq!(i16::from_le_bytes([bytes[6], bytes[7]]), i16::MAX);
        assert_eq!(i16::from_le_bytes([bytes[8], bytes[9]]), -i16::MAX);
        assert_eq!(i16::from_le_bytes([bytes[10], bytes[11]]), 0);
        assert_eq!(i16::from_le_bytes([bytes[12], bytes[13]]), 0);

        encode_device_samples(&[1.0], SampleFormat::Pcm, 32, &mut bytes).unwrap();
        assert_eq!(
            i32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            i32::MAX
        );

        assert!(matches!(
            encode_device_samples(&[0.0], SampleFormat::Pcm, 8, &mut bytes),
            Err(DeviceError::UnsupportedFormat(_))
        ));
        assert!(matches!(
            encode_device_samples(&[0.0], SampleFormat::F32, 16, &mut bytes),
            Err(DeviceError::UnsupportedFormat(_))
        ));
    }

    #[test]
    fn wav_sink_and_resampler_work_without_a_device() {
        let mut sink = WavSink::new(48_000, 2).unwrap();
        let mut phase = 0.0_f32;
        sink.render(480, &mut |out, _rate, _channels| {
            for (index, sample) in out.iter_mut().enumerate() {
                if index % 2 == 0 {
                    phase += 0.05;
                }
                *sample = phase.sin() * 0.5;
            }
        })
        .unwrap();
        assert_eq!(sink.frames(), 480);
        let wav = sink.to_wav();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 3);
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 2);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 48_000);
        assert_eq!(wav.len(), 44 + 480 * 2 * 4);
        assert!(sink
            .pcm_bytes()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|chunk| { f32::from_le_bytes(*chunk).abs() > 0.1 }));

        let mut resampler = StreamResampler::new(48_000, 2, 96_000, 2).unwrap();
        let input: Vec<f32> = (0..4).flat_map(|i| [i as f32, -(i as f32)]).collect();
        let mut out = vec![0.0_f32; 8 * 2];
        resampler.process(&input, &mut out);
        assert!((out[0] - 0.0).abs() < 1e-6);
        // 2x upsampling: output frame 2 lands on source frame 1.
        assert!((out[2 * 2] - 1.0).abs() < 1e-6, "out={out:?}");
        assert!((out[3 * 2] - 1.5).abs() < 1e-6, "out={out:?}");
        let mut mono = vec![0.0_f32; 8 * 6];
        let mut resampler = StreamResampler::new(48_000, 2, 48_000, 6).unwrap();
        resampler.process(&input, &mut mono);
        assert!((mono[0] - 0.0).abs() < 1e-6);
        assert!(mono[2..6].iter().all(|sample| *sample == 0.0));
        assert!(StreamResampler::new(0, 2, 48_000, 2).is_err());
    }

    #[test]
    fn error_display_mentions_the_problem() {
        let text = DeviceError::UnsupportedFormat("Pcm 24-bit".to_owned()).to_string();
        assert!(text.contains("Pcm 24-bit"), "{text}");
        assert!(DeviceError::Unsupported.to_string().contains("unsupported"));
        assert_eq!(backend_available(), cfg!(windows));
    }

    #[test]
    #[ignore = "requires a real Windows audio output endpoint"]
    fn opens_default_output_when_available() {
        let stream = DeviceStream::open_default(|out, _rate, _channels| {
            for sample in out.iter_mut() {
                *sample = 0.0;
            }
        })
        .expect("default audio output device");
        let info = stream.info();
        assert!(info.sample_rate >= 8_000);
        assert!(info.channels >= 1);
        assert!(info.buffer_frames > 0);
        std::thread::sleep(std::time::Duration::from_millis(150));
        stream.stop();
    }
}
