// SPDX-License-Identifier: MPL-2.0
use super::{Lease, SCHEMA, bad, encode_with_limit};
use crate::Identity;
use serde::{Deserialize, Serialize};
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};
use webcue::execution::ExecutionId;

pub(super) const CONTROL: usize = 4096;

#[derive(Serialize, Deserialize)]
pub(super) struct Init {
    pub(super) schema: String,
    pub(super) identity: Identity,
    pub(super) nonce: u128,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) parent: u32,
}
#[derive(Serialize, Deserialize)]
pub(super) enum Message {
    Hello {
        adapter: String,
    },
    Ready {
        lease: Lease,
        width: u32,
        height: u32,
        offset: u64,
        stride: u64,
    },
    Release(Lease),
    Released(Lease),
    Stale(Lease),
}
#[derive(Serialize, Deserialize)]
pub(super) struct Packet {
    pub(super) schema: String,
    pub(super) identity: Identity,
    pub(super) nonce: u128,
    pub(super) message: Message,
}
impl Packet {
    pub(super) fn new(execution: ExecutionId, nonce: u128, message: Message) -> Self {
        Self {
            schema: SCHEMA.into(),
            identity: execution.into(),
            nonce,
            message,
        }
    }
    pub(super) fn check(&self, execution: ExecutionId, nonce: u128) -> io::Result<()> {
        if self.schema != SCHEMA
            || ExecutionId::from(self.identity) != execution
            || self.nonce != nonce
        {
            return Err(bad("Vulkan packet identity/schema mismatch"));
        }
        Ok(())
    }
}
// Aligned ancillary storage. Parse all installed rights before rejecting a
// truncated or malformed packet, so refusal cannot leak descriptor custody.
pub(super) struct Socket(pub(super) OwnedFd);
impl Socket {
    pub(super) fn pair() -> io::Result<(Self, Self)> {
        let mut fds = [-1; 2];
        if unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        let a = Self(unsafe { OwnedFd::from_raw_fd(fds[0]) });
        let b = Self(unsafe { OwnedFd::from_raw_fd(fds[1]) });
        for socket in [&a, &b] {
            let on: libc::c_int = 1;
            if unsafe {
                libc::setsockopt(
                    socket.0.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PASSCRED,
                    (&on as *const libc::c_int).cast(),
                    std::mem::size_of_val(&on) as _,
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok((a, b))
    }
    pub(super) fn send(&self, packet: &Packet, fd: Option<&OwnedFd>) -> io::Result<()> {
        let bytes = encode_with_limit(packet, CONTROL)?;
        let mut vector = libc::iovec {
            iov_base: bytes.as_ptr().cast_mut().cast(),
            iov_len: bytes.len(),
        };
        let mut control = [0usize; 16];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut vector;
        msg.msg_iovlen = 1;
        if let Some(fd) = fd {
            unsafe {
                msg.msg_control = control.as_mut_ptr().cast();
                msg.msg_controllen = libc::CMSG_SPACE(std::mem::size_of::<libc::c_int>() as _) as _;
                let cmsg = libc::CMSG_FIRSTHDR(&msg);
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<libc::c_int>() as _) as _;
                std::ptr::write_unaligned(
                    libc::CMSG_DATA(cmsg).cast::<libc::c_int>(),
                    fd.as_raw_fd(),
                );
            }
        }
        let sent = unsafe {
            libc::sendmsg(
                self.0.as_raw_fd(),
                &msg,
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        if sent as usize != bytes.len() {
            return Err(bad("short seqpacket send"));
        }
        Ok(())
    }
    pub(super) fn receive(&self, expected: u32) -> io::Result<Option<(Packet, Option<OwnedFd>)>> {
        let mut bytes = [0u8; CONTROL];
        let mut control = [0usize; 32];
        let mut vector = libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: bytes.len(),
        };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut vector;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = std::mem::size_of_val(&control);
        let count = unsafe {
            libc::recvmsg(
                self.0.as_raw_fd(),
                &mut msg,
                libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
            )
        };
        if count < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::WouldBlock {
                Ok(None)
            } else {
                Err(e)
            };
        }
        let mut rights = Vec::new();
        let mut sender = None;
        let mut malformed = false;
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
            while !cmsg.is_null() {
                let header = libc::CMSG_LEN(0) as usize;
                if (*cmsg).cmsg_len < header {
                    malformed = true;
                    break;
                }
                let length = (*cmsg).cmsg_len - header;
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    if !length.is_multiple_of(std::mem::size_of::<libc::c_int>()) {
                        malformed = true;
                    }
                    for index in 0..length / std::mem::size_of::<libc::c_int>() {
                        rights.push(OwnedFd::from_raw_fd(std::ptr::read_unaligned(
                            libc::CMSG_DATA(cmsg).cast::<libc::c_int>().add(index),
                        )));
                    }
                } else if (*cmsg).cmsg_level == libc::SOL_SOCKET
                    && (*cmsg).cmsg_type == libc::SCM_CREDENTIALS
                    && length == std::mem::size_of::<libc::ucred>()
                {
                    let credential =
                        std::ptr::read_unaligned(libc::CMSG_DATA(cmsg).cast::<libc::ucred>());
                    if sender.replace(credential.pid as u32).is_some()
                        || credential.uid != libc::geteuid()
                    {
                        malformed = true;
                    }
                } else {
                    malformed = true;
                }
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
        }
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Vulkan socket closed",
            ));
        }
        if malformed
            || msg.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0
            || sender != Some(expected)
            || rights.len() > 1
        {
            return Err(bad("invalid/truncated Vulkan packet or sender credentials"));
        }
        let packet = serde_json::from_slice(&bytes[..count as usize]).map_err(bad)?;
        Ok(Some((packet, rights.pop())))
    }
}
