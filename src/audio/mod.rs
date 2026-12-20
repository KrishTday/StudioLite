pub mod devices;
pub mod wasapi_capture;

use crate::config::{AppConfig, AudioSourceConfig, AudioSourceKind, NUM_AUDIO_TRACKS};
use crate::state::{AudioMeterLevel, SharedRuntime};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use wasapi_capture::WasapiCaptureSession;

struct ActiveAudioSource {
    session: WasapiCaptureSession,
    kind_sig: AudioSourceKind,
    gate_gain: f32,
    peak_hold_l: f32,
    peak_hold_r: f32,
    was_silent: bool,
    last_reported_alive: bool,
}

struct MixerInner {
    sources: HashMap<String, ActiveAudioSource>,
    cached_cfg: Vec<AudioSourceConfig>,
    active_track_mask: u8,
    cached_rev: u64,
    scratch_buf: Vec<f32>,
}

pub struct AudioMixerEngine {
    config: Arc<RwLock<AppConfig>>,
    runtime: Arc<SharedRuntime>,
    inner: Mutex<MixerInner>,
}

impl AudioMixerEngine {
    pub fn new(config: Arc<RwLock<AppConfig>>, runtime: Arc<SharedRuntime>) -> Arc<Self> {
        let engine = Arc::new(Self {
            config,
            runtime,
            inner: Mutex::new(MixerInner {
                sources: HashMap::new(),
                cached_cfg: Vec::new(),
                active_track_mask: 0x01,
                cached_rev: 0,
                scratch_buf: Vec::with_capacity(4096),
            }),
        });
        engine.sync_sources();
        engine
    }

    pub fn sync_sources(&self) {
        let rev = self.runtime.config_revision.load(Ordering::Relaxed);
        let (configured, track_mask) = {
            let cfg = self.config.read();
            let mut mask = 0u8;
            for t in cfg.active_audio_tracks() {
                if t < NUM_AUDIO_TRACKS {
                    mask |= 1u8 << t;
                }
            }
            (cfg.audio_sources.clone(), mask)
        };
        let mut inner = self.inner.lock();
        sync_inner(
            &mut inner,
            configured,
            track_mask,
            rev,
            &self.runtime.audio_active,
            &self.runtime.audio_wake,
        );
    }

    /// Mix `stereo_frames` stereo f32 samples (48 kHz), overwriting caller-provided reusable track buffers
    /// (when `out_tracks` is `Some`) and updating live stereo peak/RMS meters when the UI is visible.
    pub fn mix_tracks_into(
        &self,
        stereo_frames: usize,
        out_tracks: Option<&mut [Vec<f32>; NUM_AUDIO_TRACKS]>,
    ) {
        self.mix_inner(stereo_frames, out_tracks, None, false);
    }

    /// Mix `stereo_frames` stereo f32 samples directly appended onto caller's batch buffers (zero intermediate copy,
    /// only touches tracks in `track_mask` matching the active FFmpeg pipes!).
    pub fn mix_tracks_append_into(
        &self,
        stereo_frames: usize,
        track_mask: u8,
        out_tracks: &mut [Vec<f32>; NUM_AUDIO_TRACKS],
    ) {
        self.mix_inner(stereo_frames, Some(out_tracks), Some(track_mask), true);
    }

    fn mix_inner(
        &self,
        stereo_frames: usize,
        mut out_tracks: Option<&mut [Vec<f32>; NUM_AUDIO_TRACKS]>,
        override_track_mask: Option<u8>,
        append: bool,
    ) {
        let rev = self.runtime.config_revision.load(Ordering::Relaxed);
        let ui_visible = self.runtime.ui_visible.load(Ordering::Relaxed);
        let floats_needed = stereo_frames * 2;
        let produce_tracks = out_tracks.is_some();
        let mut inner = self.inner.lock();

        if inner.cached_rev != rev {
            let (configured, track_mask) = {
                let cfg = self.config.read();
                let mut mask = 0u8;
                for t in cfg.active_audio_tracks() {
                    if t < NUM_AUDIO_TRACKS {
                        mask |= 1u8 << t;
                    }
                }
                (cfg.audio_sources.clone(), mask)
            };
            sync_inner(
                &mut inner,
                configured,
                track_mask,
                rev,
                &self.runtime.audio_active,
                &self.runtime.audio_wake,
            );
        }

        let active_track_mask = override_track_mask.unwrap_or(inner.active_track_mask);
        let mut track_base = [0usize; NUM_AUDIO_TRACKS];
        if let Some(ref mut tracks) = out_tracks {
            for (t_idx, t) in tracks.iter_mut().enumerate() {
                if (active_track_mask & (1u8 << t_idx)) == 0 {
                    if !append {
                        t.clear();
                    }
                    continue;
                }
                if append {
                    let base = t.len();
                    track_base[t_idx] = base;
                    t.resize(base + floats_needed, 0.0);
                } else {
                    t.clear();
                    t.resize(floats_needed, 0.0);
                }
            }
        }

        // Reuse scratch buffer with zero per-frame allocations
        if inner.scratch_buf.len() < floats_needed {
            inner.scratch_buf.resize(floats_needed, 0.0);
        }
        let MixerInner {
            ref mut sources,
            ref cached_cfg,
            ref mut scratch_buf,
            ..
        } = *inner;

        // Zero-lock idle fast-path: if not encoding and every audio source is already settled silent
        // with empty ring and unchanged alive status, skip acquiring `audio_meters.write()` completely!
        if !produce_tracks && !cached_cfg.is_empty() {
            let all_settled_silent = cached_cfg.iter().all(|c| {
                sources.get(&c.id).is_some_and(|e| {
                    e.was_silent
                        && e.peak_hold_l <= -59.9
                        && e.peak_hold_r <= -59.9
                        && e.last_reported_alive == e.session.is_alive()
                        && e.session.ring_len.load(Ordering::Acquire) == 0
                })
            });
            if all_settled_silent {
                self.runtime
                    .has_audible_signal
                    .store(false, Ordering::Relaxed);
                return;
            }
        }

        let buf = &mut scratch_buf[..floats_needed];
        let mut any_audible = false;
        let mut track_has_audio = [false; NUM_AUDIO_TRACKS];
        // Upper bound on per-track peak amplitude via triangle inequality (|a+b| <= |a|+|b|):
        // skips the entire soft-clipper scan when mathematically guaranteed <= 0.95 (bit-exact!).
        let mut track_peak_bound = [0.0f32; NUM_AUDIO_TRACKS];

        // Skip acquiring `audio_meters.write()` completely when UI is minimized/hidden!
        let mut meters = if ui_visible {
            let mut m = self.runtime.audio_meters.write();
            if m.len() != cached_cfg.len() {
                m.retain(|id, _| cached_cfg.iter().any(|c| c.id == *id));
            }
            Some(m)
        } else {
            None
        };

        for cfg_src in cached_cfg {
            let Some(entry) = sources.get_mut(&cfg_src.id) else {
                continue;
            };

            let effectively_muted = cfg_src.muted || cfg_src.volume_db <= -59.5;

            // Fast-path for muted sources: keep WASAPI ring drained without copying into `buf`,
            // skipping the 1600-sample peak/RMS scan, sqrt(), and 4x log10() completely!
            if effectively_muted {
                if entry.session.ring_len.load(Ordering::Acquire) > 0 {
                    let mut q = entry.session.ring.lock();
                    let max_backlog = 7_200 * 2;
                    if q.len() > max_backlog {
                        let drop_n = q.len() - (floats_needed * 2).max(1920);
                        q.drain(..drop_n);
                    }
                    let drain_n = q.len().min(floats_needed);
                    if drain_n > 0 {
                        q.drain(..drain_n);
                    }
                    entry.session.ring_len.store(q.len(), Ordering::Release);
                }
                if ui_visible {
                    let is_alive = entry.session.is_alive();
                    let decay = if produce_tracks { 0.4 } else { 0.8 };
                    entry.peak_hold_l = (entry.peak_hold_l - decay).max(-60.0);
                    entry.peak_hold_r = (entry.peak_hold_r - decay).max(-60.0);
                    entry.was_silent = true;
                    entry.last_reported_alive = is_alive;
                    if entry.peak_hold_l > -59.0 || entry.peak_hold_r > -59.0 {
                        any_audible = true;
                    }
                    let level = AudioMeterLevel {
                        peak_l_db: -60.0,
                        peak_r_db: -60.0,
                        rms_l_db: -60.0,
                        rms_r_db: -60.0,
                        peak_hold_l_db: entry.peak_hold_l,
                        peak_hold_r_db: entry.peak_hold_r,
                        active: is_alive,
                    };
                    if let Some(ref mut m_map) = meters {
                        if let Some(existing) = m_map.get_mut(&cfg_src.id) {
                            *existing = level;
                        } else {
                            m_map.insert(cfg_src.id.clone(), level);
                        }
                    }
                }
                continue;
            }

            let avail = if entry.session.ring_len.load(Ordering::Acquire) == 0 {
                0
            } else {
                let mut q = entry.session.ring.lock();
                let max_backlog = 7_200 * 2;
                if q.len() > max_backlog {
                    let drop_n = q.len() - (floats_needed * 2).max(1920);
                    q.drain(..drop_n);
                }
                let avail = q.len().min(floats_needed);
                if avail > 0 {
                    // Contiguous memcpy from VecDeque slices instead of per-sample drain iteration
                    let (s1, s2) = q.as_slices();
                    let n1 = s1.len().min(avail);
                    buf[..n1].copy_from_slice(&s1[..n1]);
                    if n1 < avail {
                        buf[n1..avail].copy_from_slice(&s2[..avail - n1]);
                    }
                    q.drain(..avail);
                }
                entry.session.ring_len.store(q.len(), Ordering::Release);
                avail
            };

            // Fast-path when minimized/hidden during recording: skip VU meters, log10, sqrt, and zero-fill!
            if !ui_visible {
                if !produce_tracks || avail == 0 || cfg_src.muted || cfg_src.volume_db <= -59.5 {
                    continue;
                }
                let mut raw_peak = 0.0f32;
                let (gain, source_peak) = if cfg_src.noise_gate_enabled {
                    for &s in &buf[..avail] {
                        raw_peak = raw_peak.max(s.abs());
                    }
                    let target = if linear_to_db(raw_peak) >= cfg_src.noise_gate_threshold_db {
                        1.0
                    } else {
                        0.0
                    };
                    let coeff = if target > entry.gate_gain { 0.45 } else { 0.12 };
                    entry.gate_gain += (target - entry.gate_gain) * coeff;
                    let g = if raw_peak <= 1e-6 {
                        0.0
                    } else {
                        db_to_linear(cfg_src.volume_db) * entry.gate_gain
                    };
                    (g, raw_peak * g)
                } else {
                    entry.gate_gain = 1.0;
                    let g = db_to_linear(cfg_src.volume_db);
                    // Track conservative peak bound (1.0 * g) without an extra scan when gate is off
                    (g, g)
                };

                if gain > 0.0 {
                    if let Some(ref mut tracks) = out_tracks {
                        let active_slice = &buf[..avail];
                        for (t_idx, enabled) in cfg_src.tracks.iter().enumerate() {
                            if *enabled && (active_track_mask & (1u8 << t_idx)) != 0 {
                                let first_writer = !track_has_audio[t_idx];
                                track_has_audio[t_idx] = true;
                                track_peak_bound[t_idx] += source_peak;
                                let base = track_base[t_idx];
                                let dst = &mut tracks[t_idx][base..base + avail];
                                if (gain - 1.0).abs() < 1e-5 {
                                    if first_writer {
                                        dst.copy_from_slice(active_slice);
                                    } else {
                                        for (d, &s) in dst.iter_mut().zip(active_slice.iter()) {
                                            *d += s;
                                        }
                                    }
                                } else if first_writer {
                                    for (d, &s) in dst.iter_mut().zip(active_slice.iter()) {
                                        *d = s * gain;
                                    }
                                } else {
                                    for (d, &s) in dst.iter_mut().zip(active_slice.iter()) {
                                        *d += s * gain;
                                    }
                                }
                            }
                        }
                    }
                }
                continue;
            }

            // Fast-path skip silent empty idle sources (0 fill, 0 peak scan, 0 log10, 0 meter overwrite!)
            let is_alive = entry.session.is_alive();
            if !produce_tracks
                && avail == 0
                && entry.was_silent
                && entry.peak_hold_l <= -59.9
                && entry.peak_hold_r <= -59.9
            {
                entry.last_reported_alive = is_alive;
                if let Some(ref mut m_map) = meters {
                    if let Some(m) = m_map.get_mut(&cfg_src.id) {
                        m.active = is_alive;
                    } else {
                        m_map.insert(
                            cfg_src.id.clone(),
                            AudioMeterLevel {
                                peak_l_db: -60.0,
                                peak_r_db: -60.0,
                                rms_l_db: -60.0,
                                rms_r_db: -60.0,
                                peak_hold_l_db: -60.0,
                                peak_hold_r_db: -60.0,
                                active: is_alive,
                            },
                        );
                    }
                }
                continue;
            }

            // Single-pass bounds-check-free stereo peak & RMS scan (cuts memory traffic in half!)
            let active_frames = (avail / 2).min(stereo_frames);
            let mut raw_peak_l = 0.0f32;
            let mut raw_peak_r = 0.0f32;
            let mut raw_sq_l = 0.0f32;
            let mut raw_sq_r = 0.0f32;
            for pair in buf[..active_frames * 2].chunks_exact(2) {
                let l = pair[0];
                let r = pair[1];
                raw_peak_l = raw_peak_l.max(l.abs());
                raw_peak_r = raw_peak_r.max(r.abs());
                raw_sq_l += l * l;
                raw_sq_r += r * r;
            }
            let raw_peak = raw_peak_l.max(raw_peak_r);

            if cfg_src.noise_gate_enabled {
                let raw_peak_db = linear_to_db(raw_peak);
                let target = if raw_peak_db >= cfg_src.noise_gate_threshold_db {
                    1.0
                } else {
                    0.0
                };
                let coeff = if target > entry.gate_gain { 0.45 } else { 0.12 };
                entry.gate_gain += (target - entry.gate_gain) * coeff;
            } else {
                entry.gate_gain = 1.0;
            }

            let gain = if cfg_src.muted || cfg_src.volume_db <= -59.5 {
                0.0
            } else {
                db_to_linear(cfg_src.volume_db) * entry.gate_gain
            };

            let (peak_l, peak_r, sq_l, sq_r) = if gain > 0.0 && raw_peak > 1e-6 {
                let g2 = gain * gain;
                (
                    raw_peak_l * gain,
                    raw_peak_r * gain,
                    raw_sq_l * g2,
                    raw_sq_r * g2,
                )
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };

            let n_f = stereo_frames.max(1) as f32;
            let peak_l_db = linear_to_db(peak_l);
            let peak_r_db = linear_to_db(peak_r);
            let rms_l_db = linear_to_db((sq_l / n_f).sqrt());
            let rms_r_db = linear_to_db((sq_r / n_f).sqrt());

            let decay = if produce_tracks { 0.4 } else { 0.8 };
            entry.peak_hold_l = peak_l_db.max(entry.peak_hold_l - decay).max(-60.0);
            entry.peak_hold_r = peak_r_db.max(entry.peak_hold_r - decay).max(-60.0);
            entry.was_silent = raw_peak <= 1e-6;

            if entry.peak_hold_l > -59.0 || entry.peak_hold_r > -59.0 {
                any_audible = true;
            }

            let level = AudioMeterLevel {
                peak_l_db,
                peak_r_db,
                rms_l_db,
                rms_r_db,
                peak_hold_l_db: entry.peak_hold_l,
                peak_hold_r_db: entry.peak_hold_r,
                active: is_alive,
            };
            entry.last_reported_alive = is_alive;
            if let Some(ref mut m_map) = meters {
                // In-place update avoids 120+ String heap allocations/sec!
                if let Some(existing) = m_map.get_mut(&cfg_src.id) {
                    *existing = level;
                } else {
                    m_map.insert(cfg_src.id.clone(), level);
                }
            }

            if let Some(ref mut tracks) = out_tracks {
                if gain > 0.0 && raw_peak > 1e-6 && avail > 0 {
                    let active_slice = &buf[..avail];
                    let source_peak = peak_l.max(peak_r);
                    let unity_gain = (gain - 1.0).abs() < 1e-5;
                    for (t_idx, enabled) in cfg_src.tracks.iter().enumerate() {
                        if *enabled && (active_track_mask & (1u8 << t_idx)) != 0 {
                            let first_writer = !track_has_audio[t_idx];
                            track_has_audio[t_idx] = true;
                            track_peak_bound[t_idx] += source_peak;
                            let base = track_base[t_idx];
                            let dst = &mut tracks[t_idx][base..base + avail];
                            if unity_gain {
                                if first_writer {
                                    dst.copy_from_slice(active_slice);
                                } else {
                                    for (d, &s) in dst.iter_mut().zip(active_slice.iter()) {
                                        *d += s;
                                    }
                                }
                            } else if first_writer {
                                for (d, &s) in dst.iter_mut().zip(active_slice.iter()) {
                                    *d = s * gain;
                                }
                            } else {
                                for (d, &s) in dst.iter_mut().zip(active_slice.iter()) {
                                    *d += s * gain;
                                }
                            }
                        }
                    }
                }
            }
        }
        drop(meters);

        if ui_visible {
            self.runtime
                .has_audible_signal
                .store(any_audible, Ordering::Relaxed);
        }

        if let Some(tracks) = out_tracks {
            for (t_idx, track) in tracks.iter_mut().enumerate() {
                if !track_has_audio[t_idx] || track_peak_bound[t_idx] <= 0.95 {
                    continue;
                }
                let base = track_base[t_idx];
                for s in &mut track[base..] {
                    if s.abs() > 0.95 {
                        *s = s.tanh();
                    }
                }
            }
        }
    }

    /// Trim any stale pre-recording backlog (>16ms) from WASAPI capture rings right before encoding
    /// starts so video Frame 0 and audio Sample 0 stay tightly synchronized.
    pub fn flush_rings(&self) {
        let inner = self.inner.lock();
        // Keep at most 1 frame (~16.7ms = 800 stereo frames = 1600 f32s) of fresh live audio
        const MAX_KEEP_FLOATS: usize = 1600;
        for active in inner.sources.values() {
            if active.session.ring_len.load(Ordering::Acquire) <= MAX_KEEP_FLOATS {
                continue;
            }
            let mut ring = active.session.ring.lock();
            if ring.len() > MAX_KEEP_FLOATS {
                let excess = ring.len() - MAX_KEEP_FLOATS;
                let excess_even = excess & !1;
                ring.drain(..excess_even);
                active.session.ring_len.store(ring.len(), Ordering::Release);
            }
        }
    }

    pub fn stop_all(&self) {
        self.inner.lock().sources.clear();
    }
}

fn sync_inner(
    inner: &mut MixerInner,
    configured: Vec<AudioSourceConfig>,
    active_track_mask: u8,
    rev: u64,
    audio_active: &Arc<AtomicBool>,
    audio_wake: &Arc<(Mutex<u64>, Condvar)>,
) {
    let wanted: HashSet<&str> = configured.iter().map(|s| s.id.as_str()).collect();
    inner.sources.retain(|id, _| wanted.contains(id.as_str()));

    for src in &configured {
        let needs_restart = match inner.sources.get(&src.id) {
            None => true,
            Some(entry) => entry.kind_sig != src.kind || !entry.session.is_alive(),
        };
        if needs_restart {
            inner.sources.remove(&src.id);
            let session = WasapiCaptureSession::start(
                src.kind.clone(),
                audio_active.clone(),
                audio_wake.clone(),
            );
            inner.sources.insert(
                src.id.clone(),
                ActiveAudioSource {
                    session,
                    kind_sig: src.kind.clone(),
                    gate_gain: 1.0,
                    peak_hold_l: -60.0,
                    peak_hold_r: -60.0,
                    was_silent: true,
                    last_reported_alive: false,
                },
            );
        }
    }

    inner.cached_cfg = configured;
    inner.active_track_mask = active_track_mask;
    inner.cached_rev = rev;
}

#[inline]
pub fn db_to_linear(db: f32) -> f32 {
    if db.abs() < 1e-4 {
        1.0
    } else {
        10.0f32.powf(db / 20.0)
    }
}

pub fn linear_to_db(val: f32) -> f32 {
    if val <= 1e-6 {
        -60.0
    } else {
        (20.0 * val.log10()).clamp(-60.0, 6.0)
    }
}
