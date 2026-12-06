// SPDX-License-Identifier: MPL-2.0
use super::protocol::{Inbox, Init, Message, check, lookup, send, wire};
use super::*;

struct Pending {
    lease: Lease,
    job: Option<RenderJob>,
    rendered: Option<TextureFrame>,
    allow_copy: bool,
    done: Option<Arc<AtomicBool>>,
    published: bool,
}
impl RenderTransport for MetalProcess {
    type Frame = NativeFrame;
    fn try_send(&mut self, request: &RenderRequest) -> Result<SendStatus> {
        if self.lost || self.stopping {
            return Err(Error::Retired);
        }
        if request.execution != self.execution()
            || request.job.stamp.scope != self.scope
            || request.job.stamp.content_revision <= self.last_revision
        {
            return Err(Error::Stale);
        }
        if self.submitted.len() >= 2 {
            return Ok(SendStatus::Busy);
        }
        let (wire, next_resources) = WireExecutionJob::prepare(request, &self.resources)
            .map_err(|e| Error::Backend(e.to_string()))?;
        let bytes = encode_with_limit(&wire, LIMIT).map_err(|e| Error::Backend(e.to_string()))?;
        match self.tx.as_ref().ok_or(Error::Retired)?.try_send(bytes) {
            Ok(()) => {
                if let Some(next) = next_resources {
                    self.resources = next;
                }
                self.last_revision = request.job.stamp.content_revision;
                self.submitted.insert(
                    request.job.stamp.content_revision,
                    (request.job.stamp, request.job.snapshot.size()),
                );
                Ok(SendStatus::Sent)
            }
            Err(TrySendError::Full(_)) => Ok(SendStatus::Busy),
            Err(TrySendError::Disconnected(_)) => {
                Err(Error::Backend("Metal input writer lost".into()))
            }
        }
    }
    fn try_recv(&mut self) -> Result<Option<RenderReply<NativeFrame>>> {
        let observed = self.poll();
        let ready = self
            .offers
            .values()
            .find(|o| o.ready && !o.taken && self.submitted.contains_key(&o.lease.revision))
            .map(|o| o.lease);
        if let Some(lease) = ready {
            let frame = self
                .take_frame(lease)
                .map_err(|e| Error::Backend(e.to_string()))?
                .ok_or(Error::NotPending)?;
            self.submitted.remove(&lease.revision);
            return Ok(Some(RenderReply {
                execution: self.execution(),
                stamp: frame.stamp,
                result: Ok(frame),
            }));
        }
        observed.map_err(|e| Error::Backend(e.to_string()))?;
        Ok(None)
    }
    fn request_stop(&mut self) -> Result<()> {
        self.stopping = true;
        self.tx.take();
        self.offers.clear();
        if self
            .child
            .try_wait()
            .map_err(|e| Error::Backend(e.to_string()))?
            .is_none()
        {
            self.child
                .kill()
                .map_err(|e| Error::Backend(e.to_string()))?;
            self.forced = true;
        }
        Ok(())
    }
    fn poll_stopped(&mut self) -> Result<Option<StopOutcome>> {
        self.child
            .try_wait()
            .map_err(|e| Error::Backend(e.to_string()))
            .map(|s| {
                s.map(|status| {
                    if self.forced && !status.success() {
                        StopOutcome::Terminated
                    } else if status.success() {
                        StopOutcome::Exited
                    } else {
                        StopOutcome::Crashed
                    }
                })
            })
    }
}
pub fn helper() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let init: Init =
        read_frame_with_limit(&mut io::stdin().lock(), LIMIT)?.ok_or("missing Metal job")?;
    if init.schema != SCHEMA || init.incarnation == 0 {
        return Err("Metal schema/incarnation mismatch".into());
    }
    let scope = Scope {
        owner: init.owner,
        generation: init.generation,
    };
    let execution = ExecutionId {
        scope,
        incarnation: init.incarnation,
    };
    let legacy_snapshot = init
        .scene
        .map(|bytes| SceneSnapshot::from_bytes(bytes.into_bytes(), RenderLimits::default()))
        .transpose()?;
    let size = FrameSize::new(init.width, init.height);
    if legacy_snapshot.as_ref().is_some_and(|s| s.size() != size) {
        return Err("legacy init extent mismatch".into());
    }
    let mut viewport = Viewport {
        width: size.width,
        height: size.height,
        scale: 1.0,
    };
    let core = genet_render_host::RenderCore::boot(Default::default())?;
    let info = core.renderer().wgpu_device.core.adapter.get_info();
    if info.backend != wgpu::Backend::Metal || info.device_type == wgpu::DeviceType::Cpu {
        return Err("native Metal adapter required".into());
    }
    let host = GpuHost::new(core.device().clone(), core.queue().clone())?;
    let native_host = grafting::HostWgpuContext::new(core.device().clone(), core.queue().clone());
    let mut surfaces = [
        (
            size,
            SharedMetalSurface::new(&native_host, size, PixelFormat::Rgba8Unorm)?,
        ),
        (
            size,
            SharedMetalSurface::new(&native_host, size, PixelFormat::Rgba8Unorm)?,
        ),
    ];
    let mut source =
        HybridSceneSource::new(scope, &host.context(viewport)?, RenderLimits::default())?;
    let warmup = Instant::now() + TIMEOUT;
    while !source.poll_idle()? {
        if Instant::now() >= warmup {
            return Err("Hybrid initialization deadline".into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let remote = lookup(&init.endpoint)?;
    let inbox = Inbox::new(None)?;
    let reply = unsafe { MachSendRight::from_raw(inbox.port) };
    send(
        remote.as_raw(),
        &wire(init.nonce, execution, Message::Hello { adapter: info.name }),
        Some(&reply),
    )?;
    let mut resources = ResourceReceiver::new(execution, RenderLimits::default())?;
    let (incoming, jobs) = mpsc::sync_channel::<io::Result<RenderRequest>>(2);
    std::thread::Builder::new()
        .name("cue-metal-job-reader".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            loop {
                match read_frame_with_limit::<WireExecutionJob>(&mut input, LIMIT) {
                    Ok(Some(job)) => {
                        if incoming.send(job.request_with(&mut resources)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        let _ = incoming.send(Err(error));
                        break;
                    }
                }
            }
        })?;
    let mut pool = FrameSlotPool::new(scope, 2)?;
    let mut pending: BTreeMap<u64, Pending> = BTreeMap::new();
    let mut waiting: Option<RenderRequest> = None;
    let mut active: Option<u64> = None;
    let mut revision = 0;
    let mut last_activity = Instant::now();
    loop {
        core.device().poll(wgpu::PollType::Poll)?;
        if let Some(epoch) = active
            && let Rendered::Changed(frame) = source.render(&host.context(viewport)?, true)?
        {
            pending
                .get_mut(&epoch)
                .ok_or("missing active render")?
                .rendered = Some(frame);
            active = None;
        }
        for state in pending.values_mut() {
            if state.allow_copy
                && state.done.is_none()
                && let Some(frame) = state.rendered.as_ref()
            {
                let mut encoder = core.device().create_command_encoder(&Default::default());
                encoder.copy_texture_to_texture(
                    frame.texture.as_image_copy(),
                    surfaces[state.lease.slot as usize]
                        .1
                        .texture()
                        .as_image_copy(),
                    frame.texture.size(),
                );
                core.queue().submit([encoder.finish()]);
                let done = Arc::new(AtomicBool::new(false));
                let callback = done.clone();
                core.queue()
                    .on_submitted_work_done(move || callback.store(true, Ordering::Release));
                state.done = Some(done);
            }
            if !state.published
                && state
                    .done
                    .as_ref()
                    .is_some_and(|d| d.load(Ordering::Acquire))
            {
                pool.producer_done(state.lease.slot(scope))?;
                state.rendered = None;
                send(
                    remote.as_raw(),
                    &wire(init.nonce, execution, Message::Ready(state.lease)),
                    None,
                )?;
                state.published = true;
            }
        }
        if active.is_none()
            && let Some((&epoch, state)) = pending.iter_mut().find(|(_, p)| p.job.is_some())
        {
            let job = state.job.take().ok_or("missing render job")?;
            let extent = job.snapshot.size();
            viewport = Viewport {
                width: extent.width,
                height: extent.height,
                scale: 1.0,
            };
            source.set_viewport(viewport)?;
            source.submit(
                &host.context(viewport)?,
                job.stamp.content_revision,
                &job.snapshot,
            )?;
            active = Some(epoch);
        }
        if waiting.is_none() {
            match jobs.try_recv() {
                Ok(request) => {
                    waiting = Some(request?);
                    last_activity = Instant::now();
                }
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => {}
            }
        }
        if pool.occupied() < 2
            && let Some(request) = waiting.take()
        {
            if request.execution != execution
                || request.job.stamp.scope != scope
                || request.job.stamp.content_revision <= revision
            {
                return Err("stale Metal render request".into());
            }
            revision = request.job.stamp.content_revision;
            let slot = pool.acquire()?;
            let extent = request.job.snapshot.size();
            if surfaces[slot.slot as usize].0 != extent {
                surfaces[slot.slot as usize] = (
                    extent,
                    SharedMetalSurface::new(&native_host, extent, PixelFormat::Rgba8Unorm)?,
                );
            }
            let lease = Lease {
                slot: slot.slot,
                epoch: slot.epoch,
                revision,
                allocation: request.job.stamp.allocation_epoch,
            };
            let right = surfaces[lease.slot as usize].1.export_right()?;
            send(
                remote.as_raw(),
                &wire(
                    init.nonce,
                    execution,
                    Message::Offer {
                        lease,
                        width: extent.width,
                        height: extent.height,
                    },
                ),
                Some(&right),
            )?;
            pending.insert(
                lease.epoch,
                Pending {
                    lease,
                    job: Some(request.job),
                    rendered: None,
                    allow_copy: true,
                    done: None,
                    published: false,
                },
            );
        }
        if let Some((packet, right, pid)) = inbox.receive()? {
            last_activity = Instant::now();
            if pid != init.parent || right.is_some() {
                return Err("unexpected helper sender/capability".into());
            }
            check(&packet, init.nonce, execution)?;
            match packet.message {
                Message::Acquire { revision: next } => {
                    let slot = if next <= revision {
                        Err(Error::Stale)
                    } else {
                        pool.acquire()
                    };
                    match slot {
                        Ok(slot) => {
                            revision = next;
                            if surfaces[slot.slot as usize].0 != size {
                                surfaces[slot.slot as usize] = (
                                    size,
                                    SharedMetalSurface::new(
                                        &native_host,
                                        size,
                                        PixelFormat::Rgba8Unorm,
                                    )?,
                                );
                            }
                            let lease = Lease {
                                slot: slot.slot,
                                epoch: slot.epoch,
                                revision,
                                allocation: revision,
                            };
                            let right = surfaces[lease.slot as usize].1.export_right()?;
                            send(
                                remote.as_raw(),
                                &wire(
                                    init.nonce,
                                    execution,
                                    Message::Offer {
                                        lease,
                                        width: size.width,
                                        height: size.height,
                                    },
                                ),
                                Some(&right),
                            )?;
                            pending.insert(
                                lease.epoch,
                                Pending {
                                    lease,
                                    job: Some(RenderJob {
                                        stamp: lease.stamp(scope),
                                        snapshot: legacy_snapshot
                                            .as_ref()
                                            .ok_or("Acquire requires legacy init snapshot")?
                                            .clone(),
                                    }),
                                    rendered: None,
                                    allow_copy: false,
                                    done: None,
                                    published: false,
                                },
                            );
                        }
                        Err(error) => send(
                            remote.as_raw(),
                            &wire(init.nonce, execution, Message::Refused(error.to_string())),
                            None,
                        )?,
                    }
                }
                Message::Copy(lease) => {
                    let p = pending
                        .get_mut(&lease.epoch)
                        .filter(|p| p.lease.matches(lease) && !p.allow_copy)
                        .ok_or("stale copy lease")?;
                    p.allow_copy = true;
                }
                Message::Release(lease) => {
                    let result = pending
                        .get(&lease.epoch)
                        .filter(|p| p.lease.matches(lease) && p.published)
                        .ok_or(Error::Stale)
                        .and_then(|_| pool.consumer_released(lease.slot(scope)));
                    match result {
                        Ok(()) => {
                            pending.remove(&lease.epoch);
                            send(
                                remote.as_raw(),
                                &wire(
                                    init.nonce,
                                    execution,
                                    Message::Released {
                                        lease,
                                        occupied: pool.occupied(),
                                    },
                                ),
                                None,
                            )?;
                        }
                        Err(e) => send(
                            remote.as_raw(),
                            &wire(init.nonce, execution, Message::Refused(e.to_string())),
                            None,
                        )?,
                    }
                }
                Message::Shutdown => {
                    if pool.occupied() != 0 {
                        return Err("shutdown with outstanding leases".into());
                    }
                    pool.retire();
                    send(
                        remote.as_raw(),
                        &wire(init.nonce, execution, Message::Bye),
                        None,
                    )?;
                    return Ok(());
                }
                _ => return Err("unexpected helper command".into()),
            }
        }
        if last_activity.elapsed() > TIMEOUT {
            return Err("Metal helper idle deadline".into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
