# Public engine adapters

**Status 2026-12-28.** [Gemini Pelt](#3-gemini-pelt) uses the existing
document operations and a separate host navigation result.

**Status 2026-12-26.** The [document operations](#document-operations)
use Webcue and wgpu-cue 0.4.0 with document-session-api 0.3.1 on Git.
Registry publication remains open.

**Date:** 2026-12-04

## Done conditions

- Every dependency admitted by a published package uses a lower-bound semver
  requirement and resolves from crates.io. No published package requires a Git
  source. The Genet adapter remains present; its canonical public dependency
  path must be established before claiming this condition.
- The published `wgpu`, `grafting`, frame vocabulary, Scry, Genet, Netrender,
  and other GPU-facing adapters agree on one wgpu major. Existing shipped
  combinations use wgpu 30.
- The public `Surface` entry point presents the same host operations across
  engine adapters. Selecting an engine in the working example changes only
  the adapter constructor, not host dispatch or presentation code.
- Engine coverage accounts for Scry on its supported platforms, Genet/Livery,
  Netrender, Servo/Graft, CEF, and retained Netrender rather than silently
  dropping a catalog member or a frame/control capability.
- README setup instructions take a newcomer from dependency installation to a
  rendered page, and the example renders the same page through Scry and Weld.
- Every adapter reports its actual supported/partial/unavailable features and
  known platform constraints. Public prose uses plain technical words.
- A scoped cadence ceiling is published from reproducible measurements. A
  general 60 Hz claim is not made from the existing private one-fixture run.
- CI runs on Windows, macOS, and Linux. Workflow entry points are coordinated
  outside this checkout.

## Existing boundaries

`webcue::Surface` owns control and semantic events. `FrameSource` supplies
move-owned native/CPU frames; `TextureSource` renders on the receiving host
device. `wgpu_cue::Presenter` retains a usable frame while acquisition or
import is pending. Graft owns native import and synchronization. Cue's Scry
adapter covers WKWebView, WebView2, WPE, WebKitGTK 4.1, and WebKitGTK 6 paths;
Genet owns a retained Livery session; Netrender has Classic, CPU, Hybrid,
process, and typed-scene paths. The common host protocol and presentation
machinery remain the only front door.

`wgpu_cue::Engine` now combines `Surface` controls with a frame source. Cue's
Weld and Servo adapters, plus the existing Genet, Scry, and Netrender sources,
implement this trait so a host can keep one `advance`/event/presentation loop.
The shared-page app selects Scry or Weld while preserving that loop.

## Document operations

Genet defines the answers in
`genet/design_docs/2026-08-14_web_platform_host_contract_plan.md`,
“Document session contract”. Inker owns the receiving checks in Q4 and Q5 of
`inker/design_docs/inker_docs/implementation_strategy/2026-10-28_presentation_engines_plan.md`.
Extend the existing [Surface protocol](../docs/contract.md#commands-and-events).
The [contract](../docs/contract.md#reading-a-document-field) describes
admission, field coverage and expiry.

### 1. Dispatch a retained click once

`GenetSurface` and `SessionSurface` share the retained click dispatcher
in [document_input.rs](../crates/webcue/src/document_input.rs). Both
adapters validate the live installation and `PublicationKey` before asking
the session to resolve the projection revision and target. Preserve
`Error::Stale` for an expired publication. Carry a document refusal as
`Error::Document(DocumentIssue)` using the type from `webcue::document`.
Keep AccessKit tree actions on their supplier path.

Before the first mutation, secure capacity for the whole observation batch,
including publication retirement, editor clearing and both pointer results.
Validate the logical point, retire the old publication and send primary
press and release through `dispatch_document_input` in one turn. Feed both
results to `document_input_events` in order. The synchronous
`Surface::semantic_action` returns success for dispatch or a typed error.
The host reads the actual effects from the stream and applies navigation
policy only on `NavigationRequested`. This call has no queued completion.

**Done when** tests in `crates/webcue/tests/lifecycle.rs` observe the
Genet link fixture's ordered input and single navigation effect through
the helper. A full mailbox must refuse before press and leave the action
usable after draining. An expired key must fail even if a replacement
reuses the node number. Each document refusal must survive unchanged
without input. Adapter parity requires the real receivers in proof 1.

### 2. Carry a structural read to completion

The [public enums](../crates/webcue/src/lib.rs) carry Genet’s field and
answer types in `Command::Inspect` and `Reply::Inspection`. The
[capability report](../crates/webcue/src/capabilities.rs) and exhaustive
feature tables include `Feature::Inspect`. Require explicit support. A binding
that cannot inspect rejects admission with its reason. An admitted read
can still return an unavailable field for this document.

Bind the read to its installation and current content revision at admission.
Pass that revision to `inspect_field` at execution. On in-place replacement,
publish the new content revision in stream order. Return
`Error::Document(DocumentIssue::ContentChanged)` for a superseded queued
read. Preserve the observed revision in a successful reply.
Inspection is read-only and leaves the current semantic publication valid.

**Done when** protocol tests round-trip all Q5 coverage results and a
document failure through `Event::Completed` with the original `RequestKey`.
Rejected admission produces zero completions. Accepted work gets exactly
one, including under observation pressure, retirement or execution loss.
Exercise replacement before execution and after completion. Preserve
`ExecutionLost` as an unknown outcome and never replay accepted work.
Check downstream exhaustive matches and version the public enum changes
together with the required document API. Keep trace text optional.

### 3. Gemini Pelt

**Receiver 2026-12-28.** In `turnstone/ports/pelt/tests/gemini.rs`,
`cue_activation_has_one_host_decision_and_no_completion` checks the
ordered inputs and sole navigation event against the host request.
For example, Cue returns the authored `/notes` and Pelt records the
resolved Gemini address. The scope and sequence identify the action.
The same fixture compares a fresh inspection after refusal and a stale
click after replacement. The wire protocol is unchanged.

For Q6 in `turnstone/design_docs/2026-08-03_turnstone_engine_adoption_plan.md`,
check the boundary between a successful activation and the host's
subsequent route decision. Use [Webcue lifecycle tests](../crates/webcue/tests/lifecycle.rs)
and the real Inker `SessionSurface`. The host owns the outcome even
when there is no destination surface to poll.

- Inspect the source headings. Match the single terminal result to
  its `RequestKey` and content revision. Activate a link from the
  retained publication. Consume the ordered input effects and one
  `NavigationRequested`. Synchronous activation has no queued completion.
- In the receiving test, associate the originating action with the
  navigation event's scope and sequence and the host's decision. Exercise
  repeated visits to the same address. The URL alone cannot identify
  the action. Read route reasons from the typed host result. Keep
  `Event::Diagnostic` for optional explanations.
- When the host lacks a transport or reader, expect zero destination
  installations and zero synthetic completions. Re-read the retained
  source with a fresh request. After a successful replacement reject
  the expired key without emitting another navigation.

**Done when** the receiver can distinguish both host refusals from a
stale publication, admission backpressure and an accepted read's terminal
failure using typed answers alone. Repeat with tracing disabled. Count
host decisions separately from protocol completions and distinguish a
successful route from a frame the receiver actually presented.

## Findings

- 2026-12-26. The public enums change together in 0.4.0. `genet-cue` 0.2.0
  and Inker's `SessionSurface` use the same dispatcher. The
  receiving checks live in Inker under `support/document-contract/tests/link.rs`
  and `crates/system/document-lanes/tests/headings.rs`. The host runs policy
  on the dedicated navigation event. Neither test opens an external URL.
  Registry release order is document-session-api, Webcue, wgpu-cue, then
  the consuming adapters.

- 2026-12-16. [Protocol](../crates/webcue/src/protocol.rs) already reserves
  terminal events and tracks semantic publications independently of frames.
  `Surface::semantic_action` is synchronous. The current command set has
  find and zoom replies but lacks a structural field read.

## Progress

- 2026-12-26. `cargo test -p webcue` passed 36 tests, including the
  [click and inspection cases](../crates/webcue/tests/lifecycle.rs) and
  [executor loss and retirement](../crates/webcue/tests/execution.rs).
  Inker's Linux receiver passed the native held link comparison and seven
  Gemtext checks. Native browser bindings still decline structural reads.

- 2026-12-16. Added the two planned protocol checks. Implementation and
  cross-adapter verification remain open.

## Catalog and release check

The Cue Genet adapter now declares `genet-documents >=0.1.0,<0.2.0` from the
registry with its existing `livery` feature. The package manifest reports
0.1.0, but crates.io currently returns 404, so a registry consumer cannot
resolve it. The direct Cue Git edge has been removed; the supplier package and
transitive source graph remain release gates. This does not authorize changing
or publishing Genet. CEF, Servo/Graft, and Scry platform adapters must be mapped
to their supplier APIs and real capabilities before catalog coverage is
claimed.

Catalog details verified 2026-12-04:

- Cue's Scry adapters are WKWebView on macOS, WebView2 on Windows, and WPE,
  WebKitGTK 4.1, and WebKitGTK 6 on Linux. The adapters pass the requested
  transfer policy to Scry's nonblocking tagged acquisition APIs. WPE and GTK
  4.1 CPU-only Cue consumers produced fresh frames and verified the shared
  marker and gradient; both rejected strict GPU-only. GTK 6 returned the same
  page with a strict fail-on-error consumer and the normal two-second
  first-frame readiness window; strict GPU-only was refused. Windows has a
  consumer compile check. Scry's candidate changes remain unpublished. The
  README links to Scry's full supplier matrix.
- `cue-weld` has a published 0.15.0 dependency row and a candidate API bound of
  `>=0.15.1,<0.16.0` on wgpu 30. The candidate uses CEF 156, advertises actual
  per-frame transfer mode, and reports close completion. Its 0.15.1 APIs remain
  unpublished. The same-page external consumer used a command-scoped path patch
  to the candidate source; this is not a registry pass.
- `cue-servo` wraps Graft's real Servo producer, including host textures on
  macOS/Windows and DMA-BUF frames on Linux. Graft's `grafting-servo` package
  currently returns 404 from crates.io, so the adapter stays in the workspace
  and its package/release gate stays open. Its feature-enabled Windows
  consumer build was checked against the local supplier source.
- `cue-netrender` retains the existing Netrender adapter and exposes the same
  engine entry point for CPU and Hybrid surfaces. The registry consumer check
  resolves Netrender 0.2.0 and its GPU stack on wgpu 30.
- The Genet adapter is retained and uses registry presenter/host packages, but
  the parent assessment still owns the unpublished document-package decision.

## Acceptance evidence

- Resolved package source/version inventory contains no Git package for any
  published target package and shows one wgpu major.
- Per-platform CI completes for the published API and examples.
- The macOS same-page example builds from the repository source and runs one
  page through both constructors using the same host loop. Both M4 runs reached
  the gradient and marker signature with CPU-only transfer. The M4 desktop was
  locked, so this is offscreen host-composition evidence, not window-present
  evidence. Weld's CEF shutdown returned after the browser close callback.
- Adapter tests preserve capability reports, input/control behavior, native
  frame ownership, pending/import behavior, and device epoch rules.
- The documented frame ceiling links to a repeatable benchmark protocol and
  measured results with fixture, hardware, OS, backend, and statistics stated.

## Candidate runtime measurements (2026-12-05)

The sample schedules engine polling and presentation at a configurable 60 Hz
by default. That is an enforced scheduling cap, distinct from observed
throughput. On the same M4 macOS 26.5.1 desktop, the bundled shared-page app
used CPU-only transfer for 12.002 seconds per engine. Scry WKWebView produced
227 distinct source frames (18.91/s), 7 verified page readbacks, and 461
offscreen compositor passes (38.41/s); Weld CEF 156 produced 327 distinct
source frames (27.25/s), 10 verified page readbacks, and 337 offscreen passes
(28.08/s). Both runs recorded zero window presents because the desktop was
locked. Each readback showed the multi-color gradient, contrasting corners,
and magenta marker. These are observed samples, not general rate ceilings.

The WPE CPU-only Cue adapter consumer on T-PC ran for 12.010 seconds and
produced 51 fresh CPU frames, of which 50 matched the marker and gradient
signature. WebKitGTK 4.1 produced 158 fresh frames and verified 157 in 12.046
seconds. WebKitGTK 6 produced and verified 165 fresh frames in 12.010 seconds
with strict fail-on-error and its normal first-frame readiness window. Both GTK
checks used asynchronous CPU snapshots, not host window presents.

On the same T-PC AMD Radeon Graphics (RADV RENOIR), Mesa 26.2.7, Cue's WPE
Vulkan `PreferGpu` route returned 124 fresh textures tagged GPU in 12.009
seconds; Vulkan `GpuOnly` returned 125 GPU-tagged textures in 12.008 seconds.
The GL `PreferGpu` route returned 80 CPU-tagged fallback textures in 12.015
seconds. GL `GpuOnly` refused with a backend mismatch after 234 ms and returned
no frame. The page changed on a timer. These are route-throughput observations
and strictness checks, not displayed-frame or window-present rates. The local
receipt records the exact Cue and Scry source hashes.

The 60 Hz schedule default is implemented; a rate ceiling based on a measured
load has not been published. A live-window present rate for Cue's own bundle is
also not measured because M4's GUI was locked. Keep these distinct from the
observed source-frame, host-transfer, and offscreen-compositor rates above.

## Open gates (2026-12-05)

- The root workspace is `webcue`, `wgpu-cue`, `cue-scry`, `cue-weld` and
  `cue-netrender`. It resolves and passes check, clippy `-D warnings` and tests
  on Windows with one wgpu (30.0.2) and Netrender 0.3. welding 0.15.1 is
  published. webcue 0.3.0 moves to document-session-api 0.3 (which it re-exports,
  so the bump is breaking) and bounds the ranges 0.2.0 left open. wgpu-cue
  0.3.0 follows it and drops 0.1.4's `wgpu =30.0.1` and `webcue =0.1.3` pins.
  All of it published on 2026-12-06 with scrying 0.8.0 and document-session-api
  0.3.0, so the root manifest carries no git patches.
- `cue-servo` is a separate workspace (`exclude` in the root manifest, its own
  `[workspace]` table). Servo 0.8 requires `icu_collections ~2.1`; Genet's
  Livery stack requires `~2.4`. Cargo resolves optional dependencies across the
  whole workspace, so the two cannot share one resolve even with the `servo`
  feature off. It now uses `grafting::servo` (grafting 0.6.4, which absorbed
  `grafting-servo`) and grafting-frame from crates.io.
- `cue-genet` moved to Genet as `components/genet-cue-host`, crate
  `genet-cue` (2026-12-05), with `SceneRasterizer` from `cue-netrender`.
  Netrender 0.3.0 is published, which `genet-documents` needed (`SceneOp`
  gained a variant and Netrender re-exports Vello 0.12 types). `genet-cue`
  takes webcue 0.3.0 and wgpu-cue 0.3.0 from the registry; genet-cue 0.1.0 is
  published. `cue-execution-proof` stays a separate workspace and takes
  `genet-cue` from crates.io.
- The local Genet checkout does not build against the cached Netrender git
  source: `genet-render` calls `paint_list_render::translate_live_paint_list`,
  which that Netrender revision lacks.
