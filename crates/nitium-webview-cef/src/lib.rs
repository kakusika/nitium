//! CEF (Chromium Embedded Framework) browser engine backend for Nitium,
//! powered by `welding` off-screen rendering into `wgpu` 30 textures.
//!
//! On Linux, CEF runs out-of-process (`nitium --cef-host <fd>`) over an anonymous Unix
//! socket with `SCM_RIGHTS` `memfd` frame passing so CEF never blocks Slint's main thread.

mod adblock;
mod blit;
#[cfg(not(target_os = "linux"))]
mod browser;
#[cfg(target_os = "linux")]
mod client;
mod clipboard;
mod controls;
mod diagnostics;
mod engine_core;
#[cfg(target_os = "linux")]
mod host;
mod input;
mod ipc;
mod scripts;

use std::path::{Path, PathBuf};

use welding::{CefRuntime, CefSandboxMode};

#[cfg(not(target_os = "linux"))]
pub use browser::CefBrowser;
#[cfg(target_os = "linux")]
pub use client::CefBrowser;

/// Resolves the directory containing the CEF runtime binaries (`libcef.so`, `icudtl.dat`, etc.).
///
/// Search order:
/// 1. `CEF_PATH` environment variable
/// 2. `<cwd>/.cache/cef` (repository-local cache)
/// 3. Directory of the current executable (if `libcef.so` / `libcef.dll` sits next to it)
/// 4. `$HOME/.cache/tauri-cef` (`cef-rs` / `download-cef` default cache)
pub fn resolve_cef_path() -> Result<PathBuf, String> {
    if let Ok(path) = std::env::var("CEF_PATH") {
        let p = PathBuf::from(&path);
        if let Some(found) = find_cef_dir(&p) {
            return Ok(found);
        }
        return Err(format!(
            "CEF_PATH is set to `{path}`, but CEF binaries were not found there"
        ));
    }

    if let Ok(cwd) = std::env::current_dir() {
        let local = cwd.join(".cache").join("cef");
        if let Some(found) = find_cef_dir(&local) {
            return Ok(found);
        }
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && let Some(found) = find_cef_dir(dir)
    {
        return Ok(found);
    }

    if let Ok(home) = std::env::var("HOME") {
        let default_cache = PathBuf::from(home).join(".cache").join("tauri-cef");
        if let Some(found) = find_cef_dir(&default_cache) {
            return Ok(found);
        }
    }

    Err(
        "CEF binaries not found. Place them in `.cache/cef` or set `CEF_PATH` to the CEF directory."
            .to_string(),
    )
}

/// Checks `root` directly, and if it is a `download-cef` cache root (e.g.
/// `.cache/cef/<version>/cef_linux_x86_64`), searches up to 2 levels down.
fn find_cef_dir(root: &Path) -> Option<PathBuf> {
    if is_cef_dir(root) {
        return Some(root.to_path_buf());
    }
    let entries = std::fs::read_dir(root).ok()?;
    let mut subdirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    // Prefer newest version directory when multiple exist.
    subdirs.sort();
    subdirs.reverse();
    for dir in subdirs {
        if is_cef_dir(&dir) {
            return Some(dir);
        }
        if let Ok(inner) = std::fs::read_dir(&dir) {
            for child in inner.filter_map(|e| e.ok().map(|e| e.path())) {
                if child.is_dir() && is_cef_dir(&child) {
                    return Some(child);
                }
            }
        }
    }
    None
}

fn is_cef_dir(dir: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        dir.join("libcef.so").is_file()
    }
    #[cfg(target_os = "windows")]
    {
        dir.join("libcef.dll").is_file()
    }
    #[cfg(target_os = "macos")]
    {
        dir.join("Chromium Embedded Framework.framework").is_dir()
    }
}

/// Returns the CEF sandbox policy. Defaults to `Sandboxed`; set `NITIUM_CEF_UNSANDBOXED=1`
/// only when debugging environments where user namespaces / setuid sandbox are unavailable.
pub(crate) fn resolve_sandbox_mode() -> CefSandboxMode {
    if std::env::var("NITIUM_CEF_UNSANDBOXED")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        CefSandboxMode::UnsandboxedTrustedContent
    } else {
        CefSandboxMode::Sandboxed
    }
}

/// Builds a Slint `WGPUConfiguration` with Linux Vulkan DMA-BUF extensions enabled so
/// zero-copy GPU frames from `--cef-host` can be imported directly into `wgpu`.
/// Falls back to `Automatic` if DMA-BUF device creation is unavailable or `NITIUM_CEF_TRANSFER=cpu`.
pub fn wgpu_configuration() -> slint::wgpu_30::WGPUConfiguration {
    #[cfg(target_os = "linux")]
    {
        if std::env::var("NITIUM_CEF_TRANSFER").ok().as_deref() != Some("cpu") {
            match try_build_linux_dmabuf_wgpu() {
                Ok(cfg) => return cfg,
                Err(err) => {
                    eprintln!("nitium-webview-cef: DMA-BUF wgpu device unavailable ({err}); using automatic");
                }
            }
        }
    }
    slint::wgpu_30::WGPUConfiguration::Automatic(Default::default())
}

#[cfg(target_os = "linux")]
fn try_build_linux_dmabuf_wgpu() -> Result<slint::wgpu_30::WGPUConfiguration, String> {
    use welding::wgpu;

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = smol::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        ..Default::default()
    }))
    .map_err(|err| format!("no Vulkan adapter: {err}"))?;

    let (device, queue) =
        welding::build_dmabuf_capable_device(&adapter, &wgpu::DeviceDescriptor::default())
            .map_err(|err| format!("build_dmabuf_capable_device failed: {err}"))?;

    Ok(slint::wgpu_30::WGPUConfiguration::Manual {
        instance,
        adapter,
        device,
        queue,
    })
}

/// Must be called as the very first step in `main()` before Slint, `winit`, `wgpu`, or any
/// background threads start.
///
/// - On Linux: handles `--cef-host <fd>` (the dedicated out-of-process CEF host) and CEF's
///   own `--type=...` subprocesses. Normal UI launches return `Ok(None)` without loading
///   `libcef.so` at all.
/// - On other platforms: probes `CefRuntime::execute_process_from`.
pub fn try_run_subprocess() -> Result<Option<i32>, String> {
    #[cfg(target_os = "linux")]
    {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(String::as_str) == Some("--cef-host")
            && let Some(fd_str) = args.get(2)
        {
            let fd: std::os::fd::RawFd = fd_str
                .parse()
                .map_err(|_| format!("invalid --cef-host fd `{fd_str}`"))?;
            return Ok(Some(host::run_cef_host(fd)));
        }

        // Only probe CEF subprocesses when Chromium actually spawned us with `--type=`.
        if !args.iter().any(|a| a.starts_with("--type=")) {
            return Ok(None);
        }
    }

    let cef_path = resolve_cef_path()?;
    let sandbox = resolve_sandbox_mode();
    CefRuntime::execute_process_from(&cef_path, sandbox)
        .map_err(|err| format!("CEF subprocess probe failed: {err}"))
}
