//! Out-of-process CEF host (`nitium --cef-host <fd>`).
//!
//! Thin Linux Unix-socket + `SCM_RIGHTS` (`memfd` / DMA-BUF) transport adapter around
//! [`CefEngineCore`] so CEF pumping and `OnPaint` copies never block Slint's main thread.

use std::os::fd::{AsRawFd, RawFd};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use welding::NativeFrame;

use crate::engine_core::{CefEngineCore, CefEngineInit, EventSink};
use crate::ipc::{HostCommand, HostEvent, create_memfd_with_bytes, recv_msg, send_msg};

const ACTIVE_TICK: Duration = Duration::from_millis(1);
const IDLE_TICK: Duration = Duration::from_millis(16);
const ACTIVE_WINDOW: Duration = Duration::from_millis(250);

struct SocketSink {
    sock: RawFd,
}

impl SocketSink {
    fn emit_frame_shm(&self, window: u32, width: u32, height: u32, bgra: &[u8]) -> bool {
        match create_memfd_with_bytes(bgra) {
            Ok(memfd) => send_msg(
                self.sock,
                &HostEvent::FrameShm {
                    window,
                    width,
                    height,
                    byte_len: bgra.len(),
                },
                Some(memfd.as_raw_fd()),
            )
            .is_ok(),
            Err(err) => {
                eprintln!("nitium-cef-host: memfd creation failed: {err}");
                true
            }
        }
    }

    fn emit_frame_dmabuf(&self, window: u32, dmabuf: welding::native_frame::DmaBufImage) -> bool {
        let size = dmabuf.size();
        let drm_format = dmabuf.drm_format();
        let modifier = dmabuf.modifier();
        let is_rgba = matches!(
            dmabuf.format(),
            welding::wgpu::TextureFormat::Rgba8Unorm | welding::wgpu::TextureFormat::Rgba8UnormSrgb
        );
        let (buffers, planes) = dmabuf.into_owned_parts();
        let (Some(fd), Some(plane)) = (buffers.first(), planes.first()) else {
            return true;
        };
        send_msg(
            self.sock,
            &HostEvent::FrameDmaBuf {
                window,
                width: size.width,
                height: size.height,
                drm_format,
                modifier,
                stride: plane.stride(),
                offset: plane.offset(),
                byte_len: plane.size(),
                is_rgba,
            },
            Some(fd.as_raw_fd()),
        )
        .is_ok()
    }
}

impl EventSink for SocketSink {
    fn emit(&mut self, event: HostEvent) -> bool {
        send_msg(self.sock, &event, None).is_ok()
    }

    fn emit_frame(&mut self, window: u32, frame: NativeFrame) -> bool {
        match frame {
            NativeFrame::DmaBufImage(dmabuf) => self.emit_frame_dmabuf(window, dmabuf),
            NativeFrame::CpuBitmap(bmp) => {
                self.emit_frame_shm(window, bmp.size.width, bmp.size.height, &bmp.data)
            }
            _ => true,
        }
    }
}

/// Entry point for the `--cef-host <fd>` child process. Never returns normally; returns an
/// exit code to pass to `std::process::exit`.
pub(crate) fn run_cef_host(sock_fd: RawFd) -> i32 {
    // Ensure we exit automatically if the parent Slint UI process dies unexpectedly.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
    }

    let init = match recv_msg::<HostCommand>(sock_fd) {
        Ok((
            HostCommand::Init {
                width,
                height,
                scale_factor,
                frame_rate,
                dark_mode,
                profile_dir,
                adblock_dir,
                download_dir,
            },
            _,
        )) => CefEngineInit {
            width,
            height,
            scale_factor,
            frame_rate,
            dark_mode,
            profile_dir,
            adblock_dir,
            download_dir,
        },
        Ok(_) => {
            let _ = send_msg(
                sock_fd,
                &HostEvent::InitFailed {
                    message: "expected HostCommand::Init as first message".into(),
                },
                None,
            );
            return 1;
        }
        Err(err) => {
            eprintln!("nitium-cef-host: failed to read Init: {err}");
            return 1;
        }
    };

    let mut core = match CefEngineCore::initialize(init) {
        Ok(core) => core,
        Err(message) => {
            let _ = send_msg(sock_fd, &HostEvent::InitFailed { message }, None);
            return 1;
        }
    };

    if send_msg(sock_fd, &HostEvent::Ready, None).is_err() {
        return 0;
    }

    // Spawn a dedicated reader thread so CEF's pump loop never blocks on socket I/O.
    let (cmd_tx, cmd_rx) = mpsc::channel::<HostCommand>();
    std::thread::spawn(move || {
        loop {
            match recv_msg::<HostCommand>(sock_fd) {
                Ok((cmd, _)) => {
                    let is_shutdown = matches!(cmd, HostCommand::Shutdown);
                    if cmd_tx.send(cmd).is_err() || is_shutdown {
                        break;
                    }
                }
                Err(_) => {
                    let _ = cmd_tx.send(HostCommand::Shutdown);
                    break;
                }
            }
        }
    });

    let mut sink = SocketSink { sock: sock_fd };
    let mut last_activity = Instant::now();
    let mut last_resize_at = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let mut queued_cmd: Option<HostCommand> = None;
    let fps_diag = std::env::var_os("NITIUM_CEF_FPS").is_some();
    let mut diag_start = Instant::now();
    let mut diag_resizes: u32 = 0;
    let mut diag_frames: u32 = 0;
    let mut diag_ticks: u32 = 0;
    let mut diag_tick_sum_ms: f64 = 0.0;
    let mut diag_tick_max_ms: f64 = 0.0;

    'main: loop {
        // Drain pending commands, coalescing consecutive Resize commands to the latest one.
        let mut pending_resizes: std::collections::HashMap<u32, (u32, u32, f32)> =
            std::collections::HashMap::new();
        let mut got_command = false;
        let mut got_resize = false;
        let mut next_cmd = queued_cmd.take().or_else(|| cmd_rx.try_recv().ok());
        while let Some(cmd) = next_cmd {
            got_command = true;
            if let HostCommand::Resize {
                window,
                width,
                height,
                scale_factor,
            } = cmd
            {
                pending_resizes.insert(window, (width, height, scale_factor));
                next_cmd = cmd_rx.try_recv().ok();
                continue;
            }
            for (win, (w, h, s)) in pending_resizes.drain() {
                diag_resizes += 1;
                got_resize = true;
                core.handle_command(
                    HostCommand::Resize {
                        window: win,
                        width: w,
                        height: h,
                        scale_factor: s,
                    },
                    &mut sink,
                );
            }
            if !core.handle_command(cmd, &mut sink) {
                break 'main;
            }
            next_cmd = cmd_rx.try_recv().ok();
        }
        for (win, (w, h, s)) in pending_resizes.drain() {
            diag_resizes += 1;
            got_resize = true;
            core.handle_command(
                HostCommand::Resize {
                    window: win,
                    width: w,
                    height: h,
                    scale_factor: s,
                },
                &mut sink,
            );
        }

        // Temporarily boost Chromium's FrameSinkVideoCapturer ceiling during active window
        // resizing so compositor resize cadence doesn't drop ~1/3 of frames.
        let now = Instant::now();
        if got_resize {
            last_resize_at = now;
        }
        let base_rate = core.base_frame_rate();
        let target_rate = if now.duration_since(last_resize_at) < ACTIVE_WINDOW {
            (base_rate.saturating_mul(2)).clamp(60, 240)
        } else {
            base_rate
        };
        core.sync_active_frame_rate(target_rate);

        let tick_t0 = if fps_diag { Some(Instant::now()) } else { None };
        let (alive, emitted_frame) = core.tick(&mut sink);
        if let Some(t0) = tick_t0 {
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            diag_ticks += 1;
            diag_tick_sum_ms += ms;
            if ms > diag_tick_max_ms {
                diag_tick_max_ms = ms;
            }
            if emitted_frame.is_some() {
                diag_frames += 1;
            }
            let elapsed = diag_start.elapsed();
            if elapsed >= Duration::from_secs(1) && (diag_frames > 0 || diag_resizes > 0) {
                let secs = elapsed.as_secs_f64();
                eprintln!(
                    "[cef-host-fps] emitted={:.1} fps ({} frames, {} resizes, tick_avg={:.2}ms, tick_max={:.2}ms)",
                    f64::from(diag_frames) / secs,
                    diag_frames,
                    diag_resizes,
                    if diag_ticks > 0 {
                        diag_tick_sum_ms / f64::from(diag_ticks)
                    } else {
                        0.0
                    },
                    diag_tick_max_ms
                );
                diag_start = Instant::now();
                diag_resizes = 0;
                diag_frames = 0;
                diag_ticks = 0;
                diag_tick_sum_ms = 0.0;
                diag_tick_max_ms = 0.0;
            }
        }
        if !alive {
            break 'main;
        }
        if got_command || emitted_frame.is_some() {
            last_activity = Instant::now();
        }

        let wait = if last_activity.elapsed() < ACTIVE_WINDOW {
            ACTIVE_TICK
        } else {
            IDLE_TICK
        };
        match cmd_rx.recv_timeout(wait) {
            Ok(cmd) => queued_cmd = Some(cmd),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break 'main,
        }
    }

    core.shutdown();
    0
}
