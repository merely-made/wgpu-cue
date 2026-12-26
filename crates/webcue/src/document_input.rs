use crate::{
    document::{DocumentSession, SessionEffect},
    *,
};

pub fn dispatch_document_input<F: 'static>(
    session: &mut dyn DocumentSession<F>,
    input: Input,
) -> Result<SessionInputResult> {
    match input {
        Input::Document(input) => {
            let point = match &input {
                SessionInput::PointerMoved { x, y, .. }
                | SessionInput::PointerButton { x, y, .. } => Some((*x, *y)),
                _ => None,
            };
            if point.is_some_and(|(x, y)| !x.is_finite() || !y.is_finite()) {
                return Err(Error::Invalid("non-finite pointer position".into()));
            }
            let mut result = session.input(input);
            if let SessionEffect::Navigate(address) = &mut result.effect {
                *address = session.navigation_target(std::mem::take(address));
            }
            Ok(result)
        },
        Input::Scroll {
            x,
            y,
            dx,
            dy,
            modifiers,
        } => {
            if ![x, y, dx, dy].iter().all(|value| value.is_finite()) {
                return Err(Error::Invalid("non-finite scroll".into()));
            }
            if modifiers != SessionModifiers::default() {
                return Err(Error::Unsupported(
                    "modified scroll is not represented by DocumentSession".into(),
                ));
            }
            let handled = session.scroll_at(x, y, dx, dy);
            Ok(SessionInputResult {
                effect: if handled {
                    SessionEffect::Handled
                } else {
                    SessionEffect::Ignored
                },
                cursor: None,
                capture: None,
                editable: session.editable_focus(),
            })
        },
        Input::NativeKey(_) => Err(Error::Unsupported(
            "send canonical logical keys and separate text/IME".into(),
        )),
    }
}

pub fn dispatch_document_click<F: 'static>(
    session: &mut dyn DocumentSession<F>,
    protocol: &mut Protocol,
    publications: &mut PublicationTracker,
    publication: PublicationKey,
    action: &DocumentA11yActionRequest,
) -> Result<()> {
    protocol.ensure_live()?;
    if publication.scope != protocol.scope() {
        return Err(Error::Stale);
    }
    publications.validate(publication)?;
    if action.action != document::DocumentA11yAction::Click || action.data.is_some() {
        return Err(Error::Unsupported(
            "expected a click without action data".into(),
        ));
    }
    let hit = session
        .resolve_click(action.revision, action.target)
        .and_then(|hit| hit.checked(action.revision))
        .map_err(Error::Document)?;
    const RETIREMENT: usize = 1;
    const INPUT_CURSOR_AND_EFFECT: usize = 3;
    protocol.ensure_observations(RETIREMENT + 2 * INPUT_CURSOR_AND_EFFECT)?;
    protocol.publish_text_input(None)?;
    publications.retire();
    protocol.emit(Event::SemanticsRetired(publication))?;
    for state in [SessionButtonState::Pressed, SessionButtonState::Released] {
        let result = dispatch_document_input(
            session,
            Input::Document(SessionInput::PointerButton {
                x: hit.point.x,
                y: hit.point.y,
                button: SessionPointerButton::Primary,
                state,
                modifiers: SessionModifiers::default(),
            }),
        )?;
        for event in document_input_events(result) {
            protocol.emit(event)?;
        }
    }
    Ok(())
}

pub fn document_input_events(result: SessionInputResult) -> std::vec::IntoIter<Event> {
    use crate::document::SessionCursor;
    let mut events = vec![Event::DocumentInput(result.clone())];
    if let Some(cursor) = result.cursor {
        let cursor = match cursor {
            SessionCursor::Default => "default",
            SessionCursor::Pointer => "pointer",
            SessionCursor::Text => "text",
        };
        events.push(Event::CursorChanged(cursor.into()));
    }
    match result.effect {
        SessionEffect::Navigate(address) => events.push(Event::NavigationRequested { address }),
        SessionEffect::Submit(form) => events.push(Event::FormSubmitted(form)),
        _ => {},
    }
    events.into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retained_navigation_has_one_dedicated_event_after_input_and_cursor() {
        let result = SessionInputResult {
            effect: SessionEffect::Navigate("https://held.test/next".into()),
            cursor: Some(crate::document::SessionCursor::Pointer),
            capture: Some(false),
            editable: true,
        };
        let events = document_input_events(result.clone()).collect::<Vec<_>>();
        assert_eq!(events.len(), 3);
        assert!(matches!(&events[0],Event::DocumentInput(observed) if observed==&result));
        assert!(matches!(&events[1],Event::CursorChanged(cursor) if cursor=="pointer"));
        assert!(
            matches!(&events[2],Event::NavigationRequested{address} if address=="https://held.test/next")
        );
    }
}
