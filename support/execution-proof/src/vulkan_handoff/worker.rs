// SPDX-License-Identifier: MPL-2.0
use super::protocol::{Init, Message, Packet, Socket};
use super::*;

struct Pending {
    lease: Lease,
    job: Option<RenderJob>,
    rendered: Option<TextureFrame>,
    copying: bool,
    published: bool,
}
pub fn helper() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let inherited: i32 = std::env::var("CUE_VULKAN_FD")?.parse()?;
    if inherited < 3 {
        return Err("invalid inherited socket".into());
    }
    let socket = Socket(unsafe { OwnedFd::from_raw_fd(inherited) });
    // Restore close-on-exec immediately; only this explicitly passed fd was inherited.
    if unsafe { libc::fcntl(inherited, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let init: Init =
        read_frame_with_limit(&mut io::stdin().lock(), LIMIT)?.ok_or("missing Vulkan init")?;
    let execution = ExecutionId::from(init.identity);
    if init.schema != SCHEMA
        || execution.incarnation == 0
        || init.parent != unsafe { libc::getppid() } as u32
    {
        return Err("invalid Vulkan init".into());
    }
    let (adapter, host, native) = gpu()?;
    let mut viewport = Viewport {
        width: init.width,
        height: init.height,
        scale: 1.0,
    };
    let mut source = HybridSceneSource::new(
        execution.scope,
        &host.context(viewport)?,
        RenderLimits::default(),
    )?;
    let deadline = Instant::now() + TIMEOUT;
    while !source.poll_idle()? {
        if Instant::now() > deadline {
            return Err("Hybrid startup deadline".into());
        }
        thread::sleep(Duration::from_millis(1));
    }
    let size = FrameSize::new(init.width, init.height);
    let mut surfaces = [
        SharedVulkanSurface::new(&native, size)?,
        SharedVulkanSurface::new(&native, size)?,
    ];
    socket.send(
        &Packet::new(
            execution,
            init.nonce,
            Message::Hello {
                adapter: adapter.get_info().name,
            },
        ),
        None,
    )?;
    let mut resources = ResourceReceiver::new(execution, RenderLimits::default())?;
    let (tx, jobs) = mpsc::sync_channel::<io::Result<RenderRequest>>(2);
    thread::Builder::new()
        .name("cue-vulkan-job-reader".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            loop {
                match read_frame_with_limit::<WireExecutionJob>(&mut input, LIMIT) {
                    Ok(Some(wire)) => {
                        if tx.send(wire.request_with(&mut resources)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        let _ = tx.send(Err(error));
                        break;
                    }
                }
            }
        })?;
    let mut pool = FrameSlotPool::new(execution.scope, 2)?;
    let mut pending: BTreeMap<u64, Pending> = BTreeMap::new();
    let mut waiting = None;
    let mut active = None;
    let mut revision = 0;
    let mut allocation = 0;
    let mut last_activity = Instant::now();
    loop {
        native.device.poll(wgpu::PollType::Poll)?;
        if let Some(epoch) = active
            && let Rendered::Changed(frame) = source.render(&host.context(viewport)?, true)?
        {
            pending
                .get_mut(&epoch)
                .ok_or("missing Vulkan render")?
                .rendered = Some(frame);
            active = None;
        }
        for state in pending.values_mut() {
            let surface = &mut surfaces[state.lease.slot as usize];
            if !state.copying
                && let Some(frame) = state.rendered.as_ref()
            {
                // SAFETY: Hybrid renders on this exact host device/queue.
                unsafe {
                    surface.copy_from(&frame.texture)?;
                }
                state.copying = true;
            }
            if state.copying && !state.published && surface.poll_ready()? {
                let fd = surface.export_fd()?;
                let size = surface.size();
                match socket.send(
                    &Packet::new(
                        execution,
                        init.nonce,
                        Message::Ready {
                            lease: state.lease,
                            width: size.width,
                            height: size.height,
                            offset: surface.offset(),
                            stride: surface.stride(),
                        },
                    ),
                    Some(&fd),
                ) {
                    Ok(()) => {
                        pool.producer_done(state.lease.slot(execution.scope))?;
                        state.published = true;
                        state.rendered = None;
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        if active.is_none()
            && let Some((&epoch, state)) = pending.iter_mut().find(|(_, state)| state.job.is_some())
        {
            let job = state.job.take().ok_or("missing Vulkan job")?;
            let size = job.snapshot.size();
            viewport = Viewport {
                width: size.width,
                height: size.height,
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
                Ok(job) => {
                    waiting = Some(job?);
                    last_activity = Instant::now();
                }
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => {}
            }
        }
        if pool.occupied() < 2
            && let Some(request) = waiting.take()
        {
            if request.execution != execution
                || request.job.stamp.scope != execution.scope
                || request.job.stamp.content_revision <= revision
                || request.job.stamp.allocation_epoch <= allocation
            {
                return Err("stale Vulkan job".into());
            }
            revision = request.job.stamp.content_revision;
            allocation = request.job.stamp.allocation_epoch;
            let slot = pool.acquire()?;
            let size = request.job.snapshot.size();
            if surfaces[slot.slot as usize].size() != size {
                surfaces[slot.slot as usize] = SharedVulkanSurface::new(&native, size)?;
            }
            let lease = Lease {
                slot: slot.slot,
                epoch: slot.epoch,
                revision,
                allocation: request.job.stamp.allocation_epoch,
            };
            pending.insert(
                lease.epoch,
                Pending {
                    lease,
                    job: Some(request.job),
                    rendered: None,
                    copying: false,
                    published: false,
                },
            );
        }
        if let Some((packet, fd)) = socket.receive(init.parent)? {
            last_activity = Instant::now();
            packet.check(execution, init.nonce)?;
            if fd.is_some() {
                return Err("unexpected helper capability".into());
            }
            let Message::Release(lease) = packet.message else {
                return Err("unexpected Vulkan helper message".into());
            };
            if pending
                .get(&lease.epoch)
                .is_some_and(|state| state.lease == lease && state.published)
            {
                pool.consumer_released(lease.slot(execution.scope))?;
                // SAFETY: trusted host's exact current lease acknowledges the
                // importer's completed ownership release and final reference drop.
                unsafe {
                    surfaces[lease.slot as usize].acknowledge_release()?;
                }
                pending.remove(&lease.epoch);
                socket.send(
                    &Packet::new(execution, init.nonce, Message::Released(lease)),
                    None,
                )?;
            } else {
                socket.send(
                    &Packet::new(execution, init.nonce, Message::Stale(lease)),
                    None,
                )?;
            }
        }
        if Instant::now().duration_since(last_activity) > TIMEOUT {
            return Err("Vulkan helper idle deadline".into());
        }
        thread::sleep(Duration::from_millis(1));
    }
}
