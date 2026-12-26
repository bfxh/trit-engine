//! `DeviceStream` and its impl / drop glue.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Running output stream. Dropping it (or calling [`DeviceStream::stop`])
/// signals the render thread and joins it.
pub struct DeviceStream {
    pub(super) info: DeviceInfo,
    pub(super) stop: Arc<AtomicBool>,
    pub(super) thread: Option<JoinHandle<()>>,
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

    pub(super) fn shutdown(&mut self) {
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
