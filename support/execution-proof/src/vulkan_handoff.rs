// SPDX-License-Identifier: MPL-2.0
//! Private Linux proof: persistent Hybrid renderer, owned SCM_RIGHTS DMA-BUFs,
//! kernel sender credentials, and two leased native slots. Not a public wire ABI.
use crate::render_wire::WireExecutionJob;
use crate::{encode_with_limit, read_frame_with_limit, write_frame_with_limit};
use grafting::vulkan_surface::SharedVulkanSurface;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use webcue::grafting_frame::{
    DmaBufImage, DmaBufPlane, FrameMetadata, FrameSync, OwnedNativeFrame, OwnedNativeImage,
};
use webcue::{
    execution::*,
    frame_slots::{FrameSlotPool, SlotLease},
    *,
};
use wgpu_cue::*;
use wgpu_cue_netrender::resource_table::{ResourceReceiver, ResourceSender};
use wgpu_cue_netrender::{hybrid::HybridSceneSource, render_session::*, scene_job::*};
const LIMIT: usize = 12 * 1024 * 1024;
const SCHEMA: &str = "cue-vulkan-dmabuf-v1";
const TIMEOUT: Duration = Duration::from_secs(30);
mod protocol;
mod worker;
#[cfg(test)]
use protocol::CONTROL;
use protocol::{Init, Message, Packet, Socket};
pub use worker::helper;
fn bad(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}
fn backend(error: impl std::fmt::Display) -> Error {
    Error::Backend(error.to_string())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Lease {
    pub slot: u32,
    pub epoch: u64,
    pub revision: u64,
    pub allocation: u64,
}
impl Lease {
    fn slot(self, scope: Scope) -> SlotLease {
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
}
/// Hardware-only Vulkan device with exact DMA-BUF extensions enabled. Both
/// local and helper Hybrid renderers use this same device construction path.
pub fn gpu() -> io::Result<(wgpu::Adapter, GpuHost, grafting::HostWgpuContext)> {
    let (_, adapter, host, native) = gpu_for_window(false)?;
    Ok((adapter, host, native))
}
pub fn gpu_with_instance() -> io::Result<(
    wgpu::Instance,
    wgpu::Adapter,
    GpuHost,
    grafting::HostWgpuContext,
)> {
    gpu_for_window(true)
}
fn gpu_for_window(
    presentation: bool,
) -> io::Result<(
    wgpu::Instance,
    wgpu::Adapter,
    GpuHost,
    grafting::HostWgpuContext,
)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        flags: wgpu::InstanceFlags::default(),
        memory_budget_thresholds: Default::default(),
        backend_options: Default::default(),
        display: None,
    });
    let adapter = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN))
        .into_iter()
        .find(|adapter| {
            matches!(
                adapter.get_info().device_type,
                wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::DiscreteGpu
            )
        })
        .ok_or_else(|| bad("hardware Vulkan adapter required"))?;
    let info = adapter.get_info();
    eprintln!("Vulkan pid={} adapter={info:?}", std::process::id());
    let timing = wgpu::Features::VULKAN_GOOGLE_DISPLAY_TIMING;
    let descriptor = wgpu::DeviceDescriptor {
        required_features: if presentation && adapter.features().contains(timing) {
            timing
        } else {
            wgpu::Features::empty()
        },
        ..Default::default()
    };
    let native =
        grafting::vulkan_dmabuf::create_dmabuf_host_context(&adapter, &descriptor).map_err(bad)?;
    let host = GpuHost::new(native.device.clone(), native.queue.clone()).map_err(bad)?;
    Ok((instance, adapter, host, native))
}
struct Offered {
    lease: Lease,
    taken: bool,
}
pub struct VulkanProcess {
    resources: ResourceSender,
    child: Child,
    socket: Socket,
    execution: ExecutionId,
    nonce: u128,
    tx: Option<SyncSender<Vec<u8>>>,
    writer: Option<JoinHandle<()>>,
    failed: Arc<AtomicBool>,
    submitted: BTreeMap<u64, (FrameStamp, FrameSize)>,
    offered: BTreeMap<u64, Offered>,
    replies: VecDeque<RenderReply<NativeFrame>>,
    released: Vec<Lease>,
    stale: Vec<Lease>,
    adapter: Option<String>,
    stopped: Option<StopOutcome>,
    forced: bool,
    peer_closed: bool,
}
impl VulkanProcess {
    pub fn spawn_execution(
        executable: &Path,
        execution: ExecutionId,
        snapshot: &SceneSnapshot,
    ) -> io::Result<Self> {
        if !executable.is_absolute() || execution.incarnation == 0 {
            return Err(bad("absolute helper path/nonzero incarnation required"));
        }
        let (socket, remote) = Socket::pair()?;
        let inherited = remote.0.as_raw_fd();
        let mut command = Command::new(executable);
        command
            .arg("--vulkan-handoff")
            .env("CUE_VULKAN_FD", inherited.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(inherited, libc::F_SETFD, 0) < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let child = command.spawn()?;
        drop(remote);
        let mut process = Self {
            resources: ResourceSender::new(execution, RenderLimits::default())
                .map_err(io::Error::other)?,
            child,
            socket,
            execution,
            nonce: 0,
            tx: None,
            writer: None,
            failed: Arc::new(AtomicBool::new(false)),
            submitted: BTreeMap::new(),
            offered: BTreeMap::new(),
            replies: VecDeque::new(),
            released: Vec::new(),
            stale: Vec::new(),
            adapter: None,
            stopped: None,
            forced: false,
            peer_closed: false,
        };
        let mut random = [0u8; 16];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
        process.nonce = u128::from_ne_bytes(random);
        let size = snapshot.size();
        let init = Init {
            schema: SCHEMA.into(),
            identity: execution.into(),
            nonce: process.nonce,
            width: size.width,
            height: size.height,
            parent: std::process::id(),
        };
        let mut input = process
            .child
            .stdin
            .take()
            .ok_or_else(|| bad("helper stdin"))?;
        write_frame_with_limit(&mut input, &encode_with_limit(&init, LIMIT)?, LIMIT)?;
        let (tx, jobs) = mpsc::sync_channel::<Vec<u8>>(2);
        process.tx = Some(tx);
        let failed = process.failed.clone();
        process.writer = Some(
            thread::Builder::new()
                .name("cue-vulkan-writer".into())
                .spawn(move || {
                    while let Ok(bytes) = jobs.recv() {
                        if write_frame_with_limit(&mut input, &bytes, LIMIT).is_err() {
                            failed.store(true, Ordering::Release);
                            break;
                        }
                    }
                })?,
        );
        let deadline = Instant::now() + TIMEOUT;
        while process.adapter.is_none() {
            process.poll()?;
            if process.peer_closed {
                return Err(bad("Vulkan helper exited before startup"));
            }
            if Instant::now() >= deadline {
                return Err(bad("Vulkan helper startup deadline"));
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(process)
    }
    pub fn resource_stats(&self) -> (usize, usize, u64) {
        (
            self.resources.entries(),
            self.resources.retained_bytes(),
            self.resources.packets(),
        )
    }
    pub fn pid(&self) -> u32 {
        self.child.id()
    }
    pub fn adapter(&self) -> &str {
        self.adapter.as_deref().unwrap_or("")
    }
    pub fn lease(&self, stamp: FrameStamp) -> Option<Lease> {
        self.offered
            .get(&stamp.content_revision)
            .filter(|offer| offer.lease.stamp(self.execution.scope) == stamp)
            .map(|offer| offer.lease)
    }
    pub fn release(&mut self, stamp: FrameStamp) -> io::Result<()> {
        let offer = self
            .offered
            .get(&stamp.content_revision)
            .filter(|offer| offer.lease.stamp(self.execution.scope) == stamp && offer.taken)
            .ok_or_else(|| bad("unknown/untaken Vulkan release"))?;
        self.socket.send(
            &Packet::new(self.execution, self.nonce, Message::Release(offer.lease)),
            None,
        )
    }
    /// Fault injection: deliberately send a stale lease to a replacement.
    pub fn send_release(&self, lease: Lease) -> io::Result<()> {
        self.socket.send(
            &Packet::new(self.execution, self.nonce, Message::Release(lease)),
            None,
        )
    }
    pub fn released(&self) -> &[Lease] {
        &self.released
    }
    pub fn stale(&self) -> &[Lease] {
        &self.stale
    }
    pub fn poll(&mut self) -> io::Result<()> {
        loop {
            if self.peer_closed {
                break;
            }
            let received = match self.socket.receive(self.child.id()) {
                Ok(received) => received,
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    self.peer_closed = true;
                    break;
                }
                Err(error) => return Err(error),
            };
            let Some((packet, fd)) = received else {
                break;
            };
            packet.check(self.execution, self.nonce)?;
            match packet.message {
                Message::Hello { adapter } if fd.is_none() && self.adapter.is_none() => {
                    self.adapter = Some(adapter)
                }
                Message::Ready {
                    lease,
                    width,
                    height,
                    offset,
                    stride,
                } => {
                    let fd = fd.ok_or_else(|| bad("missing DMA-BUF capability"))?;
                    let (stamp, size) = self
                        .submitted
                        .remove(&lease.revision)
                        .ok_or_else(|| bad("unsolicited/duplicate Vulkan frame"))?;
                    if stamp != lease.stamp(self.execution.scope)
                        || size != FrameSize::new(width, height)
                        || lease.slot >= 2
                        || lease.epoch == 0
                    {
                        return Err(bad("Vulkan frame differs from submitted job"));
                    }
                    let image = DmaBufImage::new(
                        vec![fd],
                        vec![DmaBufPlane {
                            buffer_index: 0,
                            offset,
                            stride,
                        }],
                        u32::from_le_bytes(*b"AB24"),
                        0,
                    )
                    .map_err(bad)?;
                    let frame = NativeFrame {
                        stamp,
                        alpha: Alpha::Premultiplied,
                        encoding: Encoding::Srgb,
                        frame: OwnedNativeFrame::new(
                            FrameMetadata {
                                size,
                                format: PixelFormat::Rgba8Unorm,
                                generation: stamp.allocation_epoch,
                            },
                            OwnedNativeImage::DmaBufImage(image),
                            FrameSync::None,
                        ),
                    };
                    self.offered.insert(
                        lease.revision,
                        Offered {
                            lease,
                            taken: false,
                        },
                    );
                    self.replies.push_back(RenderReply {
                        execution: self.execution,
                        stamp,
                        result: Ok(frame),
                    });
                }
                Message::Released(lease) if fd.is_none() => {
                    let offer = self
                        .offered
                        .get(&lease.revision)
                        .filter(|o| o.lease == lease)
                        .ok_or_else(|| bad("unsolicited Vulkan release receipt"))?;
                    let _ = offer;
                    self.offered.remove(&lease.revision);
                    if self.released.len() == 64 {
                        self.released.remove(0);
                    }
                    self.released.push(lease);
                }
                Message::Stale(lease) if fd.is_none() => {
                    if self.stale.len() == 64 {
                        self.stale.remove(0);
                    }
                    self.stale.push(lease);
                }
                _ => return Err(bad("unexpected Vulkan message/capability")),
            }
        }
        Ok(())
    }
    pub fn kill(&mut self) -> io::Result<()> {
        self.tx.take();
        if self.forced {
            return Ok(());
        }
        if self.stopped.is_none() {
            if let Some(status) = self.child.try_wait()? {
                self.stopped = Some(if status.success() {
                    StopOutcome::Exited
                } else {
                    StopOutcome::Crashed
                });
            } else {
                self.child.kill()?;
                self.forced = true;
            }
        }
        Ok(())
    }
}
impl RenderTransport for VulkanProcess {
    type Frame = NativeFrame;
    fn try_send(&mut self, request: &RenderRequest) -> Result<SendStatus> {
        if request.execution != self.execution
            || request.job.stamp.scope != self.execution.scope
            || self
                .submitted
                .contains_key(&request.job.stamp.content_revision)
            || self
                .offered
                .contains_key(&request.job.stamp.content_revision)
        {
            return Err(Error::Stale);
        }
        if self.failed.load(Ordering::Acquire) {
            return Err(backend("Vulkan job writer lost"));
        }
        let (wire, next_resources) =
            WireExecutionJob::prepare(request, &self.resources).map_err(backend)?;
        let bytes = encode_with_limit(&wire, LIMIT).map_err(backend)?;
        if self.submitted.len() >= 2 {
            return Ok(SendStatus::Busy);
        }
        match self.tx.as_ref().ok_or(Error::Retired)?.try_send(bytes) {
            Ok(()) => {
                if let Some(next) = next_resources {
                    self.resources = next;
                }
                self.submitted.insert(
                    request.job.stamp.content_revision,
                    (request.job.stamp, request.job.snapshot.size()),
                );
                Ok(SendStatus::Sent)
            }
            Err(mpsc::TrySendError::Full(_)) => Ok(SendStatus::Busy),
            Err(_) => Err(backend("Vulkan writer disconnected")),
        }
    }
    fn try_recv(&mut self) -> Result<Option<RenderReply<Self::Frame>>> {
        if let Some(reply) = self.replies.pop_front() {
            if let Some(offer) = self.offered.get_mut(&reply.stamp.content_revision) {
                offer.taken = true;
            }
            return Ok(Some(reply));
        }
        self.poll().map_err(backend)?;
        if let Some(reply) = self.replies.pop_front() {
            if let Some(offer) = self.offered.get_mut(&reply.stamp.content_revision) {
                offer.taken = true;
            }
            return Ok(Some(reply));
        }
        if self.peer_closed || self.poll_stopped()?.is_some() {
            return Err(backend("Vulkan renderer exited"));
        }
        Ok(None)
    }
    fn request_stop(&mut self) -> Result<()> {
        self.kill().map_err(backend)
    }
    fn poll_stopped(&mut self) -> Result<Option<StopOutcome>> {
        if self.stopped.is_none()
            && let Some(status) = self.child.try_wait().map_err(backend)?
        {
            self.stopped = Some(if self.forced {
                StopOutcome::Terminated
            } else if status.success() {
                StopOutcome::Exited
            } else {
                StopOutcome::Crashed
            });
        }
        Ok(self.stopped)
    }
}
impl Drop for VulkanProcess {
    fn drop(&mut self) {
        let _ = self.kill();
        let _ = self.child.wait();
        self.tx.take();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn id() -> ExecutionId {
        ExecutionId {
            scope: Scope {
                owner: 71,
                generation: 1,
            },
            incarnation: 1,
        }
    }
    #[test]
    fn descriptors_arrive_owned_close_on_exec_and_bound_to_kernel_sender() {
        let (sender, receiver) = Socket::pair().unwrap();
        let mut fds = [-1; 2];
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        sender
            .send(
                &Packet::new(
                    id(),
                    19,
                    Message::Hello {
                        adapter: "fixture".into(),
                    },
                ),
                Some(&read),
            )
            .unwrap();
        drop(read);
        let (packet, fd) = receiver.receive(std::process::id()).unwrap().unwrap();
        packet.check(id(), 19).unwrap();
        let fd = fd.unwrap();
        assert_ne!(
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        let byte = [71u8];
        assert_eq!(
            unsafe { libc::write(write.as_raw_fd(), byte.as_ptr().cast(), 1) },
            1
        );
        let mut got = [0u8];
        assert_eq!(
            unsafe { libc::read(fd.as_raw_fd(), got.as_mut_ptr().cast(), 1) },
            1
        );
        assert_eq!(got, byte);
        sender
            .send(
                &Packet::new(
                    id(),
                    19,
                    Message::Hello {
                        adapter: "fixture".into(),
                    },
                ),
                None,
            )
            .unwrap();
        assert!(receiver.receive(std::process::id() + 1).is_err());
        assert!(receiver.receive(std::process::id()).unwrap().is_none());
        assert!(
            packet
                .check(
                    ExecutionId {
                        incarnation: 2,
                        ..id()
                    },
                    19
                )
                .is_err()
        );
        assert!(packet.check(id(), 20).is_err());
    }
    #[test]
    fn oversized_control_is_refused_before_deserialization() {
        let (sender, receiver) = Socket::pair().unwrap();
        let bytes = vec![b'x'; CONTROL + 1];
        assert_eq!(
            unsafe {
                libc::send(
                    sender.0.as_raw_fd(),
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    libc::MSG_NOSIGNAL,
                )
            },
            bytes.len() as isize
        );
        assert!(receiver.receive(std::process::id()).is_err());
    }
}
