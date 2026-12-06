// SPDX-License-Identifier: MPL-2.0
use super::{WkSurface, backend};
use scrying::WebSurfaceProducer;
use std::time::Duration;
use webcue::*;

impl Surface for WkSurface {
    fn scope(&self) -> Scope {
        self.protocol.scope()
    }
    fn capabilities(&self) -> &CapabilityReport {
        &self.report
    }
    fn set_viewport(&mut self, v: Viewport) -> Result<()> {
        self.protocol.ensure_live()?;
        let v = v.validate()?;
        self.producer
            .resize(dpi::PhysicalSize::new(v.width, v.height))
            .map_err(backend)?;
        self.viewport = v;
        Ok(())
    }
    fn set_visible(&mut self, v: bool) -> Result<()> {
        self.protocol.ensure_live()?;
        self.producer.set_visible(v).map_err(backend)
    }
    fn input(&mut self, input: Input) -> Result<()> {
        self.protocol.ensure_live()?;
        use scrying::{
            KeyEventKind, KeyModifierFlags, KeyboardInput, MouseEventKind as M, MouseInput,
            MouseVirtualKeys,
        };
        match input {
            Input::NativeKey(k) => self
                .producer
                .send_keyboard_input(KeyboardInput {
                    kind: if k.pressed {
                        KeyEventKind::Down
                    } else {
                        KeyEventKind::Up
                    },
                    virtual_key_code: k.key_code,
                    characters: k.characters,
                    characters_ignoring_modifiers: k.characters_ignoring_modifiers,
                    modifiers: KeyModifierFlags {
                        shift: k.modifiers.shift,
                        control: k.modifiers.control,
                        alt: k.modifiers.alt,
                        meta: k.modifiers.meta,
                        caps_lock: false,
                    },
                    is_repeat: k.repeat,
                })
                .map_err(backend),
            Input::Document(SessionInput::Focus(true)) => self
                .producer
                .move_focus(scrying::FocusReason::Programmatic)
                .map_err(backend),
            Input::Document(
                input @ (SessionInput::PointerMoved { .. } | SessionInput::PointerButton { .. }),
            ) => {
                let (x, y, modifiers, kind) = match input {
                    SessionInput::PointerMoved { x, y, modifiers } => (x, y, modifiers, M::Move),
                    SessionInput::PointerButton {
                        x,
                        y,
                        modifiers,
                        button,
                        state,
                    } => {
                        let down = state == SessionButtonState::Pressed;
                        let kind = match (button, down) {
                            (SessionPointerButton::Primary, true) => M::LeftButtonDown,
                            (SessionPointerButton::Primary, false) => M::LeftButtonUp,
                            (SessionPointerButton::Secondary, true) => M::RightButtonDown,
                            (SessionPointerButton::Secondary, false) => M::RightButtonUp,
                            (SessionPointerButton::Auxiliary, true) => M::MiddleButtonDown,
                            (SessionPointerButton::Auxiliary, false) => M::MiddleButtonUp,
                        };
                        (x, y, modifiers, kind)
                    }
                    _ => unreachable!(),
                };
                if !x.is_finite() || !y.is_finite() {
                    return Err(Error::Invalid("non-finite pointer".into()));
                }
                self.producer
                    .send_mouse_input(MouseInput {
                        kind,
                        point: (
                            (x * self.viewport.scale) as i32,
                            (y * self.viewport.scale) as i32,
                        ),
                        mouse_data: 0,
                        virtual_keys: MouseVirtualKeys {
                            shift: modifiers.shift,
                            control: modifiers.control,
                            ..Default::default()
                        },
                    })
                    .map_err(backend)
            }
            _ => Err(Error::Unsupported(
                "input is not exposed; consult this configuration's report".into(),
            )),
        }
    }
    fn request(&mut self, id: RequestId, command: Command) -> Result<RequestKey> {
        self.protocol.ensure_live()?;
        self.report.require(command.feature())?;
        // Keep observation headroom. If all slots were reserved for terminal
        // events, observations that must precede completion could deadlock.
        if self.protocol.pending() >= 128 {
            return Err(Error::Backpressure);
        }
        let key = self.protocol.accept(id)?;
        self.commands.push_back((key, command));
        Ok(key)
    }
    fn semantic_action(&mut self, _: SemanticAction) -> Result<()> {
        self.protocol.ensure_live()?;
        Err(Error::Unsupported(
            "system semantic transport is unavailable".into(),
        ))
    }
    fn advance(&mut self, _: Duration) -> Result<()> {
        self.protocol.ensure_live()?;
        if !self.flush_supplier()? {
            return Ok(());
        }
        if self.report_dirty {
            match self
                .protocol
                .emit(Event::CapabilitiesChanged(self.report.clone()))
            {
                Ok(()) => self.report_dirty = false,
                Err(Error::Backpressure) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        if let Some((key, result)) = self.completion.take() {
            self.protocol.settle(key, result)?;
        }
        if let Some((key, command)) = self.commands.pop_front()
            && let Some(result) = self.execute(key, command)
        {
            self.completion = Some((key, result));
        }
        Ok(())
    }
    fn poll_event(&mut self) -> Option<Envelope> {
        self.protocol.poll()
    }
    fn retire(&mut self) -> Result<()> {
        self.commands.clear();
        self.completion = None;
        self.outgoing = None;
        // Retirement must settle accepted work even if platform shutdown refuses.
        let stopped = self.producer.stop().map_err(backend);
        self.protocol.retire()?;
        stopped
    }
}
