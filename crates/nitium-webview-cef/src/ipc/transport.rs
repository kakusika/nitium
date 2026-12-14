//! Linux Unix-socket + `SCM_RIGHTS` + `memfd` IPC transport.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use serde::{Deserialize, Serialize};

/// Sanity upper bound on a single IPC JSON payload (16 MiB) to guard against corrupt length prefixes.
const MAX_IPC_FRAME_BYTES: usize = 16 * 1024 * 1024;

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
    if len > MAX_IPC_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("IPC frame length {len} exceeds maximum {MAX_IPC_FRAME_BYTES}"),
        ));
    }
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
