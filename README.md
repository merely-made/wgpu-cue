# wgpu-cue

One host loop for several embedded browser engines. Cue gives a `wgpu` app a
single set of browser controls (navigation, input, page events, capability
reports) and a single presenter for frames, and adapters plug each engine into
it: system web views through Scry, Chromium through Weld, Servo through Graft,
Genet documents, and Netrender scenes. Swapping engines changes the
constructor, not the host.

| Crate | Engine | Platforms |
| --- | --- | --- |
| [`webcue`](crates/webcue) | Engine-free control and event interface | Any |
| [`wgpu-cue`](crates/wgpu-cue) | Host device, presenter, native-frame import | Metal (macOS), DX12 (Windows), Vulkan (Linux) |
| [`cue-scry`](adapters/scry) | System web views via [Scry](https://github.com/merely-made/wgpu-scry) | WKWebView, WebView2, WPE, WebKitGTK 4.1 and 6 |
| [`cue-weld`](adapters/weld) | Chromium via [Weld](https://github.com/merely-made/wgpu-weld) | macOS, Windows, Linux |
| [`cue-netrender`](adapters/netrender) | Netrender scenes, CPU or hybrid | Wherever `wgpu` 30 runs |
| [`genet-cue`](https://github.com/merely-made/genet/tree/main/components/genet-cue-host) | Genet documents (in the Genet repository) | Native targets |
| [`cue-servo`](adapters/servo) | Servo via [Graft](https://github.com/merely-made/wgpu-graft) | Own workspace; not yet on crates.io |

```toml
[dependencies]
wgpu-cue = "0.3"
cue-weld = { version = "0.1", features = ["cef-runtime"] }   # or cue-scry, ...
```

```rust,ignore
// Each adapter implements webcue::Surface (controls) and wgpu_cue::Engine (frames).
let mut engine = wgpu_cue_weld::WeldSurface::new(producer, scope, viewport)?;
// Each frame; Ok(None) means no new frame yet.
let presented = presenter.present_engine(&host, &mut engine, viewport, &mut importer)?;
```

The host owns the device and the loop; when an engine has no new frame the
presenter keeps the last good one on screen instead of blocking.

## Known limits

- Cue targets `wgpu` 30 only.
- Engines differ in what they support; each adapter reports its own
  capabilities rather than faking parity. See the
  [control contract](docs/contract.md).
- Measured frame rates so far are frame-source and offscreen-compositor
  samples; a headed run counting real window presents has not been measured.
- The same-page demo that switches between Scry and Weld in one window is
  macOS only.
- `genet-cue` 0.1.0 does not build for `wasm32`.

Measured samples, platform runs and the adapter plan are under
[Status and history](#status-and-history).

## Status and history

Use one set of browser controls and one `wgpu` presentation loop with different
embedded browser engines. Cue adapters translate each engine's controls and
frames into a shared interface. The host creates the engine, sends input and
navigation, and presents its frames on the host's GPU device.

## Status

Cue currently targets `wgpu` 30. Direct versioned dependencies have lower and
upper bounds. The packages below use registry dependencies wherever a published
package exists. The Genet document adapter and Servo adapter still depend on
packages that are not on crates.io, so those adapters are not ready for a
registry release. The full workspace release gate remains open until those
dependency sources are published or a different dependency arrangement is
approved.

| Crate | What it connects | Current Cue platform coverage |
| --- | --- | --- |
| `webcue` | Common navigation, input, events, and engine capabilities | Platform-independent API |
| `wgpu-cue` | Host GPU, shared presenter, and native-frame import | Metal on macOS, DX12 on Windows, Vulkan on Linux |
| `cue-scry` | Scry web views | WKWebView on macOS, WebView2 on Windows, WPE and WebKitGTK 4.1/6 on Linux; WK CPU snapshots and WPE CPU snapshots have Cue-level page checks |
| `cue-weld` | CEF browser surfaces | macOS, Windows, and Linux |
| `cue-netrender` | Netrender output | Shared `wgpu` 30 row |
| `genet-cue` | Genet document sessions | Lives in the [Genet repository](https://github.com/merely-made/genet) (`components/genet-cue-host`) |
| `cue-servo` | Servo views supplied by Graft | Own workspace (Servo's ICU line); uses grafting 0.6.4 `servo` |

The platform list describes Cue adapter code, not blanket qualification for
every engine and transfer route. Cue has a Windows Scry consumer compile check
and Linux WPE, WebKitGTK 4.1, and WebKitGTK 6 CPU-only consumer runs against
candidate Scry 0.7.3, whose API shipped as Scry 0.8.0. Those runs verified fresh page frames; both GTK routes
refused strict GPU-only selection. GTK 6 uses its normal two-second first-frame
readiness window and the consumer fails on backend errors. WPE also passed
GPU-only and GPU-preferred import on Vulkan, CPU fallback on GL, and strict GPU
refusal on GL. See [Scry's platform
support](https://github.com/merely-made/wgpu-scry) for its full platform
matrix and each adapter's capability report for the selected route.

## Use the common host interface

Each adapter implements `webcue::Surface` for browser controls and
`wgpu_cue::Engine` for frame presentation. After constructing the platform
producer, pass the engine to the same presenter call:

```rust,ignore
let mut engine = wgpu_cue_weld::WeldSurface::new(producer, scope, viewport)?;
let frame = presenter.present_engine(&host, &mut engine, viewport, &mut importer)?;
```

Changing the constructor changes the engine; the host's control and presentation
loop stays the same. Each adapter reports what it supports and what it does not.
See [the control contract](docs/contract.md) and each crate's API docs for the
full capability and frame details.

## Render one page through Scry and Weld

The macOS `same-page-app` example opens one embedded page in either Scry or
Weld. Both choices use the same host window, GPU device, presenter, and
compositor. Select the engine by changing the final argument:

```sh
# Keep Cargo output outside the checkout; an existing CARGO_TARGET_DIR wins.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/t/cargo-targets/wgpu-cue}"
cargo build -p cue-scry --features same-page-demo --bin same-page-app --bin cue-same-page-helper
cargo run -p cue-scry --features same-page-demo --bin bundle-same-page -- "$CARGO_TARGET_DIR/same-page"
app="$CARGO_TARGET_DIR/same-page/same-page-app.app"
codesign --force --deep --sign - \
  --identifier made.merely.wgpu-cue.same-page \
  --requirements '=designated => identifier "made.merely.wgpu-cue.same-page"' \
  --timestamp=none "$app"
open -n -F "$app" --args scry
# Or:
open -n -F "$app" --args weld
```

The candidate uses Weld 0.15.1 with CEF 156.7. The CEF build crate downloads the
matching distribution automatically. To reuse one, set `CEF_PATH` to its
containing directory, not to the framework itself. The bundler puts CEF's
sandbox helper apps inside the application. Run the app bundle, not the binary
inside it. Scry's live macOS capture needs Screen Recording permission; the
`cpu-only` setting uses WebKit snapshots instead. Set `CUE_FRAME_TRANSFER` to
`gpu-only` to reject CPU frames, or leave the default `prefer-gpu` to request a
GPU route and accept a tagged CPU fallback. The sample initializes CEF before
creating winit's event loop and closes the browser before shutting CEF down.

The host schedules engine polling and presentation at a configurable 60 Hz by
default. `CUE_MAX_FPS` changes this scheduling cap from 1 to 240; it does not
promise that an engine produces or presents that many new frames.

This candidate needs Scry 0.8.0 and Weld 0.15.1 transfer-policy and shutdown
APIs; both are published. The Genet adapter is `genet-cue` in the Genet
repository; `execution-proof` sits outside the main workspace and takes it from
crates.io. The Servo adapter is its own workspace and uses `grafting::servo`
from grafting 0.6.4. Keep those implementation and supplier gates visible; they are
not ready for a registry release. The example was
compiled from Cue's real source through an external consumer with command-scoped
patches to the local Scry and Weld candidates.

## Frame delivery and performance

Some engines return a frame that Cue uploads; others can render into a texture
on the host's device. Native GPU frames are imported by the platform layer.
When a new frame is not ready, the presenter can keep the last usable image on
screen instead of blocking the host loop.

The same-page app enforces the configurable 60 Hz scheduling cap above. The
following are observed CPU-only samples on the same M4 macOS 26.5.1 desktop, using
Cue's `made.merely.wgpu-cue.same-page` bundle and the shared page with its
gradient and magenta marker. The desktop was locked, so the compositor output
was copied to a host-owned texture for verification while the window surface
was occluded. These rates are measured samples, not hardware-independent
ceilings:

| Engine and route | Interval | Fresh source frames | Verified page samples | Offscreen compositor passes | Window presents |
| --- | ---: | ---: | ---: | ---: | ---: |
| Scry WKWebView, CPU snapshots | 12.002 s | 227 (18.91/s) | 7 | 461 (38.41/s) | 0 |
| Weld CEF 156, CPU paint | 12.002 s | 327 (27.25/s) | 10 | 337 (28.08/s) | 0 |

Each run's readback had a multi-color gradient, contrasting corners, and the
expected magenta marker. Offscreen compositor passes and verified source
samples are not window presents. A headed run with a live window and actual
presents remains unmeasured for Cue's own bundle.

On T-PC Linux, a WPE CPU-only consumer ran for 12.010 seconds and produced 51
fresh CPU frames, of which 50 matched the marker and gradient signature.
WebKitGTK 4.1 produced 158 fresh frames and verified 157 in 12.046 seconds.
WebKitGTK 6 produced and verified 165 fresh frames in 12.010 seconds. The GTK
checks used asynchronous CPU snapshots; they are frame-source results, not
window presents.

On that same T-PC host, Cue's WPE Vulkan importer returned 124 fresh GPU frames
for `PreferGpu` and 125 for `GpuOnly` in about 12 seconds per run. Under OpenGL,
`PreferGpu` returned 80 fresh CPU-fallback frames in 12.015 seconds. `GpuOnly`
was rejected after 234 ms and returned no frames. These samples exercise Cue's
observed transfer tags on the AMD Radeon Graphics (RADV RENOIR), Mesa 26.2.7;
the changing page and imported textures were not displayed in a window. They
are not rate ceilings or window-present measurements. The source and supplier
candidate revisions are recorded in the dated plan and local test receipts.

## Further reading

- [Control and event contract](docs/contract.md)
- [Host-side execution interface](docs/2026-11-01-execution-host-plan.md)
- [CPU rendering jobs](docs/2026-11-01-cpu-render-jobs.md)
- [GPU rendering jobs](docs/2026-11-01-hybrid-render-jobs.md)
- [Current adapter and dependency plan](design_docs/2026-12-04_public-engine-adapters_plan.md)

The deeper design notes document bounded queues, native texture ownership,
synchronization, and platform qualification. Their guarantees are specific to
the stated tests and platform; they do not imply an end-to-end performance
guarantee for every Cue engine.
