use anyhow::{anyhow, Result};
use crossbeam_channel::{bounded, Sender, TrySendError};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_OUTBOUND,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
};

struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}

/// Pool of recycled `Vec<u8>` buffers returned after pipe writes finish (zero steady-state malloc/free).
pub type ByteBufferPool = Arc<Mutex<Vec<Vec<u8>>>>;

/// Asynchronous Windows Named Pipe writer backed by a dedicated writer thread,
/// bounded queue, and automatic buffer recycling pool.
pub struct NamedPipeWriter {
    pub pipe_path: String,
    tx: Option<Sender<Vec<u8>>>,
    pool: ByteBufferPool,
    connected: Arc<AtomicBool>,
    broken: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl NamedPipeWriter {
    pub fn create(
        pipe_name: &str,
        out_buffer_bytes: u32,
        queue_capacity: usize,
        max_pooled_buffers: usize,
    ) -> Result<Self> {
        let pipe_path = format!(r"\\.\pipe\{}", pipe_name);
        let wide = HSTRING::from(&pipe_path);

        let raw_handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_OUTBOUND,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                out_buffer_bytes,
                0,
                0,
                None,
            )
        };

        if raw_handle == INVALID_HANDLE_VALUE {
            return Err(anyhow!(
                "CreateNamedPipeW failed for {}: {:?}",
                pipe_path,
                std::io::Error::last_os_error()
            ));
        }

        let (tx, rx) = bounded::<Vec<u8>>(queue_capacity);
        let pool: ByteBufferPool = Arc::new(Mutex::new(Vec::with_capacity(max_pooled_buffers)));
        let connected = Arc::new(AtomicBool::new(false));
        let broken = Arc::new(AtomicBool::new(false));

        let pool_inner = pool.clone();
        let connected_inner = connected.clone();
        let broken_inner = broken.clone();
        let path_log = pipe_path.clone();
        let send_handle = SendHandle(raw_handle);

        let thread_handle = thread::Builder::new()
            .name(format!("pipe-{}", pipe_name))
            .spawn(move || {
                let sh = send_handle;
                let h = sh.0;
                unsafe {
                    let res = ConnectNamedPipe(h, None);
                    if let Err(e) = res {
                        let pipe_already_connected = windows_core::HRESULT::from_win32(535);
                        if e.code() != pipe_already_connected {
                            log::debug!("ConnectNamedPipe aborted for {}: {}", path_log, e);
                            broken_inner.store(true, Ordering::Relaxed);
                            let _ = CloseHandle(h);
                            return;
                        }
                    }
                    connected_inner.store(true, Ordering::Relaxed);

                    while let Ok(chunk) = rx.recv() {
                        let mut offset = 0usize;
                        let mut write_failed = false;
                        while offset < chunk.len() {
                            let mut written: u32 = 0;
                            if WriteFile(h, Some(&chunk[offset..]), Some(&mut written), None)
                                .is_err()
                            {
                                write_failed = true;
                                break;
                            }
                            if written == 0 {
                                write_failed = true;
                                break;
                            }
                            offset += written as usize;
                        }

                        // Recycle buffer back to pool so producer avoids heap alloc/page faults
                        if !write_failed && max_pooled_buffers > 0 && chunk.capacity() > 0 {
                            let mut p = pool_inner.lock();
                            if p.len() < max_pooled_buffers {
                                p.push(chunk);
                            }
                        }

                        if write_failed {
                            broken_inner.store(true, Ordering::Relaxed);
                            break;
                        }
                    }

                    let _ = FlushFileBuffers(h);
                    let _ = CloseHandle(h);
                }
            })?;

        Ok(Self {
            pipe_path,
            tx: Some(tx),
            pool,
            connected,
            broken,
            handle: Some(thread_handle),
        })
    }

    /// Borrow a pre-allocated buffer from the recycling pool, or allocate one if empty.
    pub fn acquire_buffer(&self, byte_len: usize) -> Vec<u8> {
        if let Some(mut buf) = self.pool.lock().pop() {
            buf.clear();
            // Avoid exponential doubling AND shed oversized keyframe-spike buffers cleanly
            if buf.capacity() > byte_len.saturating_mul(4).saturating_add(512 * 1024) {
                return Vec::with_capacity(byte_len);
            }
            if buf.capacity() < byte_len {
                buf.reserve_exact(byte_len);
            }
            buf
        } else {
            Vec::with_capacity(byte_len)
        }
    }

    pub fn pool(&self) -> ByteBufferPool {
        self.pool.clone()
    }

    /// Non-blocking enqueue; returns `false` if queue is full or pipe is broken (frame dropped).
    pub fn try_send(&self, data: Vec<u8>) -> bool {
        if self.broken.load(Ordering::Relaxed) {
            return false;
        }
        let Some(ref tx) = self.tx else {
            return false;
        };
        match tx.try_send(data) {
            Ok(()) => true,
            Err(TrySendError::Full(buf)) => {
                // Return dropped buffer to pool instead of freeing
                let mut p = self.pool.lock();
                if p.len() < 4 {
                    p.push(buf);
                }
                false
            }
            Err(TrySendError::Disconnected(_)) => {
                self.broken.store(true, Ordering::Relaxed);
                false
            }
        }
    }

    pub fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }

    pub fn close(mut self) {
        self.close_inner();
    }

    fn close_inner(&mut self) {
        self.tx.take();

        if !self.connected.load(Ordering::Relaxed) && !self.broken.load(Ordering::Relaxed) {
            let wide = HSTRING::from(&self.pipe_path);
            unsafe {
                if let Ok(dummy) = CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    GENERIC_READ.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                ) {
                    let _ = CloseHandle(dummy);
                }
            }
        }

        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.pool.lock().clear();
    }
}

impl Drop for NamedPipeWriter {
    fn drop(&mut self) {
        self.close_inner();
    }
}
