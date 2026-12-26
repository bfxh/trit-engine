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

mod encode;
mod stream;
mod types;
mod wav;

pub use self::encode::{backend_available, encode_device_samples};
pub use self::stream::DeviceStream;
pub use self::types::{DeviceError, DeviceInfo, SampleFormat};
pub use self::wav::{StreamResampler, WavSink};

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
mod tests;
