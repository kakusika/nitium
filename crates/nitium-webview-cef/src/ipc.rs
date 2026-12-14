//! IPC protocol and `SCM_RIGHTS` / `memfd` transport between the Nitium Slint UI process
//! and the out-of-process `--cef-host` process (Linux).
//!
//! Each message is framed as `[u32 little-endian payload length][JSON bytes]` and may carry
//! one attached file descriptor via `SCM_RIGHTS`:
//! - Phase 1: `memfd` shared-memory BGRA frame buffer (`HostEvent::FrameShm`)
//! - Phase 2: `DMA-BUF` GPU handle (`FrameDmaBuf`, zero-copy into `wgpu`)

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use nitium_core::controls::TabId;
use serde::{Deserialize, Serialize};
use welding::{
    EventModifiers, KeyEvent as CefKeyEvent, KeyEventKind, MouseAction, MouseButton, MouseEvent,
};

// -- Serializable input & control DTOs ----------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum IpcMouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum IpcMouseAction {
    Pressed,
    Released,
    Moved,
    WheelScrolled { delta_x: i32, delta_y: i32 },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum IpcKeyKind {
    RawKeyDown,
    KeyDown,
    KeyUp,
    Char,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub(crate) struct IpcModifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
    pub left_mouse_button: bool,
    pub middle_mouse_button: bool,
    pub right_mouse_button: bool,
}

impl From<EventModifiers> for IpcModifiers {
    fn from(m: EventModifiers) -> Self {
        Self {
            shift: m.shift,
            ctrl: m.ctrl,
            alt: m.alt,
            meta: m.meta,
            left_mouse_button: m.left_mouse_button,
            middle_mouse_button: m.middle_mouse_button,
            right_mouse_button: m.right_mouse_button,
        }
    }
}

impl From<IpcModifiers> for EventModifiers {
    fn from(m: IpcModifiers) -> Self {
        Self {
            shift: m.shift,
            ctrl: m.ctrl,
            alt: m.alt,
            meta: m.meta,
            left_mouse_button: m.left_mouse_button,
            middle_mouse_button: m.middle_mouse_button,
            right_mouse_button: m.right_mouse_button,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct IpcMouseEvent {
    pub x: i32,
    pub y: i32,
    pub button: IpcMouseButton,
    pub action: IpcMouseAction,
    pub modifiers: IpcModifiers,
}

impl From<MouseEvent> for IpcMouseEvent {
    fn from(e: MouseEvent) -> Self {
        Self {
            x: e.x,
            y: e.y,
            button: match e.button {
                MouseButton::Left => IpcMouseButton::Left,
                MouseButton::Middle => IpcMouseButton::Middle,
                MouseButton::Right => IpcMouseButton::Right,
            },
            action: match e.action {
                MouseAction::Pressed => IpcMouseAction::Pressed,
                MouseAction::Released => IpcMouseAction::Released,
                MouseAction::Moved => IpcMouseAction::Moved,
                MouseAction::WheelScrolled { delta_x, delta_y } => {
                    IpcMouseAction::WheelScrolled { delta_x, delta_y }
                }
            },
            modifiers: e.modifiers.into(),
        }
    }
}

impl From<IpcMouseEvent> for MouseEvent {
    fn from(e: IpcMouseEvent) -> Self {
        Self {
            x: e.x,
            y: e.y,
            button: match e.button {
                IpcMouseButton::Left => MouseButton::Left,
                IpcMouseButton::Middle => MouseButton::Middle,
                IpcMouseButton::Right => MouseButton::Right,
            },
            action: match e.action {
                IpcMouseAction::Pressed => MouseAction::Pressed,
                IpcMouseAction::Released => MouseAction::Released,
                IpcMouseAction::Moved => MouseAction::Moved,
                IpcMouseAction::WheelScrolled { delta_x, delta_y } => {
                    MouseAction::WheelScrolled { delta_x, delta_y }
                }
            },
            modifiers: e.modifiers.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct IpcKeyEvent {
    pub kind: IpcKeyKind,
    pub windows_key_code: i32,
    pub native_key_code: i32,
    pub character: Option<char>,
    pub modifiers: IpcModifiers,
}

impl From<CefKeyEvent> for IpcKeyEvent {
    fn from(e: CefKeyEvent) -> Self {
        Self {
            kind: match e.kind {
                KeyEventKind::RawKeyDown => IpcKeyKind::RawKeyDown,
                KeyEventKind::KeyDown => IpcKeyKind::KeyDown,
                KeyEventKind::KeyUp => IpcKeyKind::KeyUp,
                KeyEventKind::Char => IpcKeyKind::Char,
            },
            windows_key_code: e.windows_key_code,
            native_key_code: e.native_key_code,
            character: e.character,
            modifiers: e.modifiers.into(),
        }
    }
}

impl From<IpcKeyEvent> for CefKeyEvent {
    fn from(e: IpcKeyEvent) -> Self {
        Self {
            kind: match e.kind {
                IpcKeyKind::RawKeyDown => KeyEventKind::RawKeyDown,
                IpcKeyKind::KeyDown => KeyEventKind::KeyDown,
                IpcKeyKind::KeyUp => KeyEventKind::KeyUp,
                IpcKeyKind::Char => KeyEventKind::Char,
            },
            windows_key_code: e.windows_key_code,
            native_key_code: e.native_key_code,
            character: e.character,
            modifiers: e.modifiers.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum IpcImeAction {
    Start,
    Update(String),
    End(String),
    Insert(String),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum IpcEditAction {
    SelectAll,
    Undo,
    Redo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum IpcContextAction {
    OpenLinkInNewTab(String),
    CopyLink(String),
    CopySelection,
    CutSelection,
    PasteClipboard,
    SelectAll,
    Back,
    Forward,
    Reload,
}

// -- Commands (UI -> CEF host) ------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum HostCommand {
    Init {
        width: u32,
        height: u32,
        scale_factor: f32,
        frame_rate: u32,
        dark_mode: bool,
        #[serde(default)]
        profile_dir: Option<std::path::PathBuf>,
    },
    OpenTab {
        tab: TabId,
        url: String,
        activate: bool,
    },
    CloseTab {
        tab: TabId,
    },
    ActivateTab {
        tab: TabId,
    },
    LoadUrl {
        url: String,
    },
    GoBack,
    GoForward,
    Reload,
    SetTheme {
        dark_mode: bool,
    },
    Resize {
        width: u32,
        height: u32,
        scale_factor: f32,
    },
    Mouse(IpcMouseEvent),
    Key(IpcKeyEvent),
    Ime(IpcImeAction),
    ClipboardCopy,
    ClipboardCut,
    ClipboardPaste {
        text: String,
    },
    EditAction(IpcEditAction),
    SetZoom {
        zoom: f32,
    },
    EvaluateScript {
        id: u64,
        script: String,
    },
    ClearBrowsingData,
    MenuAction {
        tab: TabId,
        action: IpcContextAction,
    },
    PermissionResponse {
        tab: TabId,
        id: u32,
        allow: bool,
    },
    AuthResponse {
        tab: TabId,
        id: u32,
        credentials: Option<(String, String)>,
    },
    Shutdown,
}

// -- Events (CEF host -> UI) --------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum HostEvent {
    Ready,
    InitFailed {
        message: String,
    },
    /// A new active-tab frame written into the attached `memfd` (BGRA8 sRGB).
    FrameShm {
        width: u32,
        height: u32,
        byte_len: usize,
    },
    /// A zero-copy GPU DMA-BUF frame whose prime fd is attached via `SCM_RIGHTS`.
    FrameDmaBuf {
        width: u32,
        height: u32,
        drm_format: u32,
        modifier: u64,
        stride: u32,
        offset: u64,
        byte_len: u64,
        is_rgba: bool,
    },
    TabOpened {
        tab: TabId,
        url: String,
    },
    Url {
        tab: TabId,
        url: String,
    },
    Title {
        tab: TabId,
        title: Option<String>,
    },
    Loading {
        tab: TabId,
        loading: bool,
    },
    History {
        tab: TabId,
        can_go_back: bool,
        can_go_forward: bool,
    },
    Cursor {
        tab: TabId,
        cursor: String,
    },
    InputMethod {
        tab: TabId,
        field: Option<[f32; 4]>,
    },
    ContextMenu {
        tab: TabId,
        editable: bool,
        link_url: String,
        selection_text: String,
        can_go_back: bool,
        can_go_forward: bool,
    },
    PermissionRequested {
        tab: TabId,
        id: u32,
        origin: String,
        message: String,
    },
    AuthChallenged {
        tab: TabId,
        id: u32,
        origin: String,
        message: String,
    },
    ScriptResult {
        id: u64,
        result: Option<String>,
    },
    ClipboardWrite {
        text: String,
    },
    Favicon {
        tab: TabId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    Zoom {
        zoom: f32,
    },
}

// -- Low-level Unix socket + SCM_RIGHTS + memfd helpers -----------------------

/// Sends a length-prefixed JSON message with an optional attached file descriptor.
pub(crate) fn send_msg<T: Serialize>(
    sock: RawFd,
    msg: &T,
    attached_fd: Option<RawFd>,
) -> io::Result<()> {
    let payload = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let len_bytes = (payload.len() as u32).to_le_bytes();

    // Send the 4-byte header together with any SCM_RIGHTS fd first, then the payload.
    send_chunk_with_fd(sock, &len_bytes, attached_fd)?;
    send_all(sock, &payload)
}

/// Receives a length-prefixed JSON message and any attached file descriptor.
pub(crate) fn recv_msg<T: for<'de> Deserialize<'de>>(
    sock: RawFd,
) -> io::Result<(T, Option<OwnedFd>)> {
    let mut len_bytes = [0u8; 4];
    let fd = recv_exact_with_fd(sock, &mut len_bytes)?;
    let len = u32::from_le_bytes(len_bytes) as usize;
    let mut payload = vec![0u8; len];
    recv_exact(sock, &mut payload)?;
    let msg = serde_json::from_slice(&payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok((msg, fd))
}

fn send_chunk_with_fd(sock: RawFd, data: &[u8], attached_fd: Option<RawFd>) -> io::Result<()> {
    let mut offset = 0;
    let mut fd_to_send = attached_fd;

    while offset < data.len() {
        let mut iov = libc::iovec {
            iov_base: data[offset..].as_ptr() as *mut libc::c_void,
            iov_len: data.len() - offset,
        };
        let mut cmsg_buf = [0u8; 64];
        let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
        hdr.msg_iov = &mut iov;
        hdr.msg_iovlen = 1;

        if let Some(fd) = fd_to_send {
            let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
            hdr.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
            hdr.msg_controllen = space;
            unsafe {
                let cmsg = libc::CMSG_FIRSTHDR(&hdr);
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as usize;
                std::ptr::copy_nonoverlapping(
                    &fd as *const RawFd as *const u8,
                    libc::CMSG_DATA(cmsg),
                    std::mem::size_of::<RawFd>(),
                );
            }
        }

        let n = unsafe { libc::sendmsg(sock, &hdr, libc::MSG_NOSIGNAL) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "socket closed"));
        }
        offset += n as usize;
        fd_to_send = None;
    }
    Ok(())
}

fn send_all(sock: RawFd, data: &[u8]) -> io::Result<()> {
    let mut offset = 0;
    while offset < data.len() {
        let n = unsafe {
            libc::send(
                sock,
                data[offset..].as_ptr() as *const libc::c_void,
                data.len() - offset,
                libc::MSG_NOSIGNAL,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "socket closed"));
        }
        offset += n as usize;
    }
    Ok(())
}

fn recv_exact_with_fd(sock: RawFd, buf: &mut [u8]) -> io::Result<Option<OwnedFd>> {
    let mut offset = 0;
    let mut received_fd: Option<OwnedFd> = None;

    while offset < buf.len() {
        let mut iov = libc::iovec {
            iov_base: buf[offset..].as_mut_ptr() as *mut libc::c_void,
            iov_len: buf.len() - offset,
        };
        let mut cmsg_buf = [0u8; 64];
        let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
        hdr.msg_iov = &mut iov;
        hdr.msg_iovlen = 1;
        hdr.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
        hdr.msg_controllen = cmsg_buf.len();

        let n = unsafe { libc::recvmsg(sock, &mut hdr, libc::MSG_CMSG_CLOEXEC) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "IPC peer closed connection",
            ));
        }
        offset += n as usize;

        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&hdr);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let mut fd: RawFd = -1;
                    std::ptr::copy_nonoverlapping(
                        libc::CMSG_DATA(cmsg),
                        &mut fd as *mut RawFd as *mut u8,
                        std::mem::size_of::<RawFd>(),
                    );
                    if fd >= 0 {
                        received_fd = Some(OwnedFd::from_raw_fd(fd));
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&hdr, cmsg);
            }
        }
    }
    Ok(received_fd)
}

fn recv_exact(sock: RawFd, buf: &mut [u8]) -> io::Result<()> {
    let mut offset = 0;
    while offset < buf.len() {
        let n = unsafe {
            libc::recv(
                sock,
                buf[offset..].as_mut_ptr() as *mut libc::c_void,
                buf.len() - offset,
                0,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "IPC peer closed connection",
            ));
        }
        offset += n as usize;
    }
    Ok(())
}

/// Creates an anonymous `memfd` populated with `bytes`, ready to pass via `SCM_RIGHTS`.
pub(crate) fn create_memfd_with_bytes(bytes: &[u8]) -> io::Result<OwnedFd> {
    let name = c"nitium-cef-frame";
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };

    if unsafe { libc::ftruncate(owned.as_raw_fd(), bytes.len() as libc::off_t) } < 0 {
        return Err(io::Error::last_os_error());
    }

    if !bytes.is_empty() {
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                bytes.len(),
                libc::PROT_WRITE,
                libc::MAP_SHARED,
                owned.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
            libc::munmap(ptr, bytes.len());
        }
    }

    Ok(owned)
}

/// Maps a received `memfd` read-only and copies its pixels into a `Vec<u8>`.
pub(crate) fn read_memfd_bytes(fd: &OwnedFd, byte_len: usize) -> io::Result<Vec<u8>> {
    if byte_len == 0 {
        return Ok(Vec::new());
    }
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            byte_len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    let mut out = vec![0u8; byte_len];
    unsafe {
        std::ptr::copy_nonoverlapping(ptr as *const u8, out.as_mut_ptr(), byte_len);
        libc::munmap(ptr, byte_len);
    }
    Ok(out)
}

/// Clears `FD_CLOEXEC` on `fd` so an `exec`ed child process inherits it.
pub(crate) fn clear_cloexec(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn round_trip_message_with_memfd() {
        let (a, b) = UnixStream::pair().expect("pair");
        let pixels = vec![10u8, 20, 30, 255, 40, 50, 60, 255];
        let memfd = create_memfd_with_bytes(&pixels).expect("memfd");

        send_msg(
            a.as_raw_fd(),
            &HostEvent::FrameShm {
                width: 2,
                height: 1,
                byte_len: pixels.len(),
            },
            Some(memfd.as_raw_fd()),
        )
        .expect("send");

        let (ev, fd): (HostEvent, Option<OwnedFd>) = recv_msg(b.as_raw_fd()).expect("recv");
        let fd = fd.expect("expected attached memfd");
        match ev {
            HostEvent::FrameShm {
                width,
                height,
                byte_len,
            } => {
                assert_eq!((width, height, byte_len), (2, 1, 8));
                let got = read_memfd_bytes(&fd, byte_len).expect("read");
                assert_eq!(got, pixels);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
}
