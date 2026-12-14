//! Audio reactive capture and processing engine.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_os = "macos"))]
use std::sync::mpsc::Receiver;
#[cfg(target_os = "macos")]
use std::sync::mpsc::{channel, Receiver, Sender};
#[cfg(target_os = "macos")]
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
#[allow(non_snake_case)]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AudioStreamBasicDescription {
    pub mSampleRate: f64,
    pub mFormatID: u32,
    pub mFormatFlags: u32,
    pub mBytesPerPacket: u32,
    pub mFramesPerPacket: u32,
    pub mBytesPerFrame: u32,
    pub mChannelsPerFrame: u32,
    pub mBitsPerChannel: u32,
    pub mReserved: u32,
}

#[cfg(target_os = "macos")]
#[allow(non_snake_case)]
#[repr(C)]
pub struct AudioQueueBuffer {
    pub mAudioDataBytesCapacity: u32,
    pub mAudioData: *mut std::ffi::c_void,
    pub mAudioDataByteSize: u32,
    pub mUserData: *mut std::ffi::c_void,
    pub mPacketDescriptionCapacity: u32,
    pub mPacketDescriptions: *mut std::ffi::c_void,
    pub mPacketDescriptionCount: u32,
}

#[cfg(target_os = "macos")]
pub type AudioQueueRef = *mut std::ffi::c_void;
#[cfg(target_os = "macos")]
pub type AudioQueueBufferRef = *mut AudioQueueBuffer;

#[cfg(target_os = "macos")]
#[allow(non_snake_case)]
pub type AudioQueueInputCallback = unsafe extern "C" fn(
    inUserData: *mut std::ffi::c_void,
    inAQ: AudioQueueRef,
    inBuffer: AudioQueueBufferRef,
    inStartTime: *const std::ffi::c_void,
    inNumberPacketDescriptions: u32,
    inPacketDescs: *const std::ffi::c_void,
);

#[cfg(target_os = "macos")]
#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioQueueNewInput(
        inFormat: *const AudioStreamBasicDescription,
        inCallbackProc: AudioQueueInputCallback,
        inUserData: *mut std::ffi::c_void,
        inCallbackRunLoop: *mut std::ffi::c_void,
        inCallbackRunLoopMode: *mut std::ffi::c_void,
        inFlags: u32,
        outAQ: *mut AudioQueueRef,
    ) -> i32;

    fn AudioQueueAllocateBuffer(
        inAQ: AudioQueueRef,
        inBufferByteSize: u32,
        outBuffer: *mut AudioQueueBufferRef,
    ) -> i32;

    fn AudioQueueEnqueueBuffer(
        inAQ: AudioQueueRef,
        inBuffer: AudioQueueBufferRef,
        inNumPacketDescs: u32,
        inPacketDescs: *const std::ffi::c_void,
    ) -> i32;

    fn AudioQueueStart(inAQ: AudioQueueRef, inStartTime: *const std::ffi::c_void) -> i32;

    fn AudioQueueStop(inAQ: AudioQueueRef, inImmediate: u8) -> i32;

    fn AudioQueueDispose(inAQ: AudioQueueRef, inImmediate: u8) -> i32;
}

#[cfg(target_os = "macos")]
const K_AUDIO_FORMAT_LINEAR_PCM: u32 = 0x6C70636D; // 'lpcm'
#[cfg(target_os = "macos")]
const K_LINEAR_PCM_FORMAT_FLAG_IS_SIGNED_INTEGER: u32 = 4;
#[cfg(target_os = "macos")]
const K_LINEAR_PCM_FORMAT_FLAG_IS_PACKED: u32 = 8;

#[cfg(target_os = "macos")]
#[link(name = "AVFoundation", kind = "framework")]
extern "C" {
    /// `AVMediaTypeAudio` from AVFoundation, so the framework is loaded before
    /// `AVCaptureDevice` is looked up and the media type is the platform's own
    /// constant rather than a hand-written string.
    static AVMediaTypeAudio: *const objc2::runtime::AnyObject;
}

/// macOS's answer to "may this process use the microphone right now?".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicrophoneAccess {
    /// The user has not been asked yet. Starting capture raises the prompt.
    NotDetermined,
    /// Parental controls or an MDM policy forbid it; the user cannot grant it.
    Restricted,
    /// The user switched Lumen off in System Settings, or declined the prompt.
    Denied,
    /// Capture is allowed.
    Authorized,
}

/// Map `AVAuthorizationStatus` to our enum. Kept pure so the mapping is
/// testable without touching TCC.
pub fn microphone_access_from_status(status: isize) -> MicrophoneAccess {
    match status {
        0 => MicrophoneAccess::NotDetermined,
        1 => MicrophoneAccess::Restricted,
        2 => MicrophoneAccess::Denied,
        3 => MicrophoneAccess::Authorized,
        _ => MicrophoneAccess::NotDetermined,
    }
}

/// Ask TCC what it currently thinks, instead of inferring from the audio queue.
///
/// `AudioQueueNewInput` is not a permission probe: with microphone access
/// revoked it can still create a queue and hand back silence, so the Music tab
/// used to show "Listening & reactive…" while recording nothing. This call
/// reads the live decision, including a revocation made while the app is
/// running, so the toggle can be refused instead of lying.
#[cfg(target_os = "macos")]
pub fn microphone_access() -> MicrophoneAccess {
    use objc2::msg_send;
    use objc2::runtime::AnyClass;

    let Some(cls) = AnyClass::get(c"AVCaptureDevice") else {
        // AVFoundation should always be present on macOS. If it is not, fall
        // through to capture, which has its own error path.
        return MicrophoneAccess::NotDetermined;
    };

    let media = unsafe { AVMediaTypeAudio };
    if media.is_null() {
        return MicrophoneAccess::NotDetermined;
    }

    let status: isize = unsafe { msg_send![cls, authorizationStatusForMediaType: media] };
    microphone_access_from_status(status)
}

#[cfg(not(target_os = "macos"))]
pub fn microphone_access() -> MicrophoneAccess {
    MicrophoneAccess::NotDetermined
}

/// Number of visualizer bands. The Music tab draws exactly this many bars, and
/// the band edges are computed once from it, so the two cannot drift apart.
pub const NUM_BANDS: usize = 24;

/// Capture format, shared by the audio queue and the transform. The band edges
/// are derived from these two numbers, so a change here moves the bands with it
/// instead of silently mislabelling every bar.
pub const SAMPLE_RATE: f64 = 16000.0;
pub const FFT_SIZE: usize = 1024;

pub struct AudioLevelMeasurement {
    /// Envelope, for the bulb pulse. Unchanged by the spectrum work.
    pub rms: f32,
    pub peak: f32,
    /// Measured magnitude per band, 0.0..=1.0, low frequency first. These are
    /// real numbers from the transform; the UI renders them as received.
    pub bands: [f32; NUM_BANDS],
}

#[cfg(target_os = "macos")]
struct AudioCallbackContext {
    sender: Sender<AudioLevelMeasurement>,
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn audio_input_callback(
    user_data: *mut std::ffi::c_void,
    in_aq: AudioQueueRef,
    in_buffer: AudioQueueBufferRef,
    _in_start_time: *const std::ffi::c_void,
    _in_number_packet_descriptions: u32,
    _in_packet_descs: *const std::ffi::c_void,
) {
    if user_data.is_null() || in_buffer.is_null() {
        return;
    }
    let ctx = &*(user_data as *const AudioCallbackContext);
    let buf = &*in_buffer;
    let reported = buf.mAudioDataByteSize as usize;
    // The slice below is built from `mAudioDataByteSize`, so that field is the
    // one that has to be bounded. `mAudioData` points at a buffer of
    // `mAudioDataBytesCapacity` bytes; CoreAudio sets the size, but a slice
    // longer than the allocation is undefined behaviour, and this is the only
    // place in the file where a length from outside Rust becomes a slice
    // length. Clamping costs one comparison per callback and removes the
    // assumption that the framework never over-reports.
    let byte_size = reported.min(buf.mAudioDataBytesCapacity as usize);
    let sample_count = byte_size / std::mem::size_of::<i16>();

    if sample_count > 0 && !buf.mAudioData.is_null() {
        let samples = std::slice::from_raw_parts(buf.mAudioData as *const i16, sample_count);
        let rms = compute_rms(samples);
        let peak = compute_peak(samples);
        // The transform runs on the audio thread, on the block we already have.
        // It is a 1024-point FFT every ~64ms, which is nothing next to the
        // network write the result eventually drives.
        let bands = spectrum_bands(samples, SAMPLE_RATE, NUM_BANDS);
        let mut band_array = [0.0f32; NUM_BANDS];
        for (slot, value) in band_array.iter_mut().zip(bands.iter()) {
            *slot = *value;
        }
        let _ = ctx.sender.send(AudioLevelMeasurement {
            rms,
            peak,
            bands: band_array,
        });
    }

    let _ = AudioQueueEnqueueBuffer(in_aq, in_buffer, 0, std::ptr::null());
}

#[cfg(target_os = "macos")]
pub struct CoreAudioCapture {
    queue: AudioQueueRef,
    _context: Box<AudioCallbackContext>,
    running: Arc<AtomicBool>,
}

#[cfg(target_os = "macos")]
impl CoreAudioCapture {
    pub fn start() -> Result<(Self, Receiver<AudioLevelMeasurement>), String> {
        let (sender, receiver) = channel();
        let context = Box::new(AudioCallbackContext { sender });
        let context_ptr =
            Box::as_ref(&context) as *const AudioCallbackContext as *mut std::ffi::c_void;

        let sample_rate = SAMPLE_RATE;
        let channels = 1;
        let bytes_per_sample = 2; // 16-bit
        let format = AudioStreamBasicDescription {
            mSampleRate: sample_rate,
            mFormatID: K_AUDIO_FORMAT_LINEAR_PCM,
            mFormatFlags: K_LINEAR_PCM_FORMAT_FLAG_IS_SIGNED_INTEGER
                | K_LINEAR_PCM_FORMAT_FLAG_IS_PACKED,
            mBytesPerPacket: bytes_per_sample * channels,
            mFramesPerPacket: 1,
            mBytesPerFrame: bytes_per_sample * channels,
            mChannelsPerFrame: channels,
            mBitsPerChannel: 16,
            mReserved: 0,
        };

        let mut queue: AudioQueueRef = std::ptr::null_mut();
        let status = unsafe {
            AudioQueueNewInput(
                &format,
                audio_input_callback,
                context_ptr,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                &mut queue,
            )
        };

        if status != 0 || queue.is_null() {
            return Err(format!("AudioQueueNewInput failed with status {status}"));
        }

        // Allocate and enqueue 3 buffers (approx 64ms each: 1024 samples * 2 bytes = 2048 bytes)
        let buffer_size = 2048;
        for _ in 0..3 {
            let mut buf: AudioQueueBufferRef = std::ptr::null_mut();
            let alloc_status = unsafe { AudioQueueAllocateBuffer(queue, buffer_size, &mut buf) };
            if alloc_status != 0 || buf.is_null() {
                unsafe { AudioQueueDispose(queue, 1) };
                return Err(format!(
                    "AudioQueueAllocateBuffer failed with status {alloc_status}"
                ));
            }
            let enq_status = unsafe { AudioQueueEnqueueBuffer(queue, buf, 0, std::ptr::null()) };
            if enq_status != 0 {
                unsafe { AudioQueueDispose(queue, 1) };
                return Err(format!(
                    "AudioQueueEnqueueBuffer failed with status {enq_status}"
                ));
            }
        }

        let start_status = unsafe { AudioQueueStart(queue, std::ptr::null()) };
        if start_status != 0 {
            unsafe { AudioQueueDispose(queue, 1) };
            return Err(format!("AudioQueueStart failed with status {start_status}"));
        }

        let running = Arc::new(AtomicBool::new(true));

        Ok((
            Self {
                queue,
                _context: context,
                running,
            },
            receiver,
        ))
    }

    pub fn stop(&mut self) {
        if !self.queue.is_null() && self.running.swap(false, Ordering::SeqCst) {
            unsafe {
                AudioQueueStop(self.queue, 1);
                AudioQueueDispose(self.queue, 1);
            }
            self.queue = std::ptr::null_mut();
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for CoreAudioCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(not(target_os = "macos"))]
pub struct CoreAudioCapture;

#[cfg(not(target_os = "macos"))]
impl CoreAudioCapture {
    pub fn start() -> Result<(Self, Receiver<AudioLevelMeasurement>), String> {
        Err("CoreAudio microphone capture is only available on macOS".to_string())
    }

    pub fn stop(&mut self) {}
}

#[derive(Debug, Clone, PartialEq)]
pub struct PulseAction {
    pub brightness: u8,
    pub hue: u16,
}

pub struct AudioPulseController {
    min_interval: Duration,
    last_packet_at: Option<Instant>,
    current_hue: u16,
}

impl AudioPulseController {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last_packet_at: None,
            current_hue: 0,
        }
    }

    pub fn process(&mut self, rms: f32, sensitivity: u8, now: Instant) -> Option<PulseAction> {
        // Sensitivity maps onto a dBFS gate, not a linear RMS one.
        //
        // The old linear mapping (0.01 + sens_factor * 0.30) put the threshold
        // at 0.100 RMS for the default sensitivity of 70 -- that is -20 dBFS,
        // which music played through speakers and picked up by a laptop mic
        // never reaches (it lands around -40 to -30 dBFS). The visualizer kept
        // moving because the bands are computed regardless, but the bulb pulse
        // was gated behind a level that never arrived, so the light sat still
        // while the bars danced. That is the "colour changes but no visible
        // change in the light" report.
        //
        // A dB gate tracks how loud things actually sound: 0 = -10 dBFS (only
        // loud music), 100 = -60 dBFS (almost anything). Default 70 = -45 dBFS.
        let sens = sensitivity.min(100) as f32;
        let threshold_db = -10.0 - (sens / 100.0) * 50.0;
        let threshold = 10f32.powf(threshold_db / 20.0);

        if rms < threshold {
            return None;
        }

        // Throttle check
        if let Some(last) = self.last_packet_at {
            if now.duration_since(last) < self.min_interval {
                return None;
            }
        }

        self.last_packet_at = Some(now);

        // Reactive brightness (20% to 100%), measured in dB above the gate so
        // a quiet passage still produces visible movement instead of pinning
        // to the floor the way a linear ratio does.
        let rms_db = 20.0 * rms.max(1e-6).log10();
        let headroom = (threshold_db + 20.0 - rms_db).max(1.0);
        let ratio = ((rms_db - threshold_db) / headroom).clamp(0.0, 1.0);
        let brightness = (20.0 + ratio * 80.0).round() as u8;

        // Shift hue on each beat
        self.current_hue = (self.current_hue + 15) % 360;

        Some(PulseAction {
            brightness,
            hue: self.current_hue,
        })
    }
}

/// In-place iterative radix-2 Cooley-Tukey FFT.
///
/// Hand-rolled because the crate has no numeric dependencies and adding one for
/// a 1024-point transform is not worth the build cost. `re.len()` must be a
/// power of two; `im` is zeroed by the caller for a real input.
pub fn fft_in_place(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert_eq!(n, im.len());
    if n <= 1 || im.len() != n {
        return;
    }
    // Never index past the end on a bad size. The release profile is
    // panic = "abort", so an out-of-bounds here does not unwind: it kills the
    // whole app from the audio thread, which is exactly what happened when the
    // capture block was 896 samples instead of 1024. Transform the largest
    // power-of-two prefix instead of trusting the caller.
    if !n.is_power_of_two() {
        let usable = n.next_power_of_two() >> 1;
        if usable < 2 {
            return;
        }
        fft_in_place(&mut re[..usable], &mut im[..usable]);
        return;
    }

    // Bit-reversal permutation.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    // Butterflies, doubling the span each pass.
    let mut len = 2usize;
    while len <= n {
        let angle = -2.0 * std::f64::consts::PI / len as f64;
        let w_re = angle.cos() as f32;
        let w_im = angle.sin() as f32;
        let half = len / 2;
        let mut start = 0usize;
        while start < n {
            let mut cur_re = 1.0f32;
            let mut cur_im = 0.0f32;
            for k in 0..half {
                let i = start + k;
                let j = i + half;
                let t_re = cur_re * re[j] - cur_im * im[j];
                let t_im = cur_re * im[j] + cur_im * re[j];
                re[j] = re[i] - t_re;
                im[j] = im[i] - t_im;
                re[i] += t_re;
                im[i] += t_im;
                let next_re = cur_re * w_re - cur_im * w_im;
                cur_im = cur_re * w_im + cur_im * w_re;
                cur_re = next_re;
            }
            start += len;
        }
        len <<= 1;
    }
}

/// Lower edge of every band, in Hz, plus the Nyquist end.
///
/// Log-spaced because that is how hearing works: a linear split would give the
/// bottom bar 300 Hz of bass and the top bar 300 Hz of treble, so music would
/// light up the right half of the display and nothing else. The first band
/// starts at 40 Hz, below which a 16 kHz capture has almost no energy.
pub fn band_edges(sample_rate: f64, fft_size: usize, bands: usize) -> Vec<f64> {
    let nyquist = sample_rate / 2.0;
    let low = 40.0f64.min(nyquist);
    let mut edges = Vec::with_capacity(bands + 1);
    for b in 0..=bands {
        let t = b as f64 / bands as f64;
        // Exponential interpolation from `low` to Nyquist.
        edges.push(low * (nyquist / low).powf(t));
    }
    // Guard against a degenerate bin range at the top.
    let bin_hz = sample_rate / fft_size as f64;
    debug_assert!(edges[bands] > bin_hz, "top band must span a real bin");
    edges
}

/// Magnitude per band from one block of samples, 0.0..=1.0, low first.
///
/// A Hann window first: without it, a tone that does not land on an exact bin
/// leaks across the whole spectrum and every bar twitches. Normalisation is by
/// the window's coherent gain so a full-scale sine reads near 1.0 rather than
/// depending on where it falls between bins.
pub fn spectrum_bands(samples: &[i16], sample_rate: f64, bands: usize) -> Vec<f32> {
    // Always transform a fixed FFT_SIZE block, zero-padded when the capture
    // block is short. The audio queue hands back whatever it has -- 896 and 868
    // samples were both observed -- and a variable n is wrong twice over: the
    // radix-2 transform needs a power of two (a non-power-of-two n wrote past
    // the end of the buffer and aborted the app), and a shifting n moves every
    // band edge, so the same note would land in a different bar each block.
    let n = FFT_SIZE;
    let mut re = vec![0.0f32; n];
    let mut im = vec![0.0f32; n];

    // Hann window, applied to whatever we have (zero-padded if short).
    let mut window_sum = 0.0f64;
    for (i, slot) in re.iter_mut().enumerate() {
        let w = 0.5 * (1.0 - (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos());
        window_sum += w;
        let s = samples.get(i).copied().unwrap_or(0) as f64 / 32768.0;
        *slot = (s * w) as f32;
    }
    if window_sum <= 0.0 {
        return vec![0.0; bands];
    }

    fft_in_place(&mut re, &mut im);

    let edges = band_edges(sample_rate, n, bands);
    let bin_hz = sample_rate / n as f64;
    // Amplitude normalisation: the window halves the mean, so scale by 2/sum.
    let norm = (2.0 / window_sum) as f32;

    let mut out = vec![0.0f32; bands];
    for b in 0..bands {
        let lo = (edges[b] / bin_hz).floor().max(1.0) as usize;
        let hi = (edges[b + 1] / bin_hz).ceil() as usize;
        let hi = hi.min(n / 2).max(lo);
        let mut peak = 0.0f32;
        for k in lo..=hi {
            if k >= n / 2 {
                break;
            }
            let mag = (re[k] * re[k] + im[k] * im[k]).sqrt() * norm;
            if mag > peak {
                peak = mag;
            }
        }
        // dB-ish compression: quiet detail stays visible without the loudest
        // band pinning every bar to the ceiling.
        out[b] = peak.clamp(0.0, 1.0).sqrt();
    }
    out
}

pub fn compute_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let norm = s as f64 / 32768.0;
            norm * norm
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

pub fn compute_peak(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let max_abs = samples
        .iter()
        .map(|&s| s.saturating_abs() as u32)
        .max()
        .unwrap_or(0);
    (max_abs as f32 / 32768.0).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_rms_and_peak_on_silence() {
        let samples = [0i16; 100];
        assert_eq!(compute_rms(&samples), 0.0);
        assert_eq!(compute_peak(&samples), 0.0);
    }

    #[test]
    fn compute_rms_and_peak_on_full_scale_square_wave() {
        let samples = [32767i16, -32768i16, 32767i16, -32768i16];
        let rms = compute_rms(&samples);
        let peak = compute_peak(&samples);
        assert!((rms - 1.0).abs() < 0.01);
        assert!((peak - 1.0).abs() < 0.01);
    }

    #[test]
    fn compute_rms_and_peak_on_empty_slice() {
        assert_eq!(compute_rms(&[]), 0.0);
        assert_eq!(compute_peak(&[]), 0.0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn avfoundation_is_linked_and_answers() {
        assert!(
            objc2::runtime::AnyClass::get(c"AVCaptureDevice").is_some(),
            "without the framework link, microphone_access silently degrades to NotDetermined"
        );
        // Reading the status must not prompt or panic; any variant is valid
        // because the grant belongs to whichever process runs the suite.
        let _ = microphone_access();
    }

    #[test]
    fn maps_every_av_authorization_status() {
        assert_eq!(
            microphone_access_from_status(0),
            MicrophoneAccess::NotDetermined
        );
        assert_eq!(
            microphone_access_from_status(1),
            MicrophoneAccess::Restricted
        );
        assert_eq!(microphone_access_from_status(2), MicrophoneAccess::Denied);
        assert_eq!(
            microphone_access_from_status(3),
            MicrophoneAccess::Authorized
        );
        // An unknown future value must not be mistaken for a grant.
        assert_eq!(
            microphone_access_from_status(99),
            MicrophoneAccess::NotDetermined
        );
    }

    #[test]
    fn throttles_rapid_audio_pulses() {
        let mut controller = AudioPulseController::new(Duration::from_millis(80));
        let start = Instant::now();

        // High RMS above threshold at t=0ms -> should emit packet
        let p1 = controller.process(0.5, 50, start);
        assert!(p1.is_some(), "first pulse should be emitted");

        // High RMS at t=30ms (under 80ms) -> should be throttled
        let p2 = controller.process(0.6, 50, start + Duration::from_millis(30));
        assert_eq!(p2, None, "pulse at 30ms should be throttled");

        // High RMS at t=90ms (over 80ms) -> should be emitted
        let p3 = controller.process(0.7, 50, start + Duration::from_millis(90));
        assert!(p3.is_some(), "pulse after 90ms should be emitted");
    }

    #[test]
    fn sensitivity_threshold_scales_trigger() {
        let mut controller = AudioPulseController::new(Duration::from_millis(80));
        let now = Instant::now();

        // Low sensitivity (10) with small audio RMS (0.05) -> below threshold, no pulse
        let quiet = controller.process(0.05, 10, now);
        assert_eq!(quiet, None);

        // High sensitivity (90) with small audio RMS (0.05) -> above threshold, emits pulse
        let loud_enough = controller.process(0.05, 90, now + Duration::from_millis(100));
        assert!(loud_enough.is_some());
    }

    #[test]
    fn a_440_hz_tone_peaks_in_the_band_that_contains_440_hz() {
        // The band-spacing test: a synthetic tone must land in one band, not
        // spread across all 24. 440 Hz is A4, mid-range, so it exercises the
        // log spacing rather than sitting in the first or last band.
        let samples: Vec<i16> = (0..FFT_SIZE)
            .map(|i| {
                let t = i as f64 / SAMPLE_RATE;
                (0.8 * (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 32767.0) as i16
            })
            .collect();

        let bands = spectrum_bands(&samples, SAMPLE_RATE, NUM_BANDS);
        let edges = band_edges(SAMPLE_RATE, FFT_SIZE, NUM_BANDS);

        let loudest = bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .map(|(i, _)| i)
            .expect("bands must not be empty");

        assert!(
            edges[loudest] <= 440.0 && 440.0 < edges[loudest + 1],
            "440 Hz landed in band {loudest} ({:.0}..{:.0} Hz), not the band containing 440 Hz",
            edges[loudest],
            edges[loudest + 1]
        );
    }

    #[test]
    fn a_single_tone_raises_one_band_and_silence_raises_none() {
        let tone: Vec<i16> = (0..FFT_SIZE)
            .map(|i| {
                let t = i as f64 / SAMPLE_RATE;
                (0.8 * (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 32767.0) as i16
            })
            .collect();
        let bands = spectrum_bands(&tone, SAMPLE_RATE, NUM_BANDS);
        let loud = bands.iter().filter(|&&b| b > 0.5).count();
        assert!(
            loud <= 2,
            "a single tone should light one band (two with leakage), lit {loud}"
        );

        let silence = spectrum_bands(&[0i16; FFT_SIZE], SAMPLE_RATE, NUM_BANDS);
        assert!(
            silence.iter().all(|&b| b < 0.01),
            "silence must produce flat bars, got {silence:?}"
        );
    }

    #[test]
    fn band_edges_are_ascending_and_cover_the_spectrum() {
        let edges = band_edges(SAMPLE_RATE, FFT_SIZE, NUM_BANDS);
        assert_eq!(edges.len(), NUM_BANDS + 1);
        for pair in edges.windows(2) {
            assert!(pair[1] > pair[0], "band edges must ascend: {edges:?}");
        }
        assert!((edges[NUM_BANDS] - SAMPLE_RATE / 2.0).abs() < 1.0);
    }

    #[test]
    fn fft_matches_a_direct_dft_on_a_known_input() {
        // Guards the hand-rolled transform against a butterfly or bit-reversal
        // mistake, which is the kind of bug that still looks like a spectrum.
        let n = 16usize;
        let mut re: Vec<f32> = (0..n).map(|i| (i as f32 * 0.7).sin()).collect();
        let original = re.clone();
        let mut im = vec![0.0f32; n];
        fft_in_place(&mut re, &mut im);

        for k in 0..n {
            let mut want_re = 0.0f64;
            let mut want_im = 0.0f64;
            for (i, &x) in original.iter().enumerate() {
                let angle = -2.0 * std::f64::consts::PI * k as f64 * i as f64 / n as f64;
                want_re += x as f64 * angle.cos();
                want_im += x as f64 * angle.sin();
            }
            assert!(
                (re[k] as f64 - want_re).abs() < 1e-3,
                "bin {k} real: got {} want {want_re}",
                re[k]
            );
            assert!(
                (im[k] as f64 - want_im).abs() < 1e-3,
                "bin {k} imag: got {} want {want_im}",
                im[k]
            );
        }
    }

    #[test]
    fn spectrum_handles_an_empty_block() {
        let bands = spectrum_bands(&[], SAMPLE_RATE, NUM_BANDS);
        assert_eq!(bands.len(), NUM_BANDS);
        assert!(bands.iter().all(|&b| b == 0.0));
    }

    #[test]
    fn a_short_capture_block_does_not_panic() {
        // The real crash: the audio queue returned 896 and 868 samples, not
        // 1024. `n` followed the block length, was not a power of two, and the
        // butterfly wrote one past the end. Release is panic = "abort", so this
        // killed the app from the audio thread.
        for len in [868usize, 896, 1000, 1023, 1025, 2048] {
            let samples: Vec<i16> = (0..len)
                .map(|i| {
                    let t = i as f64 / SAMPLE_RATE;
                    (0.5 * (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 32767.0) as i16
                })
                .collect();
            let bands = spectrum_bands(&samples, SAMPLE_RATE, NUM_BANDS);
            assert_eq!(bands.len(), NUM_BANDS, "len {len}");
            assert!(
                bands.iter().all(|b| b.is_finite()),
                "len {len} produced a non-finite band"
            );
        }
    }

    #[test]
    fn a_short_block_still_finds_the_tone() {
        // A short block must not just avoid panicking, it must still measure.
        // This is the case that actually runs on the user's machine.
        let samples: Vec<i16> = (0..896)
            .map(|i| {
                let t = i as f64 / SAMPLE_RATE;
                (0.8 * (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 32767.0) as i16
            })
            .collect();
        let bands = spectrum_bands(&samples, SAMPLE_RATE, NUM_BANDS);
        let edges = band_edges(SAMPLE_RATE, FFT_SIZE, NUM_BANDS);
        let loudest = bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .map(|(i, _)| i)
            .expect("bands must not be empty");
        assert!(
            edges[loudest] <= 440.0 && 440.0 < edges[loudest + 1],
            "440 Hz landed in band {loudest} on a 896-sample block"
        );
    }

    #[test]
    fn fft_refuses_a_non_power_of_two_size_without_writing_past_the_end() {
        // Directly exercises the guard: a 6-element transform must not panic.
        let mut re = vec![1.0f32; 6];
        let mut im = vec![0.0f32; 6];
        fft_in_place(&mut re, &mut im);
        assert!(re.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn default_sensitivity_pulses_on_quiet_speaker_music() {
        // The bug: at the default sensitivity of 70 the old linear threshold
        // was 0.100 RMS (-20 dBFS). Music through speakers picked up by a
        // laptop mic is around -40 to -30 dBFS, so the pulse never fired while
        // the visualizer kept moving.
        let mut controller = AudioPulseController::new(Duration::from_millis(80));
        let now = Instant::now();

        for (i, db) in [-40.0f32, -34.0, -30.0, -26.0].iter().enumerate() {
            let rms = 10f32.powf(db / 20.0);
            // Step past the throttle window: the controller emits at most one
            // pulse per interval, so the same `now` would silence the rest.
            let at = now + Duration::from_millis(100 * (i as u64 + 1));
            let pulse = controller.process(rms, 70, at);
            assert!(
                pulse.is_some(),
                "{db} dBFS (rms {rms:.4}) must pulse at the default sensitivity"
            );
        }
    }

    #[test]
    fn sensitivity_gate_is_monotonic_in_db() {
        // Higher sensitivity must always admit a quieter signal, never the
        // reverse. The old linear mapping was monotonic too, but on a scale
        // that did not match how loud anything actually is.
        let mut previous_threshold = f32::INFINITY;
        for sens in [0u8, 25, 50, 70, 85, 100] {
            let mut controller = AudioPulseController::new(Duration::from_millis(1));
            // Find the quietest level that pulses at this sensitivity.
            let mut threshold = 1.0f32;
            let mut probe = 0.0001f32;
            while probe < 1.0 {
                if controller.process(probe, sens, Instant::now()).is_some() {
                    threshold = probe;
                    break;
                }
                probe *= 1.05;
            }
            assert!(
                threshold <= previous_threshold,
                "sensitivity {sens} needed a louder signal than the setting below it"
            );
            previous_threshold = threshold;
        }
    }

    #[test]
    fn silence_never_pulses_at_any_sensitivity() {
        for sens in [0u8, 50, 70, 100] {
            let mut controller = AudioPulseController::new(Duration::from_millis(1));
            assert_eq!(
                controller.process(0.0, sens, Instant::now()),
                None,
                "silence must not pulse at sensitivity {sens}"
            );
        }
    }

    #[test]
    fn a_louder_signal_pulses_brighter() {
        let mut quiet_controller = AudioPulseController::new(Duration::from_millis(1));
        let mut loud_controller = AudioPulseController::new(Duration::from_millis(1));
        let now = Instant::now();
        let quiet = quiet_controller
            .process(10f32.powf(-44.0 / 20.0), 70, now)
            .expect("quiet music should pulse");
        let loud = loud_controller
            .process(10f32.powf(-14.0 / 20.0), 70, now)
            .expect("loud music should pulse");
        assert!(
            loud.brightness > quiet.brightness,
            "louder audio must be brighter: quiet {} vs loud {}",
            quiet.brightness,
            loud.brightness
        );
        assert!((20..=100).contains(&quiet.brightness));
        assert!((20..=100).contains(&loud.brightness));
    }

    #[test]
    fn core_audio_capture_lifecycle() {
        match CoreAudioCapture::start() {
            Ok((mut cap, _rx)) => {
                cap.stop();
            }
            Err(e) => {
                eprintln!("CoreAudio input unavailable in test environment: {e}");
            }
        }
    }
}
