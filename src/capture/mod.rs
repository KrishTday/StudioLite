pub mod enumerate;
pub mod wgc;

use crate::config::{SourceConfig, SourceKind};
use crate::state::{CapturedFrame, SourceFrame};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wgc::{FrameWakeup, WgcSession, WgcTarget};

static STATIC_FRAME_SEQ: AtomicU64 = AtomicU64::new(1);

enum ActiveSource {
    Wgc {
        session: WgcSession,
        config_sig: SourceKind,
    },
    Static {
        frame: SourceFrame,
        config_sig: SourceKind,
    },
    RetryLater {
        config_sig: SourceKind,
        next_retry: Instant,
    },
}

pub struct CaptureManager {
    sources: HashMap<String, ActiveSource>,
    fps_cap: Arc<AtomicU32>,
    frame_wakeup: Arc<FrameWakeup>,
}

impl CaptureManager {
    pub fn new(fps_cap: Arc<AtomicU32>) -> Self {
        Self {
            sources: HashMap::new(),
            fps_cap,
            frame_wakeup: Arc::new(FrameWakeup::new()),
        }
    }

    #[inline]
    pub fn wait_for_frame_until<F: FnMut() -> bool>(&self, deadline: Instant, pred: F) -> bool {
        self.frame_wakeup.wait_until(deadline, pred)
    }

    /// Notifies all active WGC sessions to immediately update their WinRT `MinUpdateInterval`
    /// whenever capture cadence switches (idle paused <-> idle preview <-> active recording).
    pub fn notify_cap_changed(&self) {
        for active in self.sources.values() {
            if let ActiveSource::Wgc { session, .. } = active {
                session.notify_cap_changed();
            }
        }
    }

    /// Synchronize active capture sessions to match the currently visible sources in the active scene.
    pub fn sync_sources(&mut self, visible_sources: &[SourceConfig]) {
        // Zero-allocation fast-path when all visible sources are already active and unchanged
        let visible_count = visible_sources.iter().filter(|s| s.visible).count();
        if self.sources.len() == visible_count
            && visible_sources.iter().filter(|s| s.visible).all(|src| {
                match self.sources.get(&src.id) {
                    Some(ActiveSource::Wgc {
                        session,
                        config_sig,
                    }) => config_sig == &src.kind && session.is_alive(),
                    Some(ActiveSource::Static { config_sig, .. }) => config_sig == &src.kind,
                    _ => false,
                }
            })
        {
            return;
        }

        let needed_ids: HashSet<&str> = visible_sources
            .iter()
            .filter(|s| s.visible)
            .map(|s| s.id.as_str())
            .collect();

        self.sources.retain(|id, _| needed_ids.contains(id.as_str()));

        let now = Instant::now();

        for src in visible_sources.iter().filter(|s| s.visible) {
            let needs_start = match self.sources.get(&src.id) {
                None => true,
                Some(ActiveSource::Wgc {
                    session,
                    config_sig,
                }) => config_sig != &src.kind || !session.is_alive(),
                Some(ActiveSource::Static { config_sig, .. }) => config_sig != &src.kind,
                Some(ActiveSource::RetryLater {
                    config_sig,
                    next_retry,
                }) => config_sig != &src.kind || now >= *next_retry,
            };

            if !needs_start {
                continue;
            }

            self.sources.remove(&src.id);

            match &src.kind {
                SourceKind::Display {
                    device_name,
                    capture_cursor,
                    ..
                } => {
                    if let Some(mon) = enumerate::find_monitor_by_device(device_name) {
                        match WgcSession::start(
                            WgcTarget::Monitor(mon.hmonitor),
                            *capture_cursor,
                            self.fps_cap.clone(),
                            self.frame_wakeup.clone(),
                        ) {
                            Ok(session) => {
                                log::info!(
                                    "Started WGC display capture: {} ({}x{})",
                                    mon.device_name,
                                    mon.width,
                                    mon.height
                                );
                                self.sources.insert(
                                    src.id.clone(),
                                    ActiveSource::Wgc {
                                        session,
                                        config_sig: src.kind.clone(),
                                    },
                                );
                            }
                            Err(e) => {
                                log::warn!("Failed to start display capture {}: {e:#}", device_name);
                                self.sources.insert(
                                    src.id.clone(),
                                    ActiveSource::RetryLater {
                                        config_sig: src.kind.clone(),
                                        next_retry: now + Duration::from_secs(2),
                                    },
                                );
                            }
                        }
                    } else {
                        self.sources.insert(
                            src.id.clone(),
                            ActiveSource::RetryLater {
                                config_sig: src.kind.clone(),
                                next_retry: now + Duration::from_secs(2),
                            },
                        );
                    }
                }
                SourceKind::Window {
                    title,
                    process_name,
                    capture_cursor,
                } => {
                    if let Some(win) = enumerate::find_window_by_match(title, process_name) {
                        match WgcSession::start(
                            WgcTarget::Window(win.hwnd),
                            *capture_cursor,
                            self.fps_cap.clone(),
                            self.frame_wakeup.clone(),
                        ) {
                            Ok(session) => {
                                log::info!(
                                    "Started WGC window capture: '{}' ({})",
                                    win.title,
                                    win.process_name
                                );
                                self.sources.insert(
                                    src.id.clone(),
                                    ActiveSource::Wgc {
                                        session,
                                        config_sig: src.kind.clone(),
                                    },
                                );
                            }
                            Err(e) => {
                                log::warn!("Failed to start window capture '{}': {e:#}", win.title);
                                self.sources.insert(
                                    src.id.clone(),
                                    ActiveSource::RetryLater {
                                        config_sig: src.kind.clone(),
                                        next_retry: now + Duration::from_secs(2),
                                    },
                                );
                            }
                        }
                    } else {
                        self.sources.insert(
                            src.id.clone(),
                            ActiveSource::RetryLater {
                                config_sig: src.kind.clone(),
                                next_retry: now + Duration::from_secs(2),
                            },
                        );
                    }
                }
                SourceKind::Image { path } => match load_image_as_bgra(path) {
                    Ok(frame) => {
                        self.sources.insert(
                            src.id.clone(),
                            ActiveSource::Static {
                                frame: SourceFrame::Cpu(frame),
                                config_sig: src.kind.clone(),
                            },
                        );
                    }
                    Err(e) => {
                        log::warn!("Failed to load image '{}': {e:#}", path);
                        self.sources.insert(
                            src.id.clone(),
                            ActiveSource::RetryLater {
                                config_sig: src.kind.clone(),
                                next_retry: now + Duration::from_secs(3),
                            },
                        );
                    }
                },
                SourceKind::Color { rgba } => {
                    let bgra = vec![rgba[2], rgba[1], rgba[0], rgba[3]];
                    let seq = STATIC_FRAME_SEQ.fetch_add(1, Ordering::Relaxed);
                    let frame = Arc::new(CapturedFrame::new(1, 1, bgra, seq));
                    self.sources.insert(
                        src.id.clone(),
                        ActiveSource::Static {
                            frame: SourceFrame::Cpu(frame),
                            config_sig: src.kind.clone(),
                        },
                    );
                }
            }
        }
    }

    #[inline]
    pub fn latest_seq(&self, source_id: &str) -> Option<u64> {
        match self.sources.get(source_id)? {
            ActiveSource::Wgc { session, .. } => {
                let s = session.latest_seq();
                if s > 0 {
                    Some(s)
                } else {
                    None
                }
            }
            ActiveSource::Static { frame, .. } => Some(frame.seq()),
            ActiveSource::RetryLater { .. } => None,
        }
    }

    pub fn get_frame(&self, source_id: &str) -> Option<SourceFrame> {
        match self.sources.get(source_id)? {
            ActiveSource::Wgc { session, .. } => session.latest_frame(),
            ActiveSource::Static { frame, .. } => Some(frame.clone()),
            ActiveSource::RetryLater { .. } => None,
        }
    }

    pub fn stop_all(&mut self) {
        self.sources.clear();
    }
}

fn load_image_as_bgra(path: &str) -> anyhow::Result<Arc<CapturedFrame>> {
    let img = image::open(path)?.to_rgba8();
    let (w, h) = img.dimensions();
    let mut bgra = img.into_raw();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let seq = STATIC_FRAME_SEQ.fetch_add(1, Ordering::Relaxed);
    Ok(Arc::new(CapturedFrame::new(w, h, bgra, seq)))
}
