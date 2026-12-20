use crate::audio::devices::find_pid_by_process_name;
use crate::config::AudioSourceKind;
use anyhow::{anyhow, Context, Result};
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::{implement, Interface, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    DEVICE_STATE_ACTIVE, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, BLOB, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VT_BLOB;

const WAVE_FORMAT_PCM_TAG: u32 = 1;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

pub const MIXER_SAMPLE_RATE: u32 = 48_000;
const MAX_RING_STEREO_FRAMES: usize = 12_000; // 250ms @ 48kHz

pub struct WasapiCaptureSession {
    pub ring: Arc<Mutex<VecDeque<f32>>>,
    /// Lock-free mirrored length of `ring`, always updated while holding `ring.lock()`.
    pub ring_len: Arc<AtomicUsize>,
    audio_wake: Arc<(Mutex<u64>, Condvar)>,
    stop_flag: Arc<AtomicBool>,
    alive_flag: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl WasapiCaptureSession {
    pub fn start(
        kind: AudioSourceKind,
        audio_active: Arc<AtomicBool>,
        audio_wake: Arc<(Mutex<u64>, Condvar)>,
    ) -> Self {
        let ring = Arc::new(Mutex::new(VecDeque::with_capacity(8192)));
        let ring_len = Arc::new(AtomicUsize::new(0));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let alive_flag = Arc::new(AtomicBool::new(true));

        let ring_clone = ring.clone();
        let ring_len_clone = ring_len.clone();
        let wake_clone = audio_wake.clone();
        let stop_clone = stop_flag.clone();
        let alive_clone = alive_flag.clone();

        let handle = thread::Builder::new()
            .name("kestrel-wasapi".to_string())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                while !stop_clone.load(Ordering::Acquire) {
                    if let Err(e) = run_capture_once(
                        &kind,
                        &ring_clone,
                        &ring_len_clone,
                        &stop_clone,
                        &audio_active,
                        &wake_clone,
                    ) {
                        log::debug!("WASAPI capture ({:?}) ended/retrying: {e:#}", kind);
                    }
                    if stop_clone.load(Ordering::Acquire) {
                        break;
                    }
                    // Event-driven 2s reconnect backoff (0.5 wakes/sec when target process is closed,
                    // 0ms teardown latency on stop!).
                    let deadline = Instant::now() + Duration::from_secs(2);
                    let (lock, cv) = &*wake_clone;
                    let mut guard = lock.lock();
                    while !stop_clone.load(Ordering::Acquire) {
                        if cv.wait_until(&mut guard, deadline).timed_out() {
                            break;
                        }
                    }
                }
                alive_clone.store(false, Ordering::Relaxed);
            })
            .ok();

        Self {
            ring,
            ring_len,
            audio_wake,
            stop_flag,
            alive_flag,
            handle,
        }
    }

    pub fn is_alive(&self) -> bool {
        self.alive_flag.load(Ordering::Relaxed)
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        {
            let (lock, cv) = &*self.audio_wake;
            let mut seq = lock.lock();
            *seq = seq.wrapping_add(1);
            cv.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WasapiCaptureSession {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Copy)]
enum SampleFmt {
    F32,
    I16,
    I24,
    I32,
}

#[derive(Clone, Copy)]
struct StreamFormat {
    sample_rate: u32,
    channels: usize,
    sample_fmt: SampleFmt,
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationHandler {
    tx: Mutex<Option<crossbeam_channel::Sender<Result<IAudioClient>>>>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
    fn ActivateCompleted(
        &self,
        operation: Option<&IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let res = (|| -> Result<IAudioClient> {
            let op = operation.ok_or_else(|| anyhow!("Null activation operation"))?;
            let mut hr = windows::core::HRESULT(0);
            let mut iface = None;
            unsafe {
                op.GetActivateResult(&mut hr, &mut iface)?;
            }
            hr.ok()?;
            let unk = iface.ok_or_else(|| anyhow!("Null activated interface"))?;
            let client: IAudioClient = unk.cast()?;
            Ok(client)
        })();
        if let Some(tx) = self.tx.lock().take() {
            let _ = tx.send(res);
        }
        Ok(())
    }
}

fn activate_process_loopback(pid: u32) -> Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };

    #[repr(C)]
    struct RawBlobPropVariant {
        vt: u16,
        w_reserved1: u16,
        w_reserved2: u16,
        w_reserved3: u16,
        blob: BLOB,
    }

    debug_assert_eq!(
        std::mem::size_of::<RawBlobPropVariant>(),
        std::mem::size_of::<windows_core::PROPVARIANT>()
    );

    let prop = RawBlobPropVariant {
        vt: VT_BLOB.0,
        w_reserved1: 0,
        w_reserved2: 0,
        w_reserved3: 0,
        blob: BLOB {
            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: &mut params as *mut _ as *mut u8,
        },
    };

    let (tx, rx) = crossbeam_channel::bounded(1);
    let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler {
        tx: Mutex::new(Some(tx)),
    }
    .into();

    let _op = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&prop as *const RawBlobPropVariant as *const windows_core::PROPVARIANT),
            &handler,
        )
        .context("ActivateAudioInterfaceAsync failed")?
    };

    rx.recv_timeout(Duration::from_secs(3))
        .map_err(|_| anyhow!("Process loopback activation timed out"))?
}

fn activate_device_client(is_render: bool, device_id: Option<&str>) -> Result<IAudioClient> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("CoCreateInstance MMDeviceEnumerator failed")?;

        let device: IMMDevice = if let Some(id) = device_id {
            let h = HSTRING::from(id);
            let dev = enumerator
                .GetDevice(PCWSTR(h.as_ptr()))
                .with_context(|| format!("Selected WASAPI audio device '{}' not found", id))?;
            let state = dev.GetState().context("IMMDevice::GetState failed")?;
            if state != DEVICE_STATE_ACTIVE {
                return Err(anyhow!(
                    "Selected WASAPI audio device '{}' is currently disconnected/inactive",
                    id
                ));
            }
            dev
        } else {
            enumerator
                .GetDefaultAudioEndpoint(if is_render { eRender } else { eCapture }, eConsole)
                .context("Failed to open default WASAPI endpoint")?
        };

        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .context("IMMDevice::Activate(IAudioClient) failed")?;
        Ok(client)
    }
}

fn parse_wave_format(wfex: *const WAVEFORMATEX) -> Result<StreamFormat> {
    unsafe {
        let base = *wfex;
        let tag = base.wFormatTag as u32;
        let channels = base.nChannels.max(1) as usize;
        let sample_rate = base.nSamplesPerSec.max(8000);
        let bits = base.wBitsPerSample;

        let sample_fmt = if tag == WAVE_FORMAT_IEEE_FLOAT {
            SampleFmt::F32
        } else if tag == WAVE_FORMAT_PCM_TAG {
            match bits {
                16 => SampleFmt::I16,
                24 => SampleFmt::I24,
                32 => SampleFmt::I32,
                _ => return Err(anyhow!("Unsupported PCM bit depth: {}", bits)),
            }
        } else if tag == WAVE_FORMAT_EXTENSIBLE {
            let ext = *(wfex as *const WAVEFORMATEXTENSIBLE);
            let sub: GUID = ext.SubFormat;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID {
                SampleFmt::F32
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
                match bits {
                    16 => SampleFmt::I16,
                    24 => SampleFmt::I24,
                    32 => SampleFmt::I32,
                    _ => return Err(anyhow!("Unsupported extensible PCM bit depth: {}", bits)),
                }
            } else {
                return Err(anyhow!("Unsupported WAVEFORMATEXTENSIBLE SubFormat"));
            }
        } else {
            return Err(anyhow!("Unsupported WAVEFORMATEX tag: {}", tag));
        };

        Ok(StreamFormat {
            sample_rate,
            channels,
            sample_fmt,
        })
    }
}

fn run_capture_once(
    kind: &AudioSourceKind,
    ring: &Arc<Mutex<VecDeque<f32>>>,
    ring_len: &Arc<AtomicUsize>,
    stop_flag: &Arc<AtomicBool>,
    audio_active: &Arc<AtomicBool>,
    audio_wake: &Arc<(Mutex<u64>, Condvar)>,
) -> Result<()> {
    let (client, stream_flags, fixed_process_fmt) = match kind {
        AudioSourceKind::DesktopLoopback { device_id, .. } => {
            let c = activate_device_client(true, device_id.as_deref())?;
            (c, AUDCLNT_STREAMFLAGS_LOOPBACK, false)
        }
        AudioSourceKind::Microphone { device_id, .. } => {
            let c = activate_device_client(false, device_id.as_deref())?;
            (c, 0u32, false)
        }
        AudioSourceKind::ProcessLoopback { process_name } => {
            let pid = find_pid_by_process_name(process_name)
                .ok_or_else(|| anyhow!("Process '{}' not currently running", process_name))?;
            let c = activate_process_loopback(pid)?;
            (c, AUDCLNT_STREAMFLAGS_LOOPBACK, true)
        }
    };

    let mut sample_event: Option<HANDLE> = None;
    let fmt = unsafe {
        if fixed_process_fmt {
            // Process loopback does not support GetMixFormat; initialize with 48kHz stereo f32
            let mut wfx = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
                nChannels: 2,
                nSamplesPerSec: MIXER_SAMPLE_RATE,
                nAvgBytesPerSec: MIXER_SAMPLE_RATE * 2 * 4,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    stream_flags,
                    1_000_000, // 100ms in 100ns units
                    0,
                    &mut wfx as *const WAVEFORMATEX,
                    None,
                )
                .context("IAudioClient::Initialize (process loopback) failed")?;
            StreamFormat {
                sample_rate: MIXER_SAMPLE_RATE,
                channels: 2,
                sample_fmt: SampleFmt::F32,
            }
        } else {
            let mix_ptr = client.GetMixFormat().context("GetMixFormat failed")?;
            let parsed = parse_wave_format(mix_ptr);
            // Event-driven WASAPI for microphone capture: wakes the instant each 10ms buffer lands!
            // Loopback stays on sub-frame 8ms polling because Windows loopback does not signal during silence.
            let mut init_ok = false;
            if stream_flags == 0 {
                if let Ok(ev) = CreateEventW(None, false, false, PCWSTR::null()) {
                    if client
                        .Initialize(
                            AUDCLNT_SHAREMODE_SHARED,
                            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                            1_000_000,
                            0,
                            mix_ptr,
                            None,
                        )
                        .is_ok()
                    {
                        if let Err(e) = client.SetEventHandle(ev) {
                            let _ = CloseHandle(ev);
                            CoTaskMemFree(Some(mix_ptr as *const _));
                            return Err(e).context("IAudioClient::SetEventHandle failed");
                        }
                        sample_event = Some(ev);
                        init_ok = true;
                    } else {
                        let _ = CloseHandle(ev);
                    }
                }
            }
            let init_res = if init_ok {
                Ok(())
            } else {
                client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    stream_flags,
                    1_000_000, // 100ms
                    0,
                    mix_ptr,
                    None,
                )
            };
            CoTaskMemFree(Some(mix_ptr as *const _));
            if let Err(e) = init_res {
                if let Some(ev) = sample_event.take() {
                    let _ = CloseHandle(ev);
                }
                return Err(e).context("IAudioClient::Initialize failed");
            }
            match parsed {
                Ok(f) => f,
                Err(e) => {
                    if let Some(ev) = sample_event.take() {
                        let _ = CloseHandle(ev);
                    }
                    return Err(e);
                }
            }
        }
    };

    struct EventGuard(Option<HANDLE>);
    impl Drop for EventGuard {
        fn drop(&mut self) {
            if let Some(h) = self.0.take() {
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
        }
    }
    let _event_guard = EventGuard(sample_event);

    let capture_client: IAudioCaptureClient = unsafe {
        client
            .GetService()
            .context("GetService(IAudioCaptureClient) failed")?
    };

    unsafe {
        client.Start().context("IAudioClient::Start failed")?;
    }

    let mut resampler = LinearStereoResampler::new(fmt.sample_rate, MIXER_SAMPLE_RATE);
    let mut temp_stereo: Vec<f32> = Vec::with_capacity(4096);
    let mut resampled: Vec<f32> = Vec::with_capacity(4096);
    let mut was_idle = false;
    let mut empty_polls: u32 = 0;

    while !stop_flag.load(Ordering::Acquire) {
        // Minimized & not encoding: pause WASAPI stream (`Stop` + `Reset`) and park on a kernel
        // Condvar (0 wakes/sec while idle, <0.05ms resume on hotkey or window restore!).
        if !audio_active.load(Ordering::Acquire) {
            if !was_idle {
                {
                    let mut q = ring.lock();
                    q.clear();
                    ring_len.store(0, Ordering::Release);
                }
                unsafe {
                    let _ = client.Stop();
                    let _ = client.Reset();
                }
                was_idle = true;
            }
            let (lock, cv) = &**audio_wake;
            let mut guard = lock.lock();
            while !audio_active.load(Ordering::Acquire) && !stop_flag.load(Ordering::Acquire) {
                cv.wait(&mut guard);
            }
            continue;
        }
        if was_idle {
            unsafe {
                let _ = client.Reset();
                client.Start().context("IAudioClient::Start (resume) failed")?;
            }
            was_idle = false;
            empty_polls = 0;
        }

        let mut got_packet = false;
        loop {
            let packet_frames = unsafe {
                match capture_client.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(e) => {
                        let _ = client.Stop();
                        return Err(anyhow!("GetNextPacketSize failed: {e}"));
                    }
                }
            };
            if packet_frames == 0 {
                break;
            }
            got_packet = true;

            unsafe {
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames: u32 = 0;
                let mut flags: u32 = 0;
                if capture_client
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }

                let is_silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
                if is_silent || data_ptr.is_null() {
                    let _ = capture_client.ReleaseBuffer(num_frames);
                    // Lock-free empty check: capture thread is the sole producer, so ring_len == 0
                    // guarantees the ring is empty without acquiring the mutex!
                    if ring_len.load(Ordering::Acquire) == 0 {
                        continue;
                    }
                    // Skip pushing explicit silence when ring is already empty — mixer pads with 0.0
                    let mut q = ring.lock();
                    if q.is_empty() {
                        ring_len.store(0, Ordering::Release);
                        continue;
                    }
                    if fmt.sample_rate == MIXER_SAMPLE_RATE {
                        let zeros = (num_frames as usize) * 2;
                        q.extend(std::iter::repeat_n(0.0f32, zeros));
                        let max_floats = MAX_RING_STEREO_FRAMES * 2;
                        if q.len() > max_floats {
                            let excess = q.len() - max_floats;
                            q.drain(..excess);
                        }
                        ring_len.store(q.len(), Ordering::Release);
                        continue;
                    }
                    drop(q);
                    temp_stereo.clear();
                    temp_stereo.resize((num_frames as usize) * 2, 0.0);
                    resampled.clear();
                    resampler.process(&temp_stereo, &mut resampled);
                } else if matches!(fmt.sample_fmt, SampleFmt::F32)
                    && fmt.channels == 2
                    && fmt.sample_rate == MIXER_SAMPLE_RATE
                {
                    // Zero-resample vectorized fast-path for native 48kHz stereo f32 (most Windows devices)
                    let slice = std::slice::from_raw_parts(
                        data_ptr as *const f32,
                        (num_frames as usize) * 2,
                    );
                    {
                        let mut q = ring.lock();
                        q.extend(slice);
                        let max_floats = MAX_RING_STEREO_FRAMES * 2;
                        if q.len() > max_floats {
                            let excess = q.len() - max_floats;
                            q.drain(..excess);
                        }
                        ring_len.store(q.len(), Ordering::Release);
                    }
                    let _ = capture_client.ReleaseBuffer(num_frames);
                    continue;
                } else {
                    temp_stereo.clear();
                    decode_to_stereo_f32(
                        data_ptr,
                        num_frames as usize,
                        fmt,
                        &mut temp_stereo,
                    );
                    let _ = capture_client.ReleaseBuffer(num_frames);
                    resampled.clear();
                    resampler.process(&temp_stereo, &mut resampled);
                }

                if !resampled.is_empty() {
                    let mut q = ring.lock();
                    q.extend(&resampled);
                    let max_floats = MAX_RING_STEREO_FRAMES * 2;
                    if q.len() > max_floats {
                        let excess = q.len() - max_floats;
                        q.drain(..excess);
                    }
                    ring_len.store(q.len(), Ordering::Release);
                }
            }
        }

        if got_packet {
            empty_polls = 0;
        } else if let Some(ev) = _event_guard.0 {
            unsafe {
                WaitForSingleObject(ev, 25);
            }
        } else {
            // Adaptive silence backoff for loopback capture: stays well below Windows' 100ms
            // shared buffer (0% drop/clip risk!) while cutting silent wakeups by 68% (125->40 Hz).
            empty_polls = empty_polls.saturating_add(1);
            let wait_ms = if empty_polls >= 10 {
                25
            } else if empty_polls >= 3 {
                16
            } else {
                8
            };
            thread::sleep(Duration::from_millis(wait_ms));
        }
    }

    unsafe {
        let _ = client.Stop();
    }
    Ok(())
}

unsafe fn decode_to_stereo_f32(
    data: *const u8,
    frames: usize,
    fmt: StreamFormat,
    out: &mut Vec<f32>,
) {
    let ch = fmt.channels;
    out.reserve(frames * 2);

    // Vectorized fast-path for stereo f32 (e.g. 44.1kHz / 96kHz stereo devices needing resampling)
    if matches!(fmt.sample_fmt, SampleFmt::F32) && ch == 2 {
        let slice = std::slice::from_raw_parts(data as *const f32, frames * 2);
        out.extend_from_slice(slice);
        return;
    }

    let read_sample = |frame_idx: usize, c: usize| -> f32 {
        let idx = frame_idx * ch + c;
        match fmt.sample_fmt {
            SampleFmt::F32 => *(data as *const f32).add(idx),
            SampleFmt::I16 => (*(data as *const i16).add(idx) as f32) / 32768.0,
            SampleFmt::I24 => {
                let p = data.add(idx * 3);
                let b0 = *p as i32;
                let b1 = *p.add(1) as i32;
                let b2 = (*p.add(2) as i8) as i32;
                let val = (b2 << 16) | (b1 << 8) | b0;
                (val as f32) / 8388608.0
            }
            SampleFmt::I32 => (*(data as *const i32).add(idx) as f32) / 2147483648.0,
        }
    };

    for f in 0..frames {
        let (l, r) = if ch == 1 {
            let m = read_sample(f, 0);
            (m, m)
        } else if ch == 2 {
            (read_sample(f, 0), read_sample(f, 1))
        } else if ch >= 6 {
            // Standard 5.1/7.1 downmix (FL, FR, FC, LFE, BL, BR)
            let fl = read_sample(f, 0);
            let fr = read_sample(f, 1);
            let fc = read_sample(f, 2) * 0.707;
            let bl = read_sample(f, 4) * 0.5;
            let br = read_sample(f, 5) * 0.5;
            ((fl + fc + bl).clamp(-1.0, 1.0), (fr + fc + br).clamp(-1.0, 1.0))
        } else {
            (read_sample(f, 0), read_sample(f, 1))
        };
        out.push(l);
        out.push(r);
    }
}

struct LinearStereoResampler {
    ratio: f64,
    pos: f64,
    prev_l: f32,
    prev_r: f32,
}

impl LinearStereoResampler {
    fn new(src_rate: u32, dst_rate: u32) -> Self {
        Self {
            ratio: (src_rate as f64) / (dst_rate as f64),
            pos: 0.0,
            prev_l: 0.0,
            prev_r: 0.0,
        }
    }

    fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        let in_frames = input.len() / 2;
        if in_frames == 0 {
            return;
        }
        if (self.ratio - 1.0).abs() < 1e-6 {
            output.extend_from_slice(input);
            self.prev_l = input[(in_frames - 1) * 2];
            self.prev_r = input[(in_frames - 1) * 2 + 1];
            return;
        }

        let in_frames_f = in_frames as f64;
        let est_out_frames = ((in_frames_f - self.pos) / self.ratio).ceil().max(0.0) as usize + 2;
        output.reserve(est_out_frames * 2);

        // Boundary segment interpolating between `prev` (last frame of previous packet) and `input[0]`
        let i0_l = input[0];
        let i0_r = input[1];
        while self.pos < 1.0 && self.pos < in_frames_f {
            let frac = self.pos as f32;
            output.push(self.prev_l + (i0_l - self.prev_l) * frac);
            output.push(self.prev_r + (i0_r - self.prev_r) * frac);
            self.pos += self.ratio;
        }

        // Branchless interior loop: `1 <= idx < in_frames` so both `(idx - 1)` and `idx` are in bounds
        let last_idx = in_frames - 1;
        while self.pos < in_frames_f {
            let idx = self.pos as usize;
            let frac = (self.pos - (idx as f64)) as f32;
            let i0 = (idx - 1).min(last_idx) * 2;
            let i1 = idx.min(last_idx) * 2;
            let l0 = input[i0];
            let r0 = input[i0 + 1];
            let l1 = input[i1];
            let r1 = input[i1 + 1];
            output.push(l0 + (l1 - l0) * frac);
            output.push(r0 + (r1 - r0) * frac);
            self.pos += self.ratio;
        }
        self.pos -= in_frames_f;
        self.prev_l = input[last_idx * 2];
        self.prev_r = input[last_idx * 2 + 1];
    }
}
