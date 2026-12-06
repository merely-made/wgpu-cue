// SPDX-License-Identifier: MPL-2.0
//! Private two-process Metal proof. Mach carries capabilities; the bounded
//! control protocol carries leases. Ready follows a producer GPU completion
//! callback. Release follows the consumer importer's final-use fence and drop.
//! This is not a public wire format, a sandbox, or BrowserEngineKit integration.
use crate::{
    encode_with_limit, read_frame_with_limit, render_wire::WireExecutionJob, write_frame_with_limit,
};
use grafting::metal_surface::{MachSendRight, SharedMetalSurface, lookup_surface};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::CString,
    io,
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, SyncSender, TrySendError},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use webcue::execution::{ExecutionId, SendStatus, StopOutcome};
use webcue::{
    frame_slots::{FrameSlotPool, SlotLease},
    grafting_frame::{FrameMetadata, FrameSync, OwnedNativeImage},
    *,
};
use wgpu_cue::{wgpu, *};
use wgpu_cue_netrender::resource_table::{ResourceReceiver, ResourceSender};
use wgpu_cue_netrender::{
    hybrid::HybridSceneSource,
    render_session::{RenderReply, RenderRequest, RenderTransport},
    scene_job::{RenderJob, RenderLimits, SceneSnapshot},
};
const LIMIT: usize = 128 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
const SCHEMA: &str = "cue-metal-iosurface-v2";
mod protocol;
mod worker;
pub use protocol::Lease;
use protocol::{Inbox, Init, Message, check, send, wire};
pub use worker::helper;
struct Offer {
    size: FrameSize,
    lease: Lease,
    right: Option<MachSendRight>,
    ready: bool,
    taken: bool,
}
/// Host-owned transport with two outstanding native frame slots. Drop kills and
/// reaps the private helper, retires the session and drops pending capabilities.
pub struct MetalProcess {
    resources: ResourceSender,
    child: Child,
    inbox: Inbox,
    reply: Option<MachSendRight>,
    nonce: u128,
    scope: Scope,
    incarnation: u64,
    writer: Option<JoinHandle<()>>,
    tx: Option<SyncSender<Vec<u8>>>,
    submitted: BTreeMap<u64, (FrameStamp, FrameSize)>,
    stopping: bool,
    forced: bool,
    last_revision: u64,
    offers: BTreeMap<u64, Offer>,
    responses: Vec<Message>,
    releasing: Option<Lease>,
    lost: bool,
}
impl MetalProcess {
    pub fn spawn(executable: &Path, scope: Scope, snapshot: &SceneSnapshot) -> io::Result<Self> {
        Self::spawn_inner(
            executable,
            ExecutionId {
                scope,
                incarnation: 1,
            },
            snapshot,
            true,
        )
    }
    pub fn spawn_execution(
        executable: &Path,
        execution: ExecutionId,
        snapshot: &SceneSnapshot,
    ) -> io::Result<Self> {
        Self::spawn_inner(executable, execution, snapshot, false)
    }
    fn spawn_inner(
        executable: &Path,
        execution: ExecutionId,
        snapshot: &SceneSnapshot,
        legacy: bool,
    ) -> io::Result<Self> {
        let scope = execution.scope;
        if !executable.is_absolute() || execution.incarnation == 0 {
            return Err(io::Error::other(
                "absolute helper path and positive incarnation required",
            ));
        }
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let endpoint = format!("merely.cue.frame.{}.{nonce:x}", std::process::id());
        let inbox = Inbox::new(Some(CString::new(endpoint.clone())?))?;
        let child = Command::new(executable)
            .arg("--metal-handoff")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()?;
        let mut process = Self {
            resources: ResourceSender::new(execution, RenderLimits::default())
                .map_err(io::Error::other)?,
            child,
            inbox,
            reply: None,
            nonce,
            scope,
            incarnation: execution.incarnation,
            writer: None,
            tx: None,
            submitted: BTreeMap::new(),
            stopping: false,
            forced: false,
            last_revision: 0,
            offers: BTreeMap::new(),
            responses: Vec::new(),
            releasing: None,
            lost: false,
        };
        let init = Init {
            incarnation: execution.incarnation,
            schema: SCHEMA.into(),
            endpoint,
            nonce,
            owner: scope.owner,
            generation: scope.generation,
            parent: std::process::id(),
            width: snapshot.size().width,
            height: snapshot.size().height,
            scene: if legacy {
                Some(String::from_utf8(snapshot.bytes().to_vec()).map_err(io::Error::other)?)
            } else {
                None
            },
        };
        write_frame_with_limit(
            process.child.stdin.as_mut().unwrap(),
            &encode_with_limit(&init, LIMIT)?,
            LIMIT,
        )?;
        let mut input = process
            .child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("helper stdin"))?;
        let (tx, jobs) = mpsc::sync_channel::<Vec<u8>>(2);
        process.tx = Some(tx);
        process.writer = Some(
            std::thread::Builder::new()
                .name("cue-metal-input".into())
                .spawn(move || {
                    while let Ok(bytes) = jobs.recv() {
                        if write_frame_with_limit(&mut input, &bytes, LIMIT).is_err() {
                            break;
                        }
                    }
                })?,
        );
        process.wait(|p| p.reply.is_some())?;
        Ok(process)
    }
    pub fn shutdown(&mut self) -> io::Result<()> {
        if !self.offers.is_empty() {
            return Err(io::Error::other("outstanding frame leases"));
        }
        self.send(Message::Shutdown)?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some((packet, right, pid)) = self.inbox.receive()? {
                check(&packet, self.nonce, self.execution())?;
                if pid != self.child.id()
                    || right.is_some()
                    || !matches!(packet.message, Message::Bye)
                {
                    return Err(io::Error::other("unexpected shutdown reply"));
                }
                break;
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("shutdown reply deadline"));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        loop {
            if let Some(status) = self.child.try_wait()? {
                self.lost = true;
                return if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other("helper shutdown failure"))
                };
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("helper exit deadline"));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    pub fn execution(&self) -> ExecutionId {
        ExecutionId {
            scope: self.scope,
            incarnation: self.incarnation,
        }
    }
    pub fn scope(&self) -> Scope {
        self.scope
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
    fn send(&self, message: Message) -> io::Result<()> {
        if self.lost {
            return Err(io::Error::other("Metal executor lost"));
        }
        send(
            self.reply
                .as_ref()
                .ok_or_else(|| io::Error::other("no return channel"))?
                .as_raw(),
            &wire(self.nonce, self.execution(), message),
            None,
        )
    }
    pub fn poll(&mut self) -> io::Result<()> {
        let result = self.poll_inner();
        if result.is_err() && !self.lost {
            self.abandon();
        }
        result
    }
    fn abandon(&mut self) {
        self.lost = true;
        self.offers.clear();
        self.responses.clear();
        self.releasing = None;
        if self.child.kill().is_ok() {
            self.forced = true;
        }
        let _ = self.child.wait();
    }
    fn poll_inner(&mut self) -> io::Result<()> {
        if self.lost {
            return Err(io::Error::other("Metal executor lost"));
        }
        while let Some((packet, right, pid)) = self.inbox.receive()? {
            if pid != self.child.id() {
                return Err(io::Error::other("unexpected Mach sender"));
            }
            check(&packet, self.nonce, self.execution())?;
            match packet.message {
                Message::Hello { adapter } if self.reply.is_none() => {
                    self.reply =
                        Some(right.ok_or_else(|| io::Error::other("missing return right"))?);
                    eprintln!("Metal helper pid={pid}, adapter={adapter}");
                }
                Message::Offer {
                    lease,
                    width,
                    height,
                } => {
                    if self.offers.len() >= 2
                        || self.offers.contains_key(&lease.epoch)
                        || lease.slot >= 2
                        || width == 0
                        || height == 0
                        || u64::from(width) * u64::from(height) * 4
                            > RenderLimits::default().frame_bytes as u64
                        || self
                            .submitted
                            .get(&lease.revision)
                            .is_some_and(|(stamp, size)| {
                                *stamp != lease.stamp(self.scope)
                                    || *size != FrameSize::new(width, height)
                            })
                        || lease.epoch == 0
                        || lease.revision == 0
                        || self.offers.values().any(|o| o.lease.slot == lease.slot)
                    {
                        return Err(io::Error::other("invalid Metal offer"));
                    }
                    let right = right.ok_or_else(|| io::Error::other("missing IOSurface right"))?;
                    self.offers.insert(
                        lease.epoch,
                        Offer {
                            size: FrameSize::new(width, height),
                            lease,
                            right: Some(right),
                            ready: false,
                            taken: false,
                        },
                    );
                }
                Message::Ready(lease) if right.is_none() => {
                    let offer = self
                        .offers
                        .get_mut(&lease.epoch)
                        .filter(|o| o.lease.matches(lease) && !o.ready)
                        .ok_or_else(|| io::Error::other("stale or duplicate readiness"))?;
                    offer.ready = true;
                }
                Message::Released { lease, occupied } if right.is_none() => {
                    if self.responses.len() >= 8
                        || occupied >= 2
                        || !self
                            .releasing
                            .is_some_and(|expected| expected.matches(lease))
                        || !self.offers.get(&lease.epoch).is_some_and(|offer| {
                            offer.ready && offer.taken && offer.lease.matches(lease)
                        })
                    {
                        return Err(io::Error::other(
                            "unsolicited or stale Metal release acknowledgement",
                        ));
                    }
                    // Apply custody transfer in message order. The helper may
                    // already have queued a new Offer for this same slot.
                    self.offers.remove(&lease.epoch);
                    self.releasing = None;
                    self.responses.push(Message::Released { lease, occupied });
                }
                message if right.is_none() => {
                    if self.responses.len() >= 8 {
                        return Err(io::Error::other("response budget"));
                    }
                    self.responses.push(message);
                }
                _ => return Err(io::Error::other("unexpected capability")),
            }
        }
        if self.child.try_wait()?.is_some() {
            self.lost = true;
            // A fresh process uses fresh storage. EOF never licenses old reuse.
            self.offers.retain(|_, o| o.ready);
            if self.offers.values().any(|o| o.ready && !o.taken) {
                return Ok(());
            }
            return Err(io::Error::other("Metal executor exited"));
        }
        Ok(())
    }
    fn wait(&mut self, predicate: impl Fn(&Self) -> bool) -> io::Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.poll()?;
            if predicate(self) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                self.abandon();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Metal helper deadline",
                ));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    pub fn acquire(&mut self, revision: u64) -> io::Result<Lease> {
        if revision <= self.last_revision {
            return Err(io::Error::other("stale content revision"));
        }
        self.send(Message::Acquire { revision })?;
        self.wait(|p| {
            p.offers.values().any(|o| o.lease.revision == revision) || !p.responses.is_empty()
        })?;
        if let Some(o) = self.offers.values().find(|o| o.lease.revision == revision) {
            self.last_revision = revision;
            return Ok(o.lease);
        }
        Err(io::Error::other(format!("{:?}", self.responses.remove(0))))
    }
    pub fn allow_copy(&self, lease: Lease) -> io::Result<()> {
        self.send(Message::Copy(lease))
    }
    pub fn wait_ready(&mut self, lease: Lease) -> io::Result<()> {
        self.wait(|p| p.offers.get(&lease.epoch).is_some_and(|o| o.ready))
    }
    /// Nonblocking. No frame reaches Cue until the matching Ready packet has
    /// arrived after the helper observed its copy-completion callback.
    pub fn try_frame(&mut self, lease: Lease) -> io::Result<Option<NativeFrame>> {
        self.poll()?;
        self.take_frame(lease)
    }
    fn take_frame(&mut self, lease: Lease) -> io::Result<Option<NativeFrame>> {
        let offer = self
            .offers
            .get_mut(&lease.epoch)
            .filter(|o| o.lease.matches(lease))
            .ok_or_else(|| io::Error::other("stale frame lease"))?;
        if !offer.ready {
            return Ok(None);
        }
        if offer.taken {
            return Err(io::Error::other("frame already acquired"));
        }
        let right = offer
            .right
            .take()
            .ok_or_else(|| io::Error::other("missing surface"))?;
        let surface = lookup_surface(&right).map_err(io::Error::other)?;
        offer.taken = true;
        Ok(Some(NativeFrame {
            stamp: lease.stamp(self.scope),
            frame: OwnedNativeFrame::new(
                FrameMetadata {
                    size: offer.size,
                    format: PixelFormat::Rgba8Unorm,
                    generation: lease.allocation,
                },
                OwnedNativeImage::IoSurface(surface),
                FrameSync::None,
            ),
            alpha: Alpha::Premultiplied,
            encoding: Encoding::Srgb,
        }))
    }
    /// Accept stamps only from GraftIoSurfaceImporter's completed release list.
    pub fn release(&mut self, stamp: FrameStamp) -> io::Result<usize> {
        self.release_after_poll_delay(stamp, Duration::ZERO)
    }
    /// Qualification control: let Released and the next Offer batch together.
    #[doc(hidden)]
    pub fn release_after_poll_delay(
        &mut self,
        stamp: FrameStamp,
        delay: Duration,
    ) -> io::Result<usize> {
        if self.releasing.is_some() {
            return Err(io::Error::other("Metal release already pending"));
        }
        if stamp.scope != self.scope {
            return Err(io::Error::other("stale release scope"));
        }
        let offer = self
            .offers
            .values()
            .find(|o| o.taken && o.lease.stamp(self.scope) == stamp)
            .ok_or_else(|| io::Error::other("stale release"))?;
        let lease = offer.lease;
        self.releasing = Some(lease);
        self.send(Message::Release(lease))?;
        if !delay.is_zero() {
            std::thread::sleep(delay)
        }
        self.wait(|p| !p.responses.is_empty())?;
        match self.responses.remove(0) {
            Message::Released {
                lease: ack,
                occupied,
            } if lease.matches(ack) => Ok(occupied),
            other => Err(io::Error::other(format!("release refused: {other:?}"))),
        }
    }
    /// Fault injection for qualification: kill and reap the producer only.
    pub fn kill(&mut self) -> io::Result<()> {
        self.tx.take();
        self.child.kill()?;
        self.forced = true;
        self.child.wait()?;
        self.lost = true;
        self.offers.clear();
        Ok(())
    }
}
impl Drop for MetalProcess {
    fn drop(&mut self) {
        self.tx.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}
