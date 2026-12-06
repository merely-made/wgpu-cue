// SPDX-License-Identifier: MPL-2.0
use super::*;

unsafe extern "C" {
    fn cue_receive_port(out: *mut u32) -> i32;
    fn cue_register(name: *const std::ffi::c_char, port: u32) -> i32;
    fn cue_lookup(name: *const std::ffi::c_char, out: *mut u32) -> i32;
    fn cue_destroy_port(port: u32);
    fn cue_send(remote: u32, bytes: *const u8, length: u32, right: u32) -> i32;
    fn cue_receive(
        local: u32,
        bytes: *mut u8,
        length: *mut u32,
        right: *mut u32,
        pid: *mut i32,
    ) -> i32;
}
pub(super) fn os(result: i32) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("Mach result {result}")))
    }
}
pub(super) struct Inbox {
    pub(super) port: u32,
    pub(super) name: Option<CString>,
}
impl Inbox {
    pub(super) fn new(name: Option<CString>) -> io::Result<Self> {
        let mut port = 0;
        // SAFETY: C writes a single owned receive-port name into a valid pointer.
        unsafe {
            os(cue_receive_port(&mut port))?;
        }
        let mut inbox = Self { port, name: None };
        if let Some(name) = name {
            unsafe {
                os(cue_register(name.as_ptr(), port))?;
            }
            // Unregister only after this Inbox successfully owns the service.
            inbox.name = Some(name);
        }
        Ok(inbox)
    }
    pub(super) fn receive(&self) -> io::Result<Option<(Wire, Option<MachSendRight>, u32)>> {
        let mut bytes = [0u8; 4096];
        let mut length = 0;
        let mut right = 0;
        let mut pid = 0;
        // SAFETY: bounded C bridge writes at most 4096 bytes and transfers any
        // received send right exactly once; receive is nonblocking.
        let status = unsafe {
            cue_receive(
                self.port,
                bytes.as_mut_ptr(),
                &mut length,
                &mut right,
                &mut pid,
            )
        };
        if status == 1 {
            return Ok(None);
        }
        os(status)?;
        let right = (right != 0).then(|| unsafe { MachSendRight::from_raw(right) });
        let wire = serde_json::from_slice(&bytes[..length as usize])?;
        Ok(Some((wire, right, pid as u32)))
    }
}
impl Drop for Inbox {
    fn drop(&mut self) {
        unsafe {
            if let Some(name) = &self.name {
                cue_register(name.as_ptr(), 0);
            }
            cue_destroy_port(self.port);
        }
    }
}
pub(super) fn lookup(name: &str) -> io::Result<MachSendRight> {
    let name = CString::new(name)?;
    let mut port = 0;
    unsafe {
        os(cue_lookup(name.as_ptr(), &mut port))?;
        Ok(MachSendRight::from_raw(port))
    }
}
pub(super) fn send(port: u32, wire: &Wire, right: Option<&MachSendRight>) -> io::Result<()> {
    let bytes = serde_json::to_vec(wire)?;
    if bytes.len() > 4096 {
        return Err(io::Error::other("control packet budget"));
    }
    unsafe {
        os(cue_send(
            port,
            bytes.as_ptr(),
            bytes.len() as u32,
            right.map_or(0, MachSendRight::as_raw),
        ))
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Lease {
    pub slot: u32,
    pub epoch: u64,
    pub revision: u64,
    pub allocation: u64,
}
impl Lease {
    pub(super) fn slot(self, scope: Scope) -> SlotLease {
        SlotLease {
            scope,
            slot: self.slot,
            epoch: self.epoch,
        }
    }
    pub fn stamp(self, scope: Scope) -> FrameStamp {
        FrameStamp {
            scope,
            allocation_epoch: self.allocation,
            content_revision: self.revision,
        }
    }
    pub(super) fn matches(self, other: Self) -> bool {
        self.slot == other.slot
            && self.epoch == other.epoch
            && self.revision == other.revision
            && self.allocation == other.allocation
    }
}
#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Message {
    Hello {
        adapter: String,
    },
    Acquire {
        revision: u64,
    },
    Offer {
        lease: Lease,
        width: u32,
        height: u32,
    },
    Copy(Lease),
    Ready(Lease),
    Release(Lease),
    Released {
        lease: Lease,
        occupied: usize,
    },
    Refused(String),
    Shutdown,
    Bye,
}
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Wire {
    pub(super) incarnation: u64,
    pub(super) nonce: u128,
    pub(super) owner: u128,
    pub(super) generation: u64,
    pub(super) message: Message,
}
pub(super) fn wire(nonce: u128, execution: ExecutionId, message: Message) -> Wire {
    let scope = execution.scope;
    Wire {
        incarnation: execution.incarnation,
        nonce,
        owner: scope.owner,
        generation: scope.generation,
        message,
    }
}
pub(super) fn check(w: &Wire, nonce: u128, execution: ExecutionId) -> io::Result<()> {
    let scope = execution.scope;
    if w.nonce != nonce
        || w.owner != scope.owner
        || w.generation != scope.generation
        || w.incarnation != execution.incarnation
    {
        return Err(io::Error::other("stale Metal session"));
    }
    Ok(())
}
#[derive(Serialize, Deserialize)]
pub(super) struct Init {
    pub(super) incarnation: u64,
    pub(super) schema: String,
    pub(super) endpoint: String,
    pub(super) nonce: u128,
    pub(super) owner: u128,
    pub(super) generation: u64,
    pub(super) parent: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) scene: Option<String>,
}
