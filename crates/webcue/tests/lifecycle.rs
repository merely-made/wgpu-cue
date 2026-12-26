use webcue::*;
fn scope() -> Scope {
    Scope {
        owner: 41,
        generation: 7,
    }
}
#[test]
fn completions_cannot_overtake_observations_and_keep_caller_identity() {
    let mut p = Protocol::new(scope(), 8).unwrap();
    p.emit(Event::AddressChanged("https://example.test/a".into()))
        .unwrap();
    let key = p.accept(RequestId(19)).unwrap();
    p.emit(Event::Message("before result".into())).unwrap();
    p.settle(key, Ok(Reply::Text("result".into()))).unwrap();
    let events = std::iter::from_fn(|| p.poll()).collect::<Vec<_>>();
    assert!(matches!(&events[0].event, Event::AddressChanged(_)));
    assert!(matches!(&events[1].event, Event::Message(_)));
    assert!(
        matches!(&events[2].event,Event::Completed {request,result:Ok(Reply::Text(_))} if *request==key)
    );
    assert_eq!(
        events.iter().map(|e| e.sequence).collect::<Vec<_>>(),
        [1, 2, 3]
    );
}
#[test]
fn observations_cannot_use_reserved_completion_slots() {
    let mut p = Protocol::new(scope(), 3).unwrap();
    let a = p.accept(RequestId(1)).unwrap();
    let b = p.accept(RequestId(2)).unwrap();
    p.emit(Event::Message("one".into())).unwrap();
    assert_eq!(
        p.emit(Event::Message("overflow".into())),
        Err(Error::Backpressure)
    );
    p.retire().unwrap();
    p.retire().unwrap();
    assert!(matches!(p.poll().unwrap().event, Event::Message(_)));
    for key in [a, b] {
        assert!(
            matches!(p.poll().unwrap().event,Event::Completed {request,result:Err(Error::Retired)} if request==key)
        );
    }
    assert!(p.poll().is_none());
    assert_eq!(p.accept(RequestId(3)), Err(Error::Retired));
    assert_eq!(p.settle(a, Ok(Reply::Done)), Err(Error::NotPending));
}
#[test]
fn rejected_acceptance_has_no_completion_and_can_be_retried_after_drain() {
    let mut p = Protocol::new(scope(), 1).unwrap();
    p.emit(Event::Message("full".into())).unwrap();
    assert_eq!(p.accept(RequestId(50)), Err(Error::Backpressure));
    p.poll();
    let key = p.accept(RequestId(50)).unwrap();
    p.settle(key, Ok(Reply::Done)).unwrap();
    assert_eq!(p.accept(RequestId(50)), Err(Error::RequestOrder));
    assert_eq!(p.settle(key, Ok(Reply::Done)), Err(Error::NotPending));
    assert!(p.poll().is_some());
    assert!(p.poll().is_none());
}
#[test]
fn old_generation_cannot_settle_an_identically_numbered_live_request() {
    let mut p = Protocol::new(scope(), 4).unwrap();
    let key = p.accept(RequestId(1)).unwrap();
    let old = RequestKey {
        scope: Scope {
            generation: 6,
            ..scope()
        },
        ..key
    };
    assert_eq!(p.settle(old, Ok(Reply::Done)), Err(Error::Stale));
    assert_eq!(p.pending(), 1);
    p.settle(key, Ok(Reply::Done)).unwrap();
}
#[test]
fn semantic_actions_expire_without_waiting_for_another_frame() {
    let mut p = PublicationTracker::new(scope());
    let first = p.publish(10).unwrap();
    p.validate(first).unwrap();
    let second = p.publish(11).unwrap();
    assert_eq!(p.validate(first), Err(Error::Stale));
    p.validate(second).unwrap();
    p.retire();
    assert_eq!(p.validate(second), Err(Error::Stale));
    assert_eq!(p.publish(11), Err(Error::Stale));
    let replacement = p.publish(12).unwrap();
    assert_ne!(replacement, first);
}
fn identity() -> BackendIdentity {
    BackendIdentity {
        engine: "fixture".into(),
        version: None,
        platform: "test".into(),
        build_features: vec![],
    }
}
#[test]
fn capability_report_refuses_missing_duplicate_and_unexplained_answers() {
    let entries = Feature::ALL.map(|f| (f, Support::Unsupported("not forwarded".into())));
    assert!(
        CapabilityReport::new(
            identity(),
            PresentationMode::HostDevice,
            Evidence::Constructed,
            SemanticProtocol::Unavailable,
            entries[..26].iter().cloned()
        )
        .is_err()
    );
    let mut duplicates = entries.to_vec();
    duplicates.push(entries[0].clone());
    assert!(
        CapabilityReport::new(
            identity(),
            PresentationMode::HostDevice,
            Evidence::Constructed,
            SemanticProtocol::Unavailable,
            duplicates
        )
        .is_err()
    );
    let mut empty = entries.to_vec();
    empty[0].1 = Support::Partial(" ".into());
    assert!(
        CapabilityReport::new(
            identity(),
            PresentationMode::HostDevice,
            Evidence::Constructed,
            SemanticProtocol::Unavailable,
            empty
        )
        .is_err()
    );
    let report = CapabilityReport::new(
        identity(),
        PresentationMode::HostDevice,
        Evidence::Constructed,
        SemanticProtocol::Unavailable,
        entries,
    )
    .unwrap();
    assert!(matches!(
        report.require(Feature::ScriptResult),
        Err(Error::Unsupported(_))
    ));
}
#[test]
fn malformed_cpu_frames_and_nonfinite_viewports_are_refused() {
    let mut f = CpuFrame {
        stamp: FrameStamp {
            scope: scope(),
            allocation_epoch: 1,
            content_revision: 1,
        },
        size: FrameSize::new(2, 2),
        stride: 8,
        rgba: vec![0; 16],
        alpha: Alpha::Straight,
        encoding: Encoding::Srgb,
    };
    f.validate().unwrap();
    f.rgba.pop();
    assert!(f.validate().is_err());
    f.size.width = u32::MAX;
    assert!(f.validate().is_err());
    assert!(
        Viewport {
            width: 1,
            height: 1,
            scale: f32::NAN
        }
        .validate()
        .is_err()
    );
}

#[test]
fn semantics_must_name_their_actual_protocol() {
    let entries = Feature::ALL.map(|f| {
        (
            f,
            if matches!(f, Feature::Semantics | Feature::SemanticActions) {
                Support::Supported
            } else {
                Support::Unsupported("fixture".into())
            },
        )
    });
    assert!(
        CapabilityReport::new(
            identity(),
            PresentationMode::HostDevice,
            Evidence::Constructed,
            SemanticProtocol::Unavailable,
            entries.clone()
        )
        .is_err()
    );
    let report = CapabilityReport::new(
        identity(),
        PresentationMode::HostDevice,
        Evidence::Constructed,
        SemanticProtocol::AccesskitTree,
        entries,
    )
    .unwrap();
    assert_eq!(report.semantics, SemanticProtocol::AccesskitTree);
}

mod retained {
    use super::*;
    use document::*;

    struct Link {
        answer: std::result::Result<DocumentA11yClickTarget, DocumentIssue>,
        buttons: Vec<SessionButtonState>,
    }
    impl DocumentSession<()> for Link {
        fn resolve_click(
            &self,
            revision: u64,
            target: DocumentA11yNodeId,
        ) -> std::result::Result<DocumentA11yClickTarget, DocumentIssue> {
            assert_eq!((revision, target.get()), (19, 3));
            self.answer.clone()
        }
        fn input(&mut self, input: SessionInput) -> SessionInputResult {
            let SessionInput::PointerButton {
                state,
                x,
                y,
                button,
                ..
            } = input
            else {
                panic!()
            };
            assert_eq!((x, y, button), (12.5, 3.25, SessionPointerButton::Primary));
            self.buttons.push(state);
            SessionInputResult {
                effect: match state {
                    SessionButtonState::Pressed => SessionEffect::Handled,
                    SessionButtonState::Released => {
                        SessionEffect::Navigate("https://held.test/next".into())
                    },
                },
                cursor: Some(SessionCursor::Pointer),
                capture: Some(state == SessionButtonState::Pressed),
                editable: false,
            }
        }
        fn frame(&mut self, _: u32, _: u32) {}
        fn scroll_by(&mut self, _: f32, _: f32) -> bool {
            false
        }
        fn scroll_for_key(&mut self, _: SessionScrollKey) -> bool {
            false
        }
        fn click_at(&mut self, _: f32, _: f32) -> SessionClick {
            unreachable!()
        }
        fn links(&self) -> Vec<SessionLink> {
            vec![]
        }
        fn as_any_ref(&self) -> &dyn std::any::Any {
            self
        }
        fn as_any(&mut self) -> &mut dyn std::any::Any {
            self
        }
    }

    fn action() -> DocumentA11yActionRequest {
        DocumentA11yActionRequest {
            revision: 19,
            target: DocumentA11yNodeId::new(3),
            action: DocumentA11yAction::Click,
            data: None,
        }
    }

    #[test]
    fn click_is_atomic_under_pressure_and_rejects_reused_ids() {
        let mut p = Protocol::new(scope(), 8).unwrap();
        let mut publications = PublicationTracker::new(scope());
        let key = publications.publish(1).unwrap();
        let mut link = Link {
            answer: Ok(DocumentA11yClickTarget {
                revision: 19,
                point: DocumentA11yPoint { x: 12.5, y: 3.25 },
            }),
            buttons: vec![],
        };
        p.publish_text_input(Some(TextInputState {
            caret: SessionTextInputRect {
                x: 1.,
                y: 2.,
                width: 1.,
                height: 12.,
            },
            element_kind: "input".into(),
            input_type: "text".into(),
            input_mode: String::new(),
            autocomplete: String::new(),
            multiline: false,
            password: false,
            selection_utf16: (0, 0),
        }))
        .unwrap();
        while p.emit(Event::Message("fill".into())).is_ok() {}
        assert_eq!(
            dispatch_document_click(&mut link, &mut p, &mut publications, key, &action()),
            Err(Error::Backpressure)
        );
        assert!(p.text_input_state().is_some());
        assert!(link.buttons.is_empty());
        while p.poll().is_some() {}
        dispatch_document_click(&mut link, &mut p, &mut publications, key, &action()).unwrap();
        assert_eq!(
            link.buttons,
            [SessionButtonState::Pressed, SessionButtonState::Released]
        );
        let events: Vec<_> = std::iter::from_fn(|| p.poll().map(|e| e.event)).collect();
        assert!(matches!(&events[..], [
            Event::TextInput(None), Event::SemanticsRetired(k),
            Event::DocumentInput(down), Event::CursorChanged(_),
            Event::DocumentInput(up), Event::CursorChanged(_),
            Event::NavigationRequested {address},
        ] if *k == key && down.effect == SessionEffect::Handled &&
            up.effect == SessionEffect::Navigate(address.clone()) && address == "https://held.test/next"));
        publications.publish(2).unwrap();
        assert_eq!(
            dispatch_document_click(&mut link, &mut p, &mut publications, key, &action()),
            Err(Error::Stale)
        );
        assert_eq!(link.buttons.len(), 2);
        assert!(p.poll().is_none());
    }

    #[test]
    fn document_refusals_keep_the_publication_and_have_no_effects() {
        let mut p = Protocol::new(scope(), 8).unwrap();
        let mut publications = PublicationTracker::new(scope());
        let key = publications.publish(1).unwrap();
        for issue in [
            DocumentIssue::TargetChanged,
            DocumentIssue::GeometryPending,
            DocumentIssue::ActionUnavailable("disabled".into()),
            DocumentIssue::Failed("unknown point".into()),
        ] {
            let mut link = Link {
                answer: Err(issue.clone()),
                buttons: vec![],
            };
            assert_eq!(
                dispatch_document_click(&mut link, &mut p, &mut publications, key, &action()),
                Err(Error::Document(issue))
            );
            assert!(link.buttons.is_empty());
        }
        let mut link = Link {
            answer: Ok(DocumentA11yClickTarget {
                revision: 19,
                point: DocumentA11yPoint { x: f32::NAN, y: 0. },
            }),
            buttons: vec![],
        };
        assert!(matches!(
            dispatch_document_click(&mut link, &mut p, &mut publications, key, &action()),
            Err(Error::Document(DocumentIssue::Failed(_)))
        ));
        publications.validate(key).unwrap();
        assert!(link.buttons.is_empty());
        assert!(p.poll().is_none());
    }
}

#[test]
fn inspections_keep_coverage_identity_and_reserved_completions() {
    use document::{
        Coverage, DocumentIssue, Heading, Inspection, InspectionField, InspectionLimit,
    };
    assert_eq!(
        Command::Inspect(InspectionField::Headings).feature(),
        Feature::Inspect
    );
    let mut p = Protocol::new(scope(), 2).unwrap();
    let headings = vec![Heading {
        level: 1,
        text: "Start".into(),
    }];
    for (id, coverage) in [
        Coverage::Complete(headings.clone()),
        Coverage::Complete(vec![]),
        Coverage::Partial(headings, InspectionLimit::IncompleteSource),
        Coverage::Unavailable(InspectionLimit::FieldNotExposed),
    ]
    .into_iter()
    .enumerate()
    {
        let key = p.accept(RequestId(id as u64)).unwrap();
        let answer = Inspection::Headings {
            revision: 17,
            coverage,
        };
        p.emit(Event::ContentRevision(17)).unwrap();
        assert_eq!(
            p.emit(Event::Message("overflow".into())),
            Err(Error::Backpressure)
        );
        p.settle(key, Ok(Reply::Inspection(answer.clone())))
            .unwrap();
        assert!(matches!(
            p.poll().unwrap().event,
            Event::ContentRevision(17)
        ));
        assert!(matches!(p.poll().unwrap().event, Event::Completed {
            request, result: Ok(Reply::Inspection(observed))
        } if request == key && observed == answer));
        assert!(p.poll().is_none());
    }
    let key = p.accept(RequestId(5)).unwrap();
    p.emit(Event::ContentRevision(18)).unwrap();
    p.settle(key, Err(Error::Document(DocumentIssue::ContentChanged)))
        .unwrap();
    assert!(matches!(
        p.poll().unwrap().event,
        Event::ContentRevision(18)
    ));
    assert!(matches!(p.poll().unwrap().event, Event::Completed {
        request, result: Err(Error::Document(DocumentIssue::ContentChanged))
    } if request == key));
    assert!(p.poll().is_none());
}
