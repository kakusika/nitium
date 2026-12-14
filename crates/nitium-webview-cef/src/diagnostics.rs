//! Optional frame-rate diagnostics enabled via `NITIUM_CEF_FPS`.

use std::time::{Duration, Instant};

pub(crate) struct FpsMeter {
    enabled: bool,
    window_start: Instant,
    last_frame_at: Option<Instant>,
    frames: u32,
    sum_dt_ms: f64,
    max_dt_ms: f64,
    sum_import_ms: f64,
    max_import_ms: f64,
}

impl FpsMeter {
    pub(crate) fn from_env() -> Self {
        Self {
            enabled: std::env::var_os("NITIUM_CEF_FPS").is_some(),
            window_start: Instant::now(),
            last_frame_at: None,
            frames: 0,
            sum_dt_ms: 0.0,
            max_dt_ms: 0.0,
            sum_import_ms: 0.0,
            max_import_ms: 0.0,
        }
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn record(&mut self, width: u32, height: u32, import_ms: f64) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        if let Some(prev) = self.last_frame_at {
            let dt = now.duration_since(prev).as_secs_f64() * 1000.0;
            self.sum_dt_ms += dt;
            if dt > self.max_dt_ms {
                self.max_dt_ms = dt;
            }
        }
        self.last_frame_at = Some(now);
        self.frames += 1;
        self.sum_import_ms += import_ms;
        if import_ms > self.max_import_ms {
            self.max_import_ms = import_ms;
        }

        let elapsed = now.duration_since(self.window_start);
        if elapsed >= Duration::from_secs(1) {
            let fps = f64::from(self.frames) / elapsed.as_secs_f64();
            let avg_ms = if self.frames > 1 {
                self.sum_dt_ms / f64::from(self.frames - 1)
            } else {
                0.0
            };
            let imp_avg = self.sum_import_ms / f64::from(self.frames);
            eprintln!(
                "[cef-fps] {fps:.1} fps (frames={}, avg={avg_ms:.1}ms, max={:.1}ms, import_avg={imp_avg:.2}ms, import_max={:.2}ms, size={width}x{height})",
                self.frames, self.max_dt_ms, self.max_import_ms
            );
            self.window_start = now;
            self.frames = 0;
            self.sum_dt_ms = 0.0;
            self.max_dt_ms = 0.0;
            self.sum_import_ms = 0.0;
            self.max_import_ms = 0.0;
        }
    }
}
