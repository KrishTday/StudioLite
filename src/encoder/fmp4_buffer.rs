use crate::config::ContainerFormat;
use crate::state::SharedRuntime;
use anyhow::{anyhow, Context, Result};
use chrono::Local;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

/// Zero-copy shared GOP fragment (moof + mdat kept separate to avoid multi-MB reallocations,
/// wrapped in Arc so Save Replay snapshots in microseconds with 0 bytes copied).
#[derive(Clone)]
pub struct ReplayFragment {
    pub moof: Arc<Vec<u8>>,
    pub mdat: Arc<Vec<u8>>,
    pub duration_secs: f32,
    pub is_keyframe: bool,
}

impl ReplayFragment {
    pub fn byte_len(&self) -> u64 {
        (self.moof.len() + self.mdat.len()) as u64
    }

    /// True heap allocation size (prevents invisible Vec capacity bloat from bypassing `max_memory_mb`).
    pub fn allocated_bytes(&self) -> u64 {
        (self.moof.capacity() + self.mdat.capacity()) as u64
    }
}

struct ActiveRecordingFile {
    part_path: PathBuf,
    final_path: PathBuf,
    writer: BufWriter<File>,
    init_written: bool,
    started_on_keyframe: bool,
    init_bytes: u64,
    moof_bytes: u64,
    bytes_written: u64,
    unflushed_bytes: u64,
    last_flush: Instant,
    pending_stop: bool,
    container: ContainerFormat,
    track_titles: Vec<String>,
}

struct PendingReplaySave {
    output_dir: String,
    container: ContainerFormat,
    track_titles: Vec<String>,
    sound_cue_on_save: bool,
}

pub struct PendingReplaySnapshot {
    init_segment: Vec<u8>,
    fragments: Vec<ReplayFragment>,
    buffered_secs: f32,
    req: PendingReplaySave,
}

impl PendingReplaySnapshot {
    pub fn spawn_save(self, runtime: Arc<SharedRuntime>) {
        save_replay_snapshot_async(
            self.init_segment,
            self.fragments,
            self.buffered_secs,
            self.req.output_dir,
            self.req.container,
            self.req.track_titles,
            self.req.sound_cue_on_save,
            runtime,
        );
    }
}

pub struct Fmp4StreamHub {
    pub init_segment: Vec<u8>,
    video_track_info: Option<(u32, u32)>,
    pub replay_enabled: bool,
    pub replay_max_secs: f32,
    pub replay_max_bytes: u64,
    pub replay_fragments: VecDeque<ReplayFragment>,
    pub replay_total_secs: f32,
    pub replay_total_bytes: u64,
    pub replay_allocated_bytes: u64,
    /// Single-slot pool of evicted `mdat` allocations recycled ONLY when capacity matches tightly
    /// (prevents exponential Vec::reserve doubling & 30MB-in-4MB capacity bloat while still avoiding page faults).
    mdat_pool: Vec<Vec<u8>>,
    pending_replay_save: Option<PendingReplaySave>,
    recording: Option<ActiveRecordingFile>,
}

impl Fmp4StreamHub {
    pub fn new(replay_enabled: bool, replay_max_secs: u32, replay_max_mb: u32) -> Self {
        Self {
            init_segment: Vec::new(),
            video_track_info: None,
            replay_enabled,
            replay_max_secs: replay_max_secs as f32,
            replay_max_bytes: (replay_max_mb as u64) * 1024 * 1024,
            replay_fragments: VecDeque::new(),
            replay_total_secs: 0.0,
            replay_total_bytes: 0,
            replay_allocated_bytes: 0,
            mdat_pool: Vec::with_capacity(1),
            pending_replay_save: None,
            recording: None,
        }
    }

    fn take_recycled_mdat(&mut self, needed: usize) -> Option<Vec<u8>> {
        // Keep slack <= +12.5% (128 KB .. 512 KB) so recycled Vec capacity never eats into `max_memory_mb`
        let max_acceptable = needed.saturating_add((needed / 8).clamp(128 * 1024, 512 * 1024));
        if let Some(pos) = self
            .mdat_pool
            .iter()
            .position(|b| b.capacity() >= needed && b.capacity() <= max_acceptable)
        {
            Some(self.mdat_pool.swap_remove(pos))
        } else {
            // Drop stale mismatched pool buffer so oversized spikes never linger in RAM
            self.mdat_pool.clear();
            None
        }
    }

    fn recycle_mdat(&mut self, mut buf: Vec<u8>) {
        if self.mdat_pool.is_empty() && buf.capacity() <= 32 * 1024 * 1024 {
            buf.clear();
            self.mdat_pool.push(buf);
        }
    }

    pub fn update_replay_limits(
        &mut self,
        enabled: bool,
        max_secs: u32,
        max_mb: u32,
    ) -> Option<PendingReplaySnapshot> {
        self.replay_enabled = enabled;
        self.replay_max_secs = max_secs as f32;
        self.replay_max_bytes = (max_mb as u64) * 1024 * 1024;
        if !enabled {
            let flushed = self.take_pending_replay_snapshot();
            self.replay_fragments.clear();
            self.replay_fragments.shrink_to_fit();
            self.replay_total_secs = 0.0;
            self.replay_total_bytes = 0;
            self.replay_allocated_bytes = 0;
            self.mdat_pool.clear();
            self.mdat_pool.shrink_to_fit();
            flushed
        } else {
            self.evict_old_fragments();
            None
        }
    }

    pub fn request_replay_save(
        &mut self,
        output_dir: String,
        container: ContainerFormat,
        track_titles: Vec<String>,
        sound_cue_on_save: bool,
    ) -> Result<()> {
        if self.init_segment.is_empty() || self.replay_fragments.is_empty() {
            return Err(anyhow!(
                "Replay buffer has no encoded frames yet — wait a moment after starting"
            ));
        }
        // Wait for the next ~200ms fragment so the clip includes every frame right up to the save trigger
        self.pending_replay_save = Some(PendingReplaySave {
            output_dir,
            container,
            track_titles,
            sound_cue_on_save,
        });
        Ok(())
    }

    fn take_pending_replay_snapshot(&mut self) -> Option<PendingReplaySnapshot> {
        let req = self.pending_replay_save.take()?;
        let (init_segment, fragments, buffered_secs) = self.snapshot_replay().ok()?;
        Some(PendingReplaySnapshot {
            init_segment,
            fragments,
            buffered_secs,
            req,
        })
    }

    pub fn start_recording_sink(
        &mut self,
        output_dir: &str,
        container: ContainerFormat,
        track_titles: Vec<String>,
    ) -> Result<PathBuf> {
        fs::create_dir_all(output_dir)
            .with_context(|| format!("Failed to create output directory '{}'", output_dir))?;

        let stamp = Local::now().format("%Y-%m-%d_%H-%M-%S");
        let final_path = PathBuf::from(output_dir)
            .join(format!("Recording_{}.{}", stamp, container.extension()));
        let part_path = PathBuf::from(output_dir).join(format!(".Recording_{}.fmp4.part", stamp));

        let file = File::create(&part_path)
            .with_context(|| format!("Failed to create recording file {:?}", part_path))?;

        let mut rec = ActiveRecordingFile {
            part_path,
            final_path: final_path.clone(),
            // 256 KB buffer coalesces small/static fragments into sequential SSD-aligned writes while
            // Rust's BufWriter bypasses buffer copy for large mdat boxes!
            writer: BufWriter::with_capacity(256 * 1024, file),
            init_written: false,
            started_on_keyframe: false,
            init_bytes: 0,
            moof_bytes: 0,
            bytes_written: 0,
            unflushed_bytes: 0,
            last_flush: Instant::now(),
            pending_stop: false,
            container,
            track_titles,
        };

        if !self.init_segment.is_empty() {
            rec.writer.write_all(&self.init_segment)?;
            rec.init_written = true;
            rec.init_bytes = self.init_segment.len() as u64;
            rec.bytes_written += rec.init_bytes;
        }

        self.recording = Some(rec);
        Ok(final_path)
    }

    pub fn request_stop_recording(&mut self) {
        if let Some(ref mut rec) = self.recording {
            rec.pending_stop = true;
        }
    }

    pub fn finalize_recording_now(&mut self, runtime: &Arc<SharedRuntime>) {
        if let Some(rec) = self.recording.take() {
            finish_and_remux_recording(rec, runtime.clone());
        }
    }

    /// Zero-copy snapshot of the Replay Buffer (only clones tiny Arc pointers, never video bytes).
    pub fn snapshot_replay(&self) -> Result<(Vec<u8>, Vec<ReplayFragment>, f32)> {
        if self.init_segment.is_empty() || self.replay_fragments.is_empty() {
            return Err(anyhow!(
                "Replay buffer has no encoded GOP yet — wait a couple seconds after starting"
            ));
        }
        let init = self.init_segment.clone();
        let frags: Vec<ReplayFragment> = self.replay_fragments.iter().cloned().collect();
        Ok((init, frags, self.replay_total_secs))
    }

    fn push_init_box(&mut self, box_type: &[u8; 4], data: &[u8]) {
        if box_type == b"moov" {
            self.video_track_info = parse_moov_video_track(data);
        }
        self.init_segment.extend_from_slice(data);
    }

    fn push_fragment(
        &mut self,
        moof: Vec<u8>,
        mdat: Vec<u8>,
        fallback_secs: f32,
        runtime: &Arc<SharedRuntime>,
    ) -> Option<PendingReplaySnapshot> {
        let frag_len = (moof.len() + mdat.len()) as u64;
        let (is_keyframe, frag_secs) =
            inspect_moof_fragment(&moof, self.video_track_info, fallback_secs);

        // 1. Tee to active crash-safe recording sink if enabled (always starts cleanly on a keyframe!)
        let mut finish_rec: Option<ActiveRecordingFile> = None;
        let mut rec_bytes_opt: Option<u64> = None;
        if let Some(ref mut rec) = self.recording {
            if !rec.init_written && !self.init_segment.is_empty() {
                if rec.writer.write_all(&self.init_segment).is_ok() {
                    rec.init_written = true;
                    rec.init_bytes = self.init_segment.len() as u64;
                    rec.bytes_written += rec.init_bytes;
                }
            }
            if rec.init_written && (rec.started_on_keyframe || is_keyframe) {
                rec.started_on_keyframe = true;
                if rec.writer.write_all(&moof).is_ok() && rec.writer.write_all(&mdat).is_ok() {
                    rec.moof_bytes += moof.len() as u64;
                    rec.bytes_written += frag_len;
                    rec.unflushed_bytes += frag_len;
                    // Flush periodically (~10s or every 4 MB) to minimize SSD write amplification
                    if rec.unflushed_bytes >= 4 * 1024 * 1024
                        || rec.last_flush.elapsed() >= Duration::from_secs(10)
                    {
                        let _ = rec.writer.flush();
                        rec.unflushed_bytes = 0;
                        rec.last_flush = Instant::now();
                    }
                }
            }
            rec_bytes_opt = Some(rec.bytes_written);
            if rec.pending_stop {
                finish_rec = self.recording.take();
            }
        }

        if let Some(rec) = finish_rec {
            finish_and_remux_recording(rec, runtime.clone());
        }

        // 2. Push into in-memory circular Replay Buffer if enabled (zero-copy move into Arc),
        //    ensuring the very first buffered fragment is always a keyframe!
        if self.replay_enabled && (!self.replay_fragments.is_empty() || is_keyframe) {
            let frag = ReplayFragment {
                moof: Arc::new(moof),
                mdat: Arc::new(mdat),
                duration_secs: frag_secs,
                is_keyframe,
            };
            self.replay_total_bytes += frag.byte_len();
            self.replay_allocated_bytes += frag.allocated_bytes();
            self.replay_total_secs += frag_secs;
            self.replay_fragments.push_back(frag);
            self.evict_old_fragments();
        } else {
            self.recycle_mdat(mdat);
        }

        let pending_save = self.take_pending_replay_snapshot();

        // 3. Update live telemetry in a single write lock
        let mut stats = runtime.stats.write();
        if let Some(bytes) = rec_bytes_opt {
            stats.recording_bytes_written = bytes;
        }
        stats.encoded_bitrate_kbps = ((frag_len as f32) * 8.0) / frag_secs.max(0.05) / 1000.0;
        stats.replay_buffered_secs = self.replay_total_secs;
        stats.replay_buffered_bytes = self.replay_total_bytes;

        pending_save
    }

    fn pop_oldest_fragment(&mut self) {
        if let Some(old) = self.replay_fragments.pop_front() {
            self.replay_total_bytes = self.replay_total_bytes.saturating_sub(old.byte_len());
            self.replay_allocated_bytes = self
                .replay_allocated_bytes
                .saturating_sub(old.allocated_bytes());
            self.replay_total_secs = (self.replay_total_secs - old.duration_secs).max(0.0);
            // If no Save Replay thread holds a snapshot ref, recycle the already-paged Vec<u8>!
            if let Ok(mdat_buf) = Arc::try_unwrap(old.mdat) {
                self.recycle_mdat(mdat_buf);
            }
        }
    }

    fn evict_old_fragments(&mut self) {
        // Always evict whole GOPs so `replay_fragments.front()` remains a clean IDR keyframe
        // even with sub-GOP (-frag_duration 200000) fragments!
        while self.replay_fragments.len() > 1
            && (self.replay_total_secs > self.replay_max_secs + 1.0
                || self.replay_allocated_bytes > self.replay_max_bytes)
        {
            let next_kf = self
                .replay_fragments
                .iter()
                .skip(1)
                .position(|f| f.is_keyframe)
                .map(|idx| idx + 1);
            let Some(drop_count) = next_kf else {
                // Only one GOP remains in RAM; stop evicting so playback stays valid
                break;
            };
            for _ in 0..drop_count {
                self.pop_oldest_fragment();
            }
        }
    }
}

/// Reads an ISO BMFF / fragmented MP4 byte stream from FFmpeg stdout with buffered I/O
/// and dispatches `ftyp`/`moov` init boxes and `(moof, mdat)` GOP fragments into `Fmp4StreamHub`.
pub fn run_fmp4_reader<R: Read>(
    reader: R,
    hub: Arc<Mutex<Fmp4StreamHub>>,
    default_frag_secs: f32,
    runtime: Arc<SharedRuntime>,
) {
    let mut buffered = BufReader::with_capacity(256 * 1024, reader);
    let mut pending_moof: Option<Vec<u8>> = None;

    while let Some((box_type, box_bytes)) = read_next_mp4_box(&mut buffered, &hub) {
        match &box_type {
            b"ftyp" | b"moov" => {
                hub.lock().push_init_box(&box_type, &box_bytes);
            }
            b"moof" => {
                pending_moof = Some(box_bytes);
            }
            b"mdat" => {
                if let Some(moof) = pending_moof.take() {
                    let pending_save =
                        hub.lock()
                            .push_fragment(moof, box_bytes, default_frag_secs, &runtime);
                    if let Some(snap) = pending_save {
                        snap.spawn_save(runtime.clone());
                    }
                }
            }
            _ => {}
        }
    }

    let pending_save = {
        let mut guard = hub.lock();
        let flushed = guard.take_pending_replay_snapshot();
        guard.mdat_pool.clear();
        guard.mdat_pool.shrink_to_fit();
        guard.replay_fragments.clear();
        guard.replay_fragments.shrink_to_fit();
        guard.replay_total_bytes = 0;
        guard.replay_allocated_bytes = 0;
        guard.replay_total_secs = 0.0;
        guard.finalize_recording_now(&runtime);
        flushed
    };
    if let Some(snap) = pending_save {
        snap.spawn_save(runtime);
    }
}

#[inline]
fn read_be_u32(bytes: &[u8], off: usize) -> Option<u32> {
    let s = bytes.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn read_be_u64(bytes: &[u8], off: usize) -> Option<u64> {
    let s = bytes.get(off..off.checked_add(8)?)?;
    Some(u64::from_be_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

fn iter_mp4_children(parent_body: &[u8], mut f: impl FnMut(&[u8; 4], &[u8])) {
    let mut off = 0usize;
    while off + 8 <= parent_body.len() {
        let Some(sz32) = read_be_u32(parent_body, off) else {
            break;
        };
        let box_type = [
            parent_body[off + 4],
            parent_body[off + 5],
            parent_body[off + 6],
            parent_body[off + 7],
        ];
        let (box_size, hdr_len) = if sz32 == 1 {
            let Some(sz64) = read_be_u64(parent_body, off + 8) else {
                break;
            };
            (sz64 as usize, 16usize)
        } else if sz32 == 0 {
            (parent_body.len() - off, 8usize)
        } else {
            (sz32 as usize, 8usize)
        };
        if box_size < hdr_len {
            break;
        }
        let Some(end) = off.checked_add(box_size) else {
            break;
        };
        if end > parent_body.len() {
            break;
        }
        f(&box_type, &parent_body[off + hdr_len..end]);
        off = end;
    }
}

/// Parses `(video_track_id, timescale)` from an ISO BMFF `moov` box (zero allocations).
fn parse_moov_video_track(moov: &[u8]) -> Option<(u32, u32)> {
    let body = moov.get(8..)?;
    let mut found: Option<(u32, u32)> = None;
    iter_mp4_children(body, |bt, b| {
        if found.is_some() || bt != b"trak" {
            return;
        }
        let mut track_id: Option<u32> = None;
        let mut timescale: Option<u32> = None;
        let mut is_video = false;
        iter_mp4_children(b, |cbt, cb| match cbt {
            b"tkhd" => {
                if let Some(&ver) = cb.first() {
                    track_id = read_be_u32(cb, if ver == 0 { 12 } else { 20 });
                }
            }
            b"mdia" => {
                iter_mp4_children(cb, |mbt, mb| match mbt {
                    b"mdhd" => {
                        if let Some(&ver) = mb.first() {
                            timescale = read_be_u32(mb, if ver == 0 { 12 } else { 20 });
                        }
                    }
                    b"hdlr" => {
                        if mb.get(8..12) == Some(b"vide") {
                            is_video = true;
                        }
                    }
                    _ => {}
                });
            }
            _ => {}
        });
        if is_video {
            if let (Some(tid), Some(ts)) = (track_id, timescale) {
                if ts > 0 {
                    found = Some((tid, ts));
                }
            }
        }
    });
    found
}

/// Extracts `(starts_on_keyframe, duration_secs)` from an ISO BMFF `moof` box using `tfhd`/`trun`.
/// Checks ISO 14496-12 `sample_is_non_sync_sample` (bit `0x0001_0000`) on the first video sample.
fn inspect_moof_fragment(
    moof: &[u8],
    video_track: Option<(u32, u32)>,
    fallback_secs: f32,
) -> (bool, f32) {
    let Some(body) = moof.get(8..) else {
        return (true, fallback_secs);
    };
    let mut is_keyframe = true;
    let mut duration_secs: Option<f32> = None;
    let mut matched_video = false;

    iter_mp4_children(body, |bt, b| {
        if matched_video || bt != b"traf" {
            return;
        }
        let mut tid: Option<u32> = None;
        let mut default_dur: u32 = 0;
        let mut default_flags: Option<u32> = None;
        let mut total_dur: u64 = 0;
        let mut first_flags: Option<u32> = None;

        iter_mp4_children(b, |cbt, cb| match cbt {
            b"tfhd" => {
                if cb.len() >= 8 {
                    let tf_flags = u32::from_be_bytes([0, cb[1], cb[2], cb[3]]);
                    tid = read_be_u32(cb, 4);
                    let mut off = 8usize;
                    if tf_flags & 0x01 != 0 {
                        off += 8;
                    }
                    if tf_flags & 0x02 != 0 {
                        off += 4;
                    }
                    if tf_flags & 0x08 != 0 {
                        default_dur = read_be_u32(cb, off).unwrap_or(0);
                        off += 4;
                    }
                    if tf_flags & 0x10 != 0 {
                        off += 4;
                    }
                    if tf_flags & 0x20 != 0 {
                        default_flags = read_be_u32(cb, off);
                    }
                }
            }
            b"trun" => {
                if cb.len() >= 8 {
                    let tr_flags = u32::from_be_bytes([0, cb[1], cb[2], cb[3]]);
                    let count = read_be_u32(cb, 4).unwrap_or(0) as usize;
                    let mut off = 8usize;
                    if tr_flags & 0x001 != 0 {
                        off += 4;
                    }
                    if tr_flags & 0x004 != 0 {
                        if first_flags.is_none() {
                            first_flags = read_be_u32(cb, off);
                        }
                        off += 4;
                    }
                    let has_dur = tr_flags & 0x100 != 0;
                    let has_size = tr_flags & 0x200 != 0;
                    let has_flags = tr_flags & 0x400 != 0;
                    let has_cto = tr_flags & 0x800 != 0;
                    for s in 0..count {
                        let d = if has_dur {
                            let val = read_be_u32(cb, off).unwrap_or(default_dur);
                            off += 4;
                            val
                        } else {
                            default_dur
                        };
                        total_dur += d as u64;
                        if has_size {
                            off += 4;
                        }
                        if has_flags {
                            if s == 0 && first_flags.is_none() {
                                first_flags = read_be_u32(cb, off);
                            }
                            off += 4;
                        }
                        if has_cto {
                            off += 4;
                        }
                    }
                }
            }
            _ => {}
        });

        let want_tid = video_track.map(|(id, _)| id).unwrap_or(1);
        if tid == Some(want_tid) {
            matched_video = true;
            let fflags = first_flags.or(default_flags).unwrap_or(0);
            is_keyframe = (fflags & 0x0001_0000) == 0;
            if let Some((_, ts)) = video_track {
                if ts > 0 && total_dur > 0 {
                    duration_secs = Some((total_dur as f64 / ts as f64) as f32);
                }
            }
        }
    });

    (is_keyframe, duration_secs.unwrap_or(fallback_secs))
}

fn read_next_mp4_box<R: Read>(
    reader: &mut R,
    hub: &Arc<Mutex<Fmp4StreamHub>>,
) -> Option<([u8; 4], Vec<u8>)> {
    let mut header = [0u8; 8];
    if reader.read_exact(&mut header).is_err() {
        return None;
    }
    let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let box_type = [header[4], header[5], header[6], header[7]];
    let is_mdat = &box_type == b"mdat";

    let alloc_box = |cap: usize| -> Vec<u8> {
        if is_mdat {
            if let Some(mut recycled) = hub.lock().take_recycled_mdat(cap) {
                recycled.clear();
                return recycled;
            }
        }
        Vec::with_capacity(cap)
    };

    let (total_size, mut buf) = if size32 == 1 {
        let mut ext = [0u8; 8];
        if reader.read_exact(&mut ext).is_err() {
            return None;
        }
        let size64 = u64::from_be_bytes(ext) as usize;
        if size64 < 16 || size64 > 512 * 1024 * 1024 {
            return None;
        }
        let mut b = alloc_box(size64);
        b.extend_from_slice(&header);
        b.extend_from_slice(&ext);
        (size64, b)
    } else if size32 >= 8 {
        let sz = size32 as usize;
        if sz > 512 * 1024 * 1024 {
            return None;
        }
        let mut b = alloc_box(sz);
        b.extend_from_slice(&header);
        (sz, b)
    } else {
        return None;
    };

    let old_len = buf.len();
    // Avoid zero-filling multi-MB GOP boxes right before read_exact overwrites every byte
    unsafe {
        buf.set_len(total_size);
    }
    if reader.read_exact(&mut buf[old_len..total_size]).is_err() {
        return None;
    }

    Some((box_type, buf))
}

fn finish_and_remux_recording(rec: ActiveRecordingFile, runtime: Arc<SharedRuntime>) {
    // Move final disk flush + close off the fMP4 reader thread so Replay Buffer never stalls!
    thread::Builder::new()
        .name("kestrel-remux-rec".to_string())
        .spawn(move || {
            let mut writer = rec.writer;
            let _ = writer.flush();
            drop(writer);

            let part_path = rec.part_path;
            let final_path = rec.final_path;
            let container = rec.container;
            let track_titles = rec.track_titles;
            let init_written = rec.init_written;
            let started_on_keyframe = rec.started_on_keyframe;
            let reserved_moov = estimate_reserved_moov_size(rec.init_bytes, rec.moof_bytes);

            if !init_written || !started_on_keyframe {
                let _ = fs::remove_file(&part_path);
                runtime.set_status("Recording stopped before first frame was encoded", true);
                return;
            }
            match remux_file(
                &part_path,
                &final_path,
                container,
                &track_titles,
                reserved_moov,
            ) {
                Ok(()) => {
                    let _ = fs::remove_file(&part_path);
                    let fname = final_path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| final_path.display().to_string());
                    {
                        let mut stats = runtime.stats.write();
                        stats.last_saved_file = Some(final_path.display().to_string());
                        stats.last_status_message = format!("Saved recording: {}", fname);
                        stats.last_status_is_error = false;
                    }
                    runtime.notify_ui_dirty();
                }
                Err(e) => {
                    log::error!("Remux recording failed: {e:#}");
                    runtime.set_status(
                        format!(
                            "Remux failed (raw .part preserved at {}): {}",
                            part_path.display(),
                            e
                        ),
                        true,
                    );
                }
            }
        })
        .ok();
}

extern "system" {
    fn MessageBeep(uType: u32) -> i32;
}

/// Subtle non-blocking Windows notification chime (MB_ICONASTERISK) when a Replay clip saves in-game.
fn play_replay_saved_chime() {
    unsafe {
        let _ = MessageBeep(0x0000_0040);
    }
}

pub fn save_replay_snapshot_async(
    init_segment: Vec<u8>,
    fragments: Vec<ReplayFragment>,
    buffered_secs: f32,
    output_dir: String,
    container: ContainerFormat,
    track_titles: Vec<String>,
    sound_cue_on_save: bool,
    runtime: Arc<SharedRuntime>,
) {
    thread::Builder::new()
        .name("kestrel-save-replay".to_string())
        .spawn(move || {
            if let Err(e) = fs::create_dir_all(&output_dir) {
                runtime.set_status(format!("Failed to create output folder: {e}"), true);
                return;
            }

            let stamp = Local::now().format("%Y-%m-%d_%H-%M-%S");
            let final_path = PathBuf::from(&output_dir)
                .join(format!("Replay_{}.{}", stamp, container.extension()));

            match remux_from_memory(
                init_segment,
                fragments,
                &final_path,
                container,
                &track_titles,
            ) {
                Ok(()) => {
                    if sound_cue_on_save {
                        play_replay_saved_chime();
                    }
                    let fname = final_path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| final_path.display().to_string());
                    {
                        let mut stats = runtime.stats.write();
                        stats.last_saved_file = Some(final_path.display().to_string());
                        stats.last_status_message =
                            format!("Saved {:.0}s replay: {}", buffered_secs, fname);
                        stats.last_status_is_error = false;
                    }
                    runtime.notify_ui_dirty();
                }
                Err(e) => {
                    log::error!("Replay save failed: {e:#}");
                    runtime.set_status(format!("Failed to save replay: {e}"), true);
                }
            }
        })
        .ok();
}

/// Computes a conservative single-pass `-moov_size` reservation from the exact fMP4 `init` +
/// `moof` byte totals. Empirically measured across 1..4 audio tracks (AAC & Opus, `-frag_duration
/// 200000`), final standard MP4 `moov` growth beyond `init` is 0.748x..0.999x of `moof_bytes`.
/// Reserving `init + 1.5 * moof + 16 KB` keeps single-pass front-loaded `moov` safe at all
/// durations while trimming dead `free` padding!
fn estimate_reserved_moov_size(init_bytes: u64, moof_bytes: u64) -> Option<u32> {
    if init_bytes == 0 || moof_bytes == 0 {
        return None;
    }
    let est = init_bytes
        .saturating_add(moof_bytes.saturating_mul(3) / 2)
        .saturating_add(16 * 1024);
    if est <= 64 * 1024 * 1024 {
        Some(est as u32)
    } else {
        None
    }
}

fn build_remux_args(
    input: &str,
    output: &Path,
    container: ContainerFormat,
    track_titles: &[String],
    reserved_moov_size: Option<u32>,
) -> Vec<String> {
    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-y".to_string(),
        "-filter_threads".to_string(),
        "1".to_string(),
        "-threads".to_string(),
        "1".to_string(),
        // Input is our own fMP4 stream whose `ftyp+moov` header is ~2.5 KB — skip FFmpeg's
        // default 5 MB / 5s probe buffer for faster saves and lower remux RAM!
        "-probesize".to_string(),
        "65536".to_string(),
        "-analyzeduration".to_string(),
        "0".to_string(),
        "-f".to_string(),
        "mp4".to_string(),
        "-i".to_string(),
        input.to_string(),
        "-map".to_string(),
        "0".to_string(),
        "-c".to_string(),
        "copy".to_string(),
        "-max_muxing_queue_size".to_string(),
        "4096".to_string(),
        "-threads".to_string(),
        "1".to_string(),
        "-avoid_negative_ts".to_string(),
        "make_zero".to_string(),
    ];

    let tag_key = if container == ContainerFormat::Mp4 {
        "handler_name"
    } else {
        "title"
    };
    for (idx, title) in track_titles.iter().enumerate() {
        args.push(format!("-metadata:s:a:{}", idx));
        args.push(format!("{}={}", tag_key, title));
    }

    if container == ContainerFormat::Mp4 {
        if let Some(moov_bytes) = reserved_moov_size {
            // Single-pass front-loaded moov (0 full-file rewrite pass -> -50% disk I/O!)
            args.push("-moov_size".to_string());
            args.push(moov_bytes.to_string());
        } else {
            args.push("-movflags".to_string());
            args.push("+faststart".to_string());
        }
    }

    args.push(output.to_string_lossy().to_string());
    args
}

fn remux_file(
    input: &Path,
    output: &Path,
    container: ContainerFormat,
    track_titles: &[String],
    reserved_moov_size: Option<u32>,
) -> Result<()> {
    let args = build_remux_args(
        &input.to_string_lossy(),
        output,
        container,
        track_titles,
        reserved_moov_size,
    );
    let out = Command::new(crate::encoder::ffmpeg_executable())
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
        .output()
        .context("Failed to launch ffmpeg for remux")?;

    if out.status.success() {
        return Ok(());
    }

    // Automatic safety net: if single-pass `-moov_size` ever fails, retry with classic `+faststart`
    if container == ContainerFormat::Mp4 && reserved_moov_size.is_some() {
        log::debug!("Single-pass -moov_size remux failed; retrying with +faststart");
        let fallback_args = build_remux_args(
            &input.to_string_lossy(),
            output,
            container,
            track_titles,
            None,
        );
        let fb = Command::new(crate::encoder::ffmpeg_executable())
            .args(&fallback_args)
            .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
            .output()
            .context("Failed to launch ffmpeg fallback remux")?;
        if fb.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&fb.stderr);
        return Err(anyhow!(
            "ffmpeg remux exited with {}: {}",
            fb.status,
            stderr
        ));
    }

    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(anyhow!(
        "ffmpeg remux exited with {}: {}",
        out.status,
        stderr
    ))
}

fn remux_from_memory(
    init_segment: Vec<u8>,
    fragments: Vec<ReplayFragment>,
    output: &Path,
    container: ContainerFormat,
    track_titles: &[String],
) -> Result<()> {
    let total_moof_bytes: u64 = fragments.iter().map(|f| f.moof.len() as u64).sum();
    let reserved_moov = estimate_reserved_moov_size(init_segment.len() as u64, total_moof_bytes);
    let args = build_remux_args("pipe:0", output, container, track_titles, reserved_moov);
    let mut child = Command::new(crate::encoder::ffmpeg_executable())
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
        .spawn()
        .context("Failed to launch ffmpeg for replay save")?;

    if let Some(stdin) = child.stdin.take() {
        let mut bw = BufWriter::with_capacity(256 * 1024, stdin);
        let _ = bw.write_all(&init_segment);
        drop(init_segment);
        // Consume fragments by value so evicted Arc<Vec<u8>> GOPs free immediately as they stream
        // into FFmpeg (eliminating Save Replay RAM spikes!).
        for frag in fragments {
            if bw.write_all(&frag.moof).is_err() || bw.write_all(&frag.mdat).is_err() {
                break;
            }
        }
        let _ = bw.flush();
    } else {
        drop(init_segment);
        drop(fragments);
    }

    let out = child.wait_with_output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!("ffmpeg replay remux failed: {}", stderr));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn box_with(box_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
        out.extend_from_slice(box_type);
        out.extend_from_slice(body);
        out
    }

    fn make_moov_with_video(track_id: u32, timescale: u32) -> Vec<u8> {
        let mut tkhd = vec![0u8; 24];
        tkhd[0] = 0; // version 0
        tkhd[12..16].copy_from_slice(&track_id.to_be_bytes());
        let mut mdhd = vec![0u8; 20];
        mdhd[0] = 0; // version 0
        mdhd[12..16].copy_from_slice(&timescale.to_be_bytes());
        let mut hdlr = vec![0u8; 16];
        hdlr[8..12].copy_from_slice(b"vide");
        let mut mdia_body = Vec::new();
        mdia_body.extend_from_slice(&box_with(b"mdhd", &mdhd));
        mdia_body.extend_from_slice(&box_with(b"hdlr", &hdlr));
        let mut trak_body = Vec::new();
        trak_body.extend_from_slice(&box_with(b"tkhd", &tkhd));
        trak_body.extend_from_slice(&box_with(b"mdia", &mdia_body));
        box_with(b"moov", &box_with(b"trak", &trak_body))
    }

    fn make_moof(track_id: u32, sample_count: u32, sample_dur: u32, first_flags: u32) -> Vec<u8> {
        let mut tfhd = Vec::new();
        tfhd.extend_from_slice(&[0, 0, 0, 0x08]); // default_sample_duration present
        tfhd.extend_from_slice(&track_id.to_be_bytes());
        tfhd.extend_from_slice(&sample_dur.to_be_bytes());

        let mut trun = Vec::new();
        trun.extend_from_slice(&[0, 0, 0, 0x04]); // first_sample_flags present
        trun.extend_from_slice(&sample_count.to_be_bytes());
        trun.extend_from_slice(&first_flags.to_be_bytes());

        let mut traf_body = Vec::new();
        traf_body.extend_from_slice(&box_with(b"tfhd", &tfhd));
        traf_body.extend_from_slice(&box_with(b"trun", &trun));
        box_with(b"moof", &box_with(b"traf", &traf_body))
    }

    #[test]
    fn parses_moov_and_moof_keyframe_and_duration() {
        let moov = make_moov_with_video(1, 60000);
        let info = parse_moov_video_track(&moov).expect("video track info");
        assert_eq!(info, (1, 60000));

        let kf_moof = make_moof(1, 12, 1000, 0x0200_0000);
        let (is_kf, dur) = inspect_moof_fragment(&kf_moof, Some(info), 2.0);
        assert!(is_kf);
        assert!((dur - 0.2).abs() < 1e-4);

        let p_moof = make_moof(1, 12, 1000, 0x0101_0000);
        let (is_kf2, dur2) = inspect_moof_fragment(&p_moof, Some(info), 2.0);
        assert!(!is_kf2);
        assert!((dur2 - 0.2).abs() < 1e-4);
    }

    #[test]
    fn evict_always_keeps_keyframe_at_front() {
        let mut hub = Fmp4StreamHub::new(true, 2, 64);
        hub.init_segment = make_moov_with_video(1, 60000);
        hub.video_track_info = parse_moov_video_track(&hub.init_segment);
        let rt = SharedRuntime::new();

        // Push 20 x 0.2s fragments = 4.0s, keyframes at idx 0 and 10 (every 2.0s)
        for i in 0..20 {
            let flags = if i % 10 == 0 {
                0x0200_0000
            } else {
                0x0101_0000
            };
            let moof = make_moof(1, 12, 1000, flags);
            let mdat = vec![0u8; 64];
            hub.push_fragment(moof, mdat, 0.2, &rt);
        }

        assert!(hub.replay_fragments.front().unwrap().is_keyframe);
        // Should have evicted GOP #0 (10 fragments) and kept GOP #1 (10 fragments = 2.0s)
        assert_eq!(hub.replay_fragments.len(), 10);
        assert!((hub.replay_total_secs - 2.0).abs() < 1e-3);
    }

    #[test]
    fn pending_replay_save_waits_for_next_fragment() {
        let mut hub = Fmp4StreamHub::new(true, 30, 64);
        let moov = make_moov_with_video(1, 60000);
        hub.push_init_box(b"moov", &moov);
        let rt = SharedRuntime::new();

        // Initial keyframe fragment
        assert!(hub
            .push_fragment(make_moof(1, 12, 1000, 0x0200_0000), vec![0u8; 32], 0.2, &rt)
            .is_none());

        hub.request_replay_save(
            ".".to_string(),
            ContainerFormat::Mp4,
            vec!["Track 1".to_string()],
            false,
        )
        .unwrap();

        // Next non-keyframe fragment triggers snapshot containing BOTH fragments (0.4s)!
        let snap = hub
            .push_fragment(make_moof(1, 12, 1000, 0x0101_0000), vec![0u8; 32], 0.2, &rt)
            .expect("snapshot must fire on next fragment");
        assert_eq!(snap.fragments.len(), 2);
        assert!((snap.buffered_secs - 0.4).abs() < 1e-3);
    }

    #[test]
    fn reserved_moov_size_handles_sub_gop_fragments() {
        assert_eq!(estimate_reserved_moov_size(0, 1000), None);
        assert_eq!(estimate_reserved_moov_size(1000, 0), None);
        let est = estimate_reserved_moov_size(2000, 20000).unwrap();
        assert_eq!(est, 2000 + 30000 + 16384);
    }
}
