pub mod fmp4_buffer;
pub mod nvenc_d3d11;
pub mod pipes;

use crate::config::{
    AppConfig, AudioCodecKind, ContainerFormat, MultipassMode, NvencTune, RateControlMode,
    SourceKind, VideoEncoderKind, NUM_AUDIO_TRACKS,
};
use crate::state::SharedRuntime;
use anyhow::{anyhow, Context, Result};
use fmp4_buffer::{run_fmp4_reader, Fmp4StreamHub};
use nvenc_d3d11::{NvencD3D11Session, ZeroCopyEncExport};
use parking_lot::{Mutex, RwLock};
use pipes::NamedPipeWriter;
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
static PIPE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Resolves the FFmpeg executable: prefers a bundled `ffmpeg.exe` sitting next to `StudioLite.exe`
/// (zero external PATH setup needed for installer users), falling back to `ffmpeg` on system PATH.
pub fn ffmpeg_executable() -> std::path::PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let bundled = dir.join("ffmpeg.exe");
            if bundled.is_file() {
                return bundled;
            }
        }
    }
    std::path::PathBuf::from("ffmpeg")
}

struct RunningPipeline {
    child: Child,
    nvenc_session: Option<NvencD3D11Session>,
    zero_copy_export: Option<Arc<ZeroCopyEncExport>>,
    video_pipe: Option<NamedPipeWriter>,
    audio_pipes: Vec<(usize, NamedPipeWriter)>,
    hub: Arc<Mutex<Fmp4StreamHub>>,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    track_titles: Vec<String>,
    container: ContainerFormat,
    output_dir: String,
    recording_active: bool,
    replay_active: bool,
}

impl RunningPipeline {
    fn shutdown(mut self) {
        // Flush NVENC EOS and close video pipe first so FFmpeg cleanly flushes final GOP & exits
        if let Some(nv) = self.nvenc_session.take() {
            nv.shutdown();
        }
        if let Some(vp) = self.video_pipe.take() {
            vp.close();
        }
        for (_, p) in self.audio_pipes {
            p.close();
        }
        if let Some(h) = self.reader_thread.take() {
            let _ = h.join();
        }
        let _ = self.child.wait();
        if let Some(h) = self.stderr_thread.take() {
            let _ = h.join();
        }
    }
}

pub struct EncoderController {
    config: Arc<RwLock<AppConfig>>,
    runtime: Arc<SharedRuntime>,
    active_flag: AtomicBool,
    pipeline: Mutex<Option<RunningPipeline>>,
}

impl EncoderController {
    pub fn new(config: Arc<RwLock<AppConfig>>, runtime: Arc<SharedRuntime>) -> Arc<Self> {
        Arc::new(Self {
            config,
            runtime,
            active_flag: AtomicBool::new(false),
            pipeline: Mutex::new(None),
        })
    }

    /// Lock-free check for hot compositor & UI loops.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.active_flag.load(Ordering::Relaxed)
    }

    /// Returns the video pipe's buffer recycling pool when using the fallback raw NV12 pipe path.
    pub fn video_buffer_pool(&self) -> Option<pipes::ByteBufferPool> {
        self.pipeline
            .lock()
            .as_ref()
            .and_then(|p| p.video_pipe.as_ref().map(|vp| vp.pool()))
    }

    /// Returns a bitmask of the audio track indices currently piped to FFmpeg (guaranteed exact match).
    pub fn active_audio_track_mask(&self) -> u8 {
        self.pipeline
            .lock()
            .as_ref()
            .map(|p| {
                p.audio_pipes
                    .iter()
                    .fold(0u8, |m, (idx, _)| if *idx < NUM_AUDIO_TRACKS { m | (1u8 << idx) } else { m })
            })
            .unwrap_or(0)
    }

    /// Returns the zero-copy D3D11 NVENC export handles if native GPU-only AV1 encoding is active.
    pub fn zero_copy_export(&self) -> Option<Arc<ZeroCopyEncExport>> {
        self.pipeline
            .lock()
            .as_ref()
            .and_then(|p| p.zero_copy_export.clone())
    }

    pub fn note_dropped_frame(&self) {
        self.runtime.stats.write().dropped_frames += 1;
    }

    pub fn is_recording(&self) -> bool {
        self.pipeline
            .lock()
            .as_ref()
            .map(|p| p.recording_active)
            .unwrap_or(false)
    }

    pub fn is_replay_running(&self) -> bool {
        self.pipeline
            .lock()
            .as_ref()
            .map(|p| p.replay_active)
            .unwrap_or(false)
    }

    pub fn start_recording(&self) -> Result<()> {
        let cfg = self.config.read().clone();
        let mut guard = self.pipeline.lock();

        if let Some(ref mut pipe) = *guard {
            if pipe.recording_active {
                return Ok(());
            }
            let path = pipe.hub.lock().start_recording_sink(
                &cfg.output_dir,
                cfg.encoder.container,
                pipe.track_titles.clone(),
            )?;
            pipe.recording_active = true;
            drop(guard);
            {
                let mut stats = self.runtime.stats.write();
                stats.is_recording = true;
                stats.recording_started_at = Some(Instant::now());
                stats.recording_bytes_written = 0;
                stats.last_status_message = format!(
                    "Recording AV1 ({}) -> {}",
                    cfg.encoder.encoder.label(),
                    path.file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default()
                );
                stats.last_status_is_error = false;
            }
            self.runtime.notify_ui_dirty();
            return Ok(());
        }

        // Start a brand-new FFmpeg AV1 pipeline for recording
        let pipe = self.spawn_pipeline(&cfg, true, false)?;
        let path = pipe.hub.lock().start_recording_sink(
            &cfg.output_dir,
            cfg.encoder.container,
            pipe.track_titles.clone(),
        )?;
        *guard = Some(pipe);
        self.active_flag.store(true, Ordering::Release);
        drop(guard);
        self.runtime.wake_engine();

        {
            let mut stats = self.runtime.stats.write();
            stats.is_recording = true;
            stats.recording_started_at = Some(Instant::now());
            stats.recording_bytes_written = 0;
            stats.dropped_frames = 0;
            stats.last_status_message = format!(
                "Recording AV1 -> {}",
                path.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default()
            );
            stats.last_status_is_error = false;
        }
        self.runtime.notify_ui_dirty();
        Ok(())
    }

    pub fn stop_recording(&self) {
        let pipeline_to_shutdown = {
            let mut guard = self.pipeline.lock();
            let Some(ref mut pipe) = *guard else {
                return;
            };
            if !pipe.recording_active {
                return;
            }
            pipe.recording_active = false;

            let mut stats = self.runtime.stats.write();
            stats.is_recording = false;
            stats.recording_started_at = None;
            stats.last_status_message = "Finalizing AV1 recording...".to_string();
            stats.last_status_is_error = false;

            if pipe.replay_active {
                // Keep live NVENC session running for Replay Buffer; finalize recording at next GOP boundary
                pipe.hub.lock().request_stop_recording();
                None
            } else {
                // Tear down the whole FFmpeg pipeline so final partial GOP flushes immediately
                self.active_flag.store(false, Ordering::Release);
                guard.take()
            }
        };

        if let Some(p) = pipeline_to_shutdown {
            thread::Builder::new()
                .name("kestrel-stop-rec".to_string())
                .spawn(move || p.shutdown())
                .ok();
        }
        self.runtime.notify_ui_dirty();
    }

    pub fn toggle_recording(&self) {
        if self.is_recording() {
            self.stop_recording();
        } else if let Err(e) = self.start_recording() {
            log::error!("Start recording failed: {e:#}");
            self.runtime
                .set_status(format!("Start recording failed: {e}"), true);
        }
    }

    pub fn start_replay_buffer(&self) -> Result<()> {
        let cfg = self.config.read().clone();
        let mut guard = self.pipeline.lock();

        if let Some(ref mut pipe) = *guard {
            if pipe.replay_active {
                return Ok(());
            }
            pipe.hub.lock().update_replay_limits(
                true,
                cfg.replay.duration_secs,
                cfg.replay.max_memory_mb,
            );
            pipe.replay_active = true;
            drop(guard);
            {
                let mut stats = self.runtime.stats.write();
                stats.is_replay_running = true;
                stats.last_status_message = format!(
                    "Replay Buffer active ({}s in RAM, {} to save)",
                    cfg.replay.duration_secs, cfg.hotkeys.save_replay.label
                );
                stats.last_status_is_error = false;
            }
            self.runtime.notify_ui_dirty();
            return Ok(());
        }

        let pipe = self.spawn_pipeline(&cfg, false, true)?;
        *guard = Some(pipe);
        self.active_flag.store(true, Ordering::Release);
        drop(guard);
        self.runtime.wake_engine();

        {
            let mut stats = self.runtime.stats.write();
            stats.is_replay_running = true;
            stats.replay_buffered_secs = 0.0;
            stats.replay_buffered_bytes = 0;
            stats.dropped_frames = 0;
            stats.last_status_message = format!(
                "Replay Buffer active ({}s in RAM, {} to save)",
                cfg.replay.duration_secs, cfg.hotkeys.save_replay.label
            );
            stats.last_status_is_error = false;
        }
        self.runtime.notify_ui_dirty();
        Ok(())
    }

    pub fn stop_replay_buffer(&self) {
        let pipeline_to_shutdown = {
            let mut guard = self.pipeline.lock();
            let Some(ref mut pipe) = *guard else {
                return;
            };
            if !pipe.replay_active {
                return;
            }
            pipe.replay_active = false;
            let flushed_save = pipe.hub.lock().update_replay_limits(false, 0, 0);
            if let Some(snap) = flushed_save {
                snap.spawn_save(self.runtime.clone());
            }

            let mut stats = self.runtime.stats.write();
            stats.is_replay_running = false;
            stats.replay_buffered_secs = 0.0;
            stats.replay_buffered_bytes = 0;
            stats.last_status_message = "Replay Buffer stopped".to_string();
            stats.last_status_is_error = false;

            if pipe.recording_active {
                None
            } else {
                self.active_flag.store(false, Ordering::Release);
                guard.take()
            }
        };

        if let Some(p) = pipeline_to_shutdown {
            thread::Builder::new()
                .name("kestrel-stop-replay".to_string())
                .spawn(move || p.shutdown())
                .ok();
        }
        self.runtime.notify_ui_dirty();
    }

    pub fn toggle_replay_buffer(&self) {
        if self.is_replay_running() {
            self.stop_replay_buffer();
        } else if let Err(e) = self.start_replay_buffer() {
            log::error!("Start replay buffer failed: {e:#}");
            self.runtime
                .set_status(format!("Start Replay Buffer failed: {e}"), true);
        }
    }

    pub fn save_replay(&self) {
        let guard = self.pipeline.lock();
        let Some(ref pipe) = *guard else {
            self.runtime
                .set_status("Replay Buffer is not running", true);
            return;
        };
        if !pipe.replay_active {
            self.runtime
                .set_status("Replay Buffer is not running", true);
            return;
        }

        let sound_cue = self.config.read().replay.sound_cue_on_save;
        let res = pipe.hub.lock().request_replay_save(
            pipe.output_dir.clone(),
            pipe.container,
            pipe.track_titles.clone(),
            sound_cue,
        );
        match res {
            Ok(()) => {
                self.runtime.set_status("Saving replay...", false);
            }
            Err(e) => {
                self.runtime.set_status(format!("{e}"), true);
            }
        }
    }

    /// Push matching 48 kHz stereo PCM audio slices when video is encoded directly via zero-copy NVENC.
    pub fn push_audio_only(&self, audio_tracks: &[Vec<f32>; NUM_AUDIO_TRACKS]) {
        let mut guard = self.pipeline.lock();
        let Some(ref pipe) = *guard else {
            return;
        };

        let broken = pipe
            .zero_copy_export
            .as_ref()
            .map(|zc| zc.broken.load(Ordering::Relaxed))
            .unwrap_or(false);
        if broken {
            self.active_flag.store(false, Ordering::Release);
            let dead = guard.take();
            drop(guard);
            if let Some(p) = dead {
                {
                    let mut stats = self.runtime.stats.write();
                    stats.is_recording = false;
                    stats.is_replay_running = false;
                    stats.recording_started_at = None;
                }
                self.runtime.notify_ui_dirty();
                thread::spawn(move || p.shutdown());
            }
            return;
        }

        for (track_idx, a_pipe) in &pipe.audio_pipes {
            let samples = &audio_tracks[*track_idx];
            let raw_bytes = bytemuck::cast_slice::<f32, u8>(samples);
            let mut buf = a_pipe.acquire_buffer(raw_bytes.len());
            buf.extend_from_slice(raw_bytes);
            let _ = a_pipe.try_send(buf);
        }
    }

    /// Push one NV12 video frame and matching 48 kHz stereo PCM audio slices to the active FFmpeg encoder.
    /// Reuses audio pipe buffers from each pipe's pool for zero per-frame allocations.
    pub fn push_av_frame(&self, nv12: Vec<u8>, audio_tracks: &[Vec<f32>; NUM_AUDIO_TRACKS]) {
        let mut guard = self.pipeline.lock();
        let Some(ref pipe) = *guard else {
            return;
        };

        let video_broken = pipe
            .video_pipe
            .as_ref()
            .map(|vp| vp.is_broken())
            .unwrap_or(true);
        if video_broken {
            self.active_flag.store(false, Ordering::Release);
            let dead = guard.take();
            drop(guard);
            if let Some(p) = dead {
                {
                    let mut stats = self.runtime.stats.write();
                    stats.is_recording = false;
                    stats.is_replay_running = false;
                    stats.recording_started_at = None;
                }
                self.runtime.notify_ui_dirty();
                thread::spawn(move || p.shutdown());
            }
            return;
        }

        if let Some(ref vp) = pipe.video_pipe {
            let video_ok = vp.try_send(nv12);
            if !video_ok {
                self.runtime.stats.write().dropped_frames += 1;
            }
        }

        // Always keep audio pipes fed using recycled byte buffers (zero malloc per frame!)
        for (track_idx, a_pipe) in &pipe.audio_pipes {
            let samples = &audio_tracks[*track_idx];
            let raw_bytes = bytemuck::cast_slice::<f32, u8>(samples);
            let mut buf = a_pipe.acquire_buffer(raw_bytes.len());
            buf.extend_from_slice(raw_bytes);
            let _ = a_pipe.try_send(buf);
        }
    }

    pub fn shutdown(&self) {
        self.active_flag.store(false, Ordering::Release);
        let pipe = self.pipeline.lock().take();
        if let Some(p) = pipe {
            p.shutdown();
        }
    }

    fn spawn_pipeline(
        &self,
        cfg: &AppConfig,
        recording_active: bool,
        replay_active: bool,
    ) -> Result<RunningPipeline> {
        let pid = std::process::id();
        let id = PIPE_COUNTER.fetch_add(1, Ordering::Relaxed);

        let w = (cfg.video.canvas_width.max(64) / 4) * 4;
        let h = (cfg.video.canvas_height.max(64) / 2) * 2;
        let fps = cfg.video.fps.clamp(15, 240);
        let gop_secs = cfg.replay.gop_secs.clamp(1, 5);
        let gop_frames = fps * gop_secs;

        let active_tracks = cfg.active_audio_tracks();
        let track_titles: Vec<String> = active_tracks
            .iter()
            .map(|&t| cfg.audio_track_names[t].clone())
            .collect();

        // Create audio pipes BEFORE launching FFmpeg (64 KB kernel buffer = ~170ms stereo f32 headroom;
        // 3-buffer pool handles steady-state 4-tick audio batches with zero heap bloat)
        let mut audio_pipes = Vec::with_capacity(active_tracks.len());
        for &t_idx in &active_tracks {
            let a_name = format!("kestrel_a{}_{}_{}", t_idx + 1, pid, id);
            let p = NamedPipeWriter::create(&a_name, 64 * 1024, 16, 3)
                .with_context(|| format!("Failed to create audio track {} pipe", t_idx + 1))?;
            audio_pipes.push((t_idx, p));
        }

        // Prefer 100% zero-copy direct D3D11 NVENC AV1 (0 MB/s raw CPU readback, FFmpeg runs as -c:v copy muxer!).
        // Automatically falls back to FFmpeg rawvideo NV12 pipe for SVT-AV1 or non-NVIDIA GPUs.
        let mut nvenc_session: Option<NvencD3D11Session> = None;
        let mut zero_copy_export: Option<Arc<ZeroCopyEncExport>> = None;
        let mut fallback_video_pipe: Option<NamedPipeWriter> = None;
        let args: Vec<String>;

        let use_direct_nvenc_av1 = cfg.encoder.encoder == VideoEncoderKind::NvencAv1
            && !(cfg.encoder.rescale_enabled
                && (cfg.encoder.rescale_width != w || cfg.encoder.rescale_height != h))
            && cfg.encoder.custom_encoder_args.trim().is_empty();

        if use_direct_nvenc_av1 {
            let v_name = format!("kestrel_ivf_{}_{}", pid, id);
            let ivf_pipe = NamedPipeWriter::create(&v_name, 256 * 1024, 16, 3)
                .context("Failed to create AV1 IVF video named pipe")?;
            let ivf_path = ivf_pipe.pipe_path.clone();

            let defer_slots = scene_is_direct_wgc_candidate(cfg, w, h);
            match NvencD3D11Session::start(
                cfg,
                w,
                h,
                fps,
                gop_frames,
                replay_active,
                defer_slots,
                ivf_pipe,
            ) {
                Ok((sess, export)) => {
                    nvenc_session = Some(sess);
                    zero_copy_export = Some(export);
                    args = build_ffmpeg_copy_mux_args(cfg, &ivf_path, &audio_pipes);
                }
                Err(e) => {
                    log::warn!(
                        "Direct zero-copy D3D11 NVENC unavailable ({e:#}); falling back to FFmpeg rawvideo pipe"
                    );
                    let fb_name = format!("kestrel_v_{}_{}", pid, id);
                    // 24-frame queue absorbs ~400ms FFmpeg HW encoder cold-start at 4K60 with 0 drops;
                    // max_pooled_buffers=4 frees startup burst buffers back to OS once steady-state drains.
                    let vp = NamedPipeWriter::create(&fb_name, 16 * 1024 * 1024, 24, 4)
                        .context("Failed to create fallback video named pipe")?;
                    args = build_ffmpeg_args(
                        cfg,
                        w,
                        h,
                        fps,
                        gop_frames,
                        replay_active,
                        &vp.pipe_path,
                        &audio_pipes,
                    );
                    fallback_video_pipe = Some(vp);
                }
            }
        } else {
            let v_name = format!("kestrel_v_{}_{}", pid, id);
            // 24-frame queue absorbs ~400ms FFmpeg HW encoder cold-start at 4K60 with 0 drops;
            // max_pooled_buffers=4 frees startup burst buffers back to OS once steady-state drains.
            let vp = NamedPipeWriter::create(&v_name, 16 * 1024 * 1024, 24, 4)
                .context("Failed to create video named pipe")?;
            args = build_ffmpeg_args(
                cfg,
                w,
                h,
                fps,
                gop_frames,
                replay_active,
                &vp.pipe_path,
                &audio_pipes,
            );
            fallback_video_pipe = Some(vp);
        }

        log::info!(
            "Launching FFmpeg {} pipeline: ffmpeg {}",
            cfg.encoder.encoder.short_label(),
            args.join(" ")
        );

        let mut child = Command::new(ffmpeg_executable())
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .context("Failed to spawn 'ffmpeg'. Reinstall StudioLite or ensure FFmpeg is on PATH.")?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("Failed to capture FFmpeg stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow!("Failed to capture FFmpeg stderr"))?;

        let hub = Arc::new(Mutex::new(Fmp4StreamHub::new(
            replay_active,
            cfg.replay.duration_secs,
            cfg.replay.max_memory_mb,
        )));

        let hub_reader = hub.clone();
        let rt_reader = self.runtime.clone();
        let reader_thread = thread::Builder::new()
            .name("kestrel-fmp4-reader".to_string())
            .spawn(move || {
                run_fmp4_reader(stdout, hub_reader, 0.2, rt_reader);
            })?;

        let rt_err = self.runtime.clone();
        let stderr_thread = thread::Builder::new()
            .name("kestrel-ffmpeg-log".to_string())
            .spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        log::warn!("[ffmpeg] {}", trimmed);
                        if trimmed.contains("Error")
                            || trimmed.contains("Cannot")
                            || trimmed.contains("failed")
                        {
                            rt_err.set_status(format!("FFmpeg: {}", trimmed), true);
                        }
                    }
                }
            })?;

        Ok(RunningPipeline {
            child,
            nvenc_session,
            zero_copy_export,
            video_pipe: fallback_video_pipe,
            audio_pipes,
            hub,
            reader_thread: Some(reader_thread),
            stderr_thread: Some(stderr_thread),
            track_titles,
            container: cfg.encoder.container,
            output_dir: cfg.output_dir.clone(),
            recording_active,
            replay_active,
        })
    }
}

/// Ultra-lightweight FFmpeg muxer arguments when video is already encoded in VRAM via zero-copy D3D11 NVENC.
/// Copies compressed AV1 IVF packets (`-c:v copy`, ~2 MB/s) and encodes only multi-track audio (~0.2% CPU, ~25 MB RAM).
fn build_ffmpeg_copy_mux_args(
    cfg: &AppConfig,
    ivf_pipe_path: &str,
    audio_pipes: &[(usize, NamedPipeWriter)],
) -> Vec<String> {
    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "warning".to_string(),
        "-y".to_string(),
        "-filter_threads".to_string(),
        "1".to_string(),
        "-filter_complex_threads".to_string(),
        "1".to_string(),
        "-threads".to_string(),
        "1".to_string(),
        "-probesize".to_string(),
        "1048576".to_string(),
        "-analyzeduration".to_string(),
        "0".to_string(),
        "-thread_queue_size".to_string(),
        "32".to_string(),
        "-f".to_string(),
        "ivf".to_string(),
        "-i".to_string(),
        ivf_pipe_path.to_string(),
    ];

    for (_, pipe) in audio_pipes {
        args.extend([
            "-probesize".to_string(),
            "32".to_string(),
            "-analyzeduration".to_string(),
            "0".to_string(),
            "-thread_queue_size".to_string(),
            "32".to_string(),
            "-f".to_string(),
            "f32le".to_string(),
            "-ar".to_string(),
            "48000".to_string(),
            "-ac".to_string(),
            "2".to_string(),
            "-ch_layout".to_string(),
            "stereo".to_string(),
            "-i".to_string(),
            pipe.pipe_path.clone(),
        ]);
    }

    args.extend(["-map".to_string(), "0:v".to_string()]);
    for i in 0..audio_pipes.len() {
        args.extend(["-map".to_string(), format!("{}:a", i + 1)]);
    }

    // Pure bitstream copy — zero video decode/encode in FFmpeg!
    args.extend(["-c:v".to_string(), "copy".to_string()]);

    let enc = &cfg.encoder;
    let abr = format!("{}k", enc.audio_bitrate_kbps.clamp(64, 512));
    match enc.audio_codec {
        AudioCodecKind::Aac => {
            args.extend([
                "-c:a".to_string(),
                "aac".to_string(),
                "-aac_coder".to_string(),
                "fast".to_string(),
                "-threads:a".to_string(),
                "1".to_string(),
                "-b:a".to_string(),
                abr,
            ]);
        }
        AudioCodecKind::Opus => {
            args.extend([
                "-c:a".to_string(),
                "libopus".to_string(),
                "-threads:a".to_string(),
                "1".to_string(),
                "-b:a".to_string(),
                abr,
            ]);
        }
    }

    args.extend([
        "-threads".to_string(),
        "1".to_string(),
        "-avoid_negative_ts".to_string(),
        "disabled".to_string(),
    ]);
    for tok in cfg.encoder.custom_muxer_args.split_whitespace() {
        args.push(tok.to_string());
    }
    args.extend([
        "-f".to_string(),
        "mp4".to_string(),
        // Emit sub-GOP fragments every 200ms (while keeping full GOP keyframes) so Save Replay
        // never cuts off the last ~2s of a clip and mid-session recording stops finish promptly.
        "-frag_duration".to_string(),
        "200000".to_string(),
        // `+skip_trailer` prevents FFmpeg from accumulating an unbounded per-fragment `mfra/tfra`
        // seek table in RAM during multi-hour Replay Buffer sessions (constant O(1) FFmpeg RAM!).
        "-movflags".to_string(),
        "frag_keyframe+delay_moov+default_base_moof+skip_trailer".to_string(),
        "pipe:1".to_string(),
    ]);

    args
}

#[allow(clippy::too_many_arguments)]
fn build_ffmpeg_args(
    cfg: &AppConfig,
    w: u32,
    h: u32,
    fps: u32,
    gop_frames: u32,
    replay_active: bool,
    video_pipe_path: &str,
    audio_pipes: &[(usize, NamedPipeWriter)],
) -> Vec<String> {
    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "warning".to_string(),
        "-y".to_string(),
        // Video raw NV12 input (zero probing needed — exact format known)
        "-probesize".to_string(),
        "32".to_string(),
        "-analyzeduration".to_string(),
        "0".to_string(),
        "-thread_queue_size".to_string(),
        "32".to_string(),
        "-f".to_string(),
        "rawvideo".to_string(),
        "-pix_fmt".to_string(),
        "nv12".to_string(),
        "-s".to_string(),
        format!("{}x{}", w, h),
        "-r".to_string(),
        fps.to_string(),
        "-i".to_string(),
        video_pipe_path.to_string(),
    ];

    // Multi-track stereo 48kHz f32le PCM inputs
    for (_, pipe) in audio_pipes {
        args.extend([
            "-probesize".to_string(),
            "32".to_string(),
            "-analyzeduration".to_string(),
            "0".to_string(),
            "-thread_queue_size".to_string(),
            "32".to_string(),
            "-f".to_string(),
            "f32le".to_string(),
            "-ar".to_string(),
            "48000".to_string(),
            "-ac".to_string(),
            "2".to_string(),
            "-ch_layout".to_string(),
            "stereo".to_string(),
            "-i".to_string(),
            pipe.pipe_path.clone(),
        ]);
    }

    // Stream mapping
    args.extend(["-map".to_string(), "0:v".to_string()]);
    for i in 0..audio_pipes.len() {
        args.extend(["-map".to_string(), format!("{}:a", i + 1)]);
    }

    // Optional output rescaling (OBS-style Rescale Output)
    let enc = &cfg.encoder;
    let (mut out_w, mut out_h) = (w, h);
    if enc.rescale_enabled {
        let rw = (enc.rescale_width.clamp(320, 7680) / 4) * 4;
        let rh = (enc.rescale_height.clamp(240, 4320) / 2) * 2;
        if rw != w || rh != h {
            out_w = rw;
            out_h = rh;
            args.extend([
                "-vf".to_string(),
                format!("scale={}:{}:flags=lanczos", rw, rh),
            ]);
        }
    }

    // Multi-vendor hardware & software video encoders (NVIDIA NVENC, AMD AMF, Intel QSV, CPU)
    let br = format!("{}k", enc.bitrate_kbps.max(500));
    let vbr_cap = format!(
        "{}k",
        cfg.effective_vbr_max_bitrate_kbps(out_w, out_h, fps, replay_active)
    );
    match enc.encoder {
        VideoEncoderKind::NvencAv1 | VideoEncoderKind::NvencHevc | VideoEncoderKind::NvencH264 => {
            let codec = match enc.encoder {
                VideoEncoderKind::NvencAv1 => "av1_nvenc",
                VideoEncoderKind::NvencHevc => "hevc_nvenc",
                VideoEncoderKind::NvencH264 => "h264_nvenc",
                _ => unreachable!(),
            };
            let tune_arg = if enc.encoder == VideoEncoderKind::NvencH264
                && enc.nvenc_tune == NvencTune::Uhq
            {
                "hq"
            } else {
                enc.nvenc_tune.ffmpeg_arg()
            };
            args.extend([
                "-c:v".to_string(),
                codec.to_string(),
                "-preset".to_string(),
                enc.nvenc_preset.ffmpeg_arg().to_string(),
                "-tune".to_string(),
                tune_arg.to_string(),
            ]);

            let (cq_lo, cq_hi) = enc.encoder.cq_range();
            match enc.rate_control {
                RateControlMode::VbrCq => {
                    args.extend([
                        "-rc".to_string(),
                        "vbr".to_string(),
                        "-cq".to_string(),
                        enc.cq_level.clamp(cq_lo, cq_hi).to_string(),
                        "-b:v".to_string(),
                        "0".to_string(),
                        "-maxrate".to_string(),
                        vbr_cap.clone(),
                    ]);
                }
                RateControlMode::ConstQp => {
                    let qp = if enc.encoder.is_av1() {
                        (enc.cq_level.clamp(cq_lo, cq_hi) * 4).clamp(20, 250)
                    } else {
                        enc.cq_level.clamp(cq_lo, cq_hi)
                    };
                    args.extend([
                        "-rc".to_string(),
                        "constqp".to_string(),
                        "-qp".to_string(),
                        qp.to_string(),
                    ]);
                }
                RateControlMode::Cbr => {
                    args.extend([
                        "-rc".to_string(),
                        "cbr".to_string(),
                        "-b:v".to_string(),
                        br.clone(),
                        "-maxrate".to_string(),
                        br.clone(),
                        "-bufsize".to_string(),
                        br.clone(),
                    ]);
                }
            }

            if enc.rate_control != RateControlMode::ConstQp {
                if enc.multipass != MultipassMode::Disabled {
                    args.extend([
                        "-multipass".to_string(),
                        enc.multipass.ffmpeg_arg().to_string(),
                    ]);
                }
                if enc.spatial_aq {
                    args.extend(["-spatial-aq".to_string(), "1".to_string()]);
                }
                if enc.rc_lookahead > 0
                    && enc.nvenc_tune != NvencTune::Ll
                    && enc.nvenc_tune != NvencTune::Ull
                {
                    args.extend([
                        "-rc-lookahead".to_string(),
                        enc.rc_lookahead.min(32).to_string(),
                    ]);
                }
            }
            args.extend(["-bf".to_string(), enc.b_frames.min(4).to_string()]);

            if enc.ten_bit && enc.encoder == VideoEncoderKind::NvencAv1 {
                args.extend(["-highbitdepth".to_string(), "1".to_string()]);
            } else if enc.ten_bit && enc.encoder == VideoEncoderKind::NvencHevc {
                args.extend(["-profile:v".to_string(), "main10".to_string()]);
            } else if enc.encoder == VideoEncoderKind::NvencH264 {
                args.extend(["-profile:v".to_string(), "high".to_string()]);
            }
        }
        VideoEncoderKind::AmfAv1 | VideoEncoderKind::AmfHevc | VideoEncoderKind::AmfH264 => {
            let codec = match enc.encoder {
                VideoEncoderKind::AmfAv1 => "av1_amf",
                VideoEncoderKind::AmfHevc => "hevc_amf",
                VideoEncoderKind::AmfH264 => "h264_amf",
                _ => unreachable!(),
            };
            args.extend([
                "-c:v".to_string(),
                codec.to_string(),
                "-quality".to_string(),
                enc.amf_quality.ffmpeg_arg().to_string(),
            ]);

            match enc.rate_control {
                RateControlMode::VbrCq => {
                    args.extend([
                        "-rc".to_string(),
                        "qvbr".to_string(),
                        "-qvbr_quality_level".to_string(),
                        enc.cq_level.clamp(10, 51).to_string(),
                    ]);
                }
                RateControlMode::ConstQp => {
                    let q = if enc.encoder == VideoEncoderKind::AmfAv1 {
                        (enc.cq_level.clamp(10, 51) * 4).clamp(20, 220)
                    } else {
                        enc.cq_level.clamp(10, 51)
                    };
                    args.extend([
                        "-rc".to_string(),
                        "cqp".to_string(),
                        "-qp_i".to_string(),
                        q.to_string(),
                        "-qp_p".to_string(),
                        q.to_string(),
                    ]);
                }
                RateControlMode::Cbr => {
                    args.extend([
                        "-rc".to_string(),
                        "cbr".to_string(),
                        "-b:v".to_string(),
                        br.clone(),
                        "-maxrate".to_string(),
                        br.clone(),
                        "-bufsize".to_string(),
                        br.clone(),
                    ]);
                }
            }
            if enc.encoder != VideoEncoderKind::AmfHevc {
                args.extend(["-bf".to_string(), enc.b_frames.min(3).to_string()]);
            }
        }
        VideoEncoderKind::QsvAv1 | VideoEncoderKind::QsvHevc | VideoEncoderKind::QsvH264 => {
            let codec = match enc.encoder {
                VideoEncoderKind::QsvAv1 => "av1_qsv",
                VideoEncoderKind::QsvHevc => "hevc_qsv",
                VideoEncoderKind::QsvH264 => "h264_qsv",
                _ => unreachable!(),
            };
            args.extend([
                "-c:v".to_string(),
                codec.to_string(),
                "-preset".to_string(),
                enc.cpu_preset.qsv_arg().to_string(),
            ]);
            match enc.rate_control {
                RateControlMode::VbrCq | RateControlMode::ConstQp => {
                    args.extend([
                        "-global_quality".to_string(),
                        enc.cq_level.clamp(10, 51).to_string(),
                    ]);
                }
                RateControlMode::Cbr => {
                    args.extend([
                        "-b:v".to_string(),
                        br.clone(),
                        "-maxrate".to_string(),
                        br.clone(),
                        "-bufsize".to_string(),
                        br.clone(),
                    ]);
                }
            }
            args.extend(["-bf".to_string(), enc.b_frames.min(4).to_string()]);
        }
        VideoEncoderKind::SvtAv1 => {
            args.extend([
                "-c:v".to_string(),
                "libsvtav1".to_string(),
                "-preset".to_string(),
                enc.cpu_preset.svt_arg().to_string(),
            ]);
            if enc.rate_control == RateControlMode::Cbr {
                args.extend(["-b:v".to_string(), br.clone()]);
            } else {
                args.extend([
                    "-crf".to_string(),
                    enc.cq_level.clamp(14, 63).to_string(),
                ]);
            }
            args.extend([
                "-svtav1-params".to_string(),
                "fast-decode=1".to_string(),
            ]);
        }
        VideoEncoderKind::X264 => {
            args.extend([
                "-c:v".to_string(),
                "libx264".to_string(),
                "-preset".to_string(),
                enc.cpu_preset.x264_arg().to_string(),
                "-profile:v".to_string(),
                "high".to_string(),
            ]);
            if enc.rate_control == RateControlMode::Cbr {
                args.extend([
                    "-b:v".to_string(),
                    br.clone(),
                    "-maxrate".to_string(),
                    br.clone(),
                    "-bufsize".to_string(),
                    br.clone(),
                ]);
            } else {
                args.extend([
                    "-crf".to_string(),
                    enc.cq_level.clamp(14, 45).to_string(),
                ]);
            }
            args.extend(["-bf".to_string(), enc.b_frames.min(4).to_string()]);
        }
    }

    for tok in enc.custom_encoder_args.split_whitespace() {
        args.push(tok.to_string());
    }

    // GOP alignment + BT.709 color metadata
    args.extend([
        "-g".to_string(),
        gop_frames.to_string(),
        "-color_range".to_string(),
        "tv".to_string(),
        "-colorspace".to_string(),
        "bt709".to_string(),
        "-color_primaries".to_string(),
        "bt709".to_string(),
        "-color_trc".to_string(),
        "bt709".to_string(),
    ]);

    // Audio encoder
    let abr = format!("{}k", enc.audio_bitrate_kbps.clamp(64, 512));
    match enc.audio_codec {
        AudioCodecKind::Aac => {
            args.extend([
                "-c:a".to_string(),
                "aac".to_string(),
                "-aac_coder".to_string(),
                "fast".to_string(),
                "-threads:a".to_string(),
                "1".to_string(),
                "-b:a".to_string(),
                abr,
            ]);
        }
        AudioCodecKind::Opus => {
            args.extend([
                "-c:a".to_string(),
                "libopus".to_string(),
                "-threads:a".to_string(),
                "1".to_string(),
                "-b:a".to_string(),
                abr,
            ]);
        }
    }

    // Fragmented MP4 output streamed over stdout to Rust Replay Buffer / Recording Hub
    args.extend([
        "-avoid_negative_ts".to_string(),
        "disabled".to_string(),
    ]);
    for tok in enc.custom_muxer_args.split_whitespace() {
        args.push(tok.to_string());
    }
    args.extend([
        "-f".to_string(),
        "mp4".to_string(),
        // Emit sub-GOP fragments every 200ms (while keeping full GOP keyframes) so Save Replay
        // never cuts off the last ~2s of a clip and mid-session recording stops finish promptly.
        "-frag_duration".to_string(),
        "200000".to_string(),
        // `+skip_trailer` prevents FFmpeg from accumulating an unbounded per-fragment `mfra/tfra`
        // seek table in RAM during multi-hour Replay Buffer sessions (constant O(1) FFmpeg RAM!).
        "-movflags".to_string(),
        "frag_keyframe+delay_moov+default_base_moof+skip_trailer".to_string(),
        "pipe:1".to_string(),
    ]);

    args
}

/// Pure metadata check matching `GpuCompositor::direct_wgc_candidate_idx`: returns `true`
/// when the active scene is a single visible, unfiltered, uncropped, full-canvas WGC source,
/// allowing `NvencD3D11Session` to defer D3D11<->D3D12 slot texture allocation (0 unused VRAM!).
fn scene_is_direct_wgc_candidate(cfg: &AppConfig, canvas_w: u32, canvas_h: u32) -> bool {
    let Some(scene) = cfg.active_scene() else {
        return false;
    };
    let mut visible_src = None;
    for s in &scene.sources {
        if s.visible {
            if visible_src.is_some() {
                return false;
            }
            visible_src = Some(s);
        }
    }
    let Some(src) = visible_src else {
        return false;
    };
    if !matches!(src.kind, SourceKind::Display { .. } | SourceKind::Window { .. }) {
        return false;
    }
    if src.filters.sharpen.enabled || src.filters.color_correction.enabled {
        return false;
    }
    let t = &src.transform;
    let cw = canvas_w as f32;
    let ch = canvas_h as f32;
    t.x.abs() <= 0.5
        && t.y.abs() <= 0.5
        && (t.width - cw).abs() <= 0.5
        && (t.height - ch).abs() <= 0.5
        && t.crop_left <= 1e-4
        && t.crop_right <= 1e-4
        && t.crop_top <= 1e-4
        && t.crop_bottom <= 1e-4
}
