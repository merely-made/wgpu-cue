# wgpu-cue

Experimental common browser-control and `wgpu` presentation layer across
embedded web and document engines. Cue adapters wrap different producers behind
one control interface (`webcue::Surface`) and one frame presenter
(`wgpu_cue::Engine`) on the host's GPU device.

## Crates and adapters

| Crate | Path | Connects |
| --- | --- | --- |
| `webcue` | `crates/webcue` | Platform-independent navigation, input, event, and capability traits |
| `wgpu-cue` | `crates/wgpu-cue` | Host GPU presenter, pacing, and native-frame import (DX12, Metal, Vulkan) |
| `cue-scry` | `adapters/scry` | [`wgpu-scry`](https://github.com/merely-made/wgpu-scry) system webviews (`scrying` 0.8) |
| `cue-weld` | `adapters/weld` | [`wgpu-weld`](https://github.com/merely-made/wgpu-weld) CEF browser surfaces (`welding` 0.15.1) |
| `cue-netrender` | `adapters/netrender` | [`netrender`](https://github.com/merely-made/netrender) scene output on `wgpu` 30 |
| `cue-servo` | `adapters/servo` | Servo views via `grafting::servo` (`grafting` 0.7; isolated workspace for Servo's ICU graph) |
| `genet-cue` | `genet.git` (`components/genet-cue-host`) | [Genet](https://github.com/merely-made/genet) retained document sessions |

## Status

Targets `wgpu` 30. `cue-scry` and `cue-weld` build against published registry
releases, whereas `cue-servo` and `cue-netrender` / `genet-cue` still depend on
unpublished git packages, keeping a full crates.io workspace release open (see
[`design_docs/2026-12-04_public-engine-adapters_plan.md`](design_docs/2026-12-04_public-engine-adapters_plan.md)).

When a fresh frame is pending, the presenter retains the last valid texture
without stalling the host event loop. Scheduling defaults to 60 Hz (`CUE_MAX_FPS`
adjusts the polling ceiling from `1` to `240`), and `CUE_FRAME_TRANSFER`
selects `prefer-gpu`, `gpu-only`, or `cpu-only`.

## Build and use

```rust,ignore
let mut engine = wgpu_cue_weld::WeldSurface::new(producer, scope, viewport)?;
let frame = presenter.present_engine(&host, &mut engine, viewport, &mut importer)?;
```

On macOS, the `same-page-app` demo renders the same page through either Scry or
Weld inside one host window and compositor (`CEF_PATH` reuses an existing CEF
distribution):

```sh
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/t/cargo-targets/wgpu-cue}"
cargo build -p cue-scry --features same-page-demo --bin same-page-app --bin cue-same-page-helper
cargo run -p cue-scry --features same-page-demo --bin bundle-same-page -- "$CARGO_TARGET_DIR/same-page"
open -n -F "$CARGO_TARGET_DIR/same-page/same-page-app.app" --args scry   # or: --args weld
```

Enable commit hooks with `prek install` and run `prek run --all-files`.

## Further reading and license

- [Control and event contract](docs/contract.md)
- [Execution host interface](docs/2026-11-01-execution-host-plan.md),
  [CPU render jobs](docs/2026-11-01-cpu-render-jobs.md), and
  [Hybrid GPU render jobs](docs/2026-11-01-hybrid-render-jobs.md)
- [Public engine adapters plan](design_docs/2026-12-04_public-engine-adapters_plan.md)

Licensed under MPL-2.0.

---

*This readme is periodically refreshed with an automated workflow. I edit as needed but take it with a grain of salt!*
