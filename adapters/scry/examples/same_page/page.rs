// SPDX-License-Identifier: MPL-2.0
use wgpu_cue::FrameTransfer;
pub(super) const PAGE: &str = r#"<!doctype html>
<html><head><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Cue shared page</title><style>
body { margin: 0; min-height: 100vh; display: grid; place-items: center;
font: 18px system-ui; color: #f4f5fb; background: linear-gradient(135deg,#122344,#394d77); }
main { width: min(32rem,80vw); padding: 2rem; border: 1px solid #94a9d0;
border-radius: 1rem; background: #14223dcc; box-shadow: 0 1rem 3rem #0008; }
input { font: inherit; padding: .6rem; border-radius: .4rem; }
</style></head><body><main><h1>One page, two engines</h1>
<p>This page uses the shared Cue control and presentation loop.</p>
<label>Your name <input value="Mark"></label><p>Choose <code>scry</code> or <code>weld</code> when starting the example.</p>
<p>Live page updates: <output id="ticks">0</output></p>
</main><div id="cue-marker" style="position:fixed;top:12px;right:12px;width:32px;height:32px;background:#ff00e0"></div>
<script>let ticks=0;function update(){document.querySelector('#ticks').value=String(++ticks);requestAnimationFrame(update)}requestAnimationFrame(update)</script></body></html>"#;

pub(super) fn page_address() -> String {
    use std::fmt::Write;
    let mut address = String::from("data:text/html;charset=utf-8,");
    for byte in PAGE.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            address.push(byte as char);
        } else {
            write!(&mut address, "%{byte:02X}").unwrap();
        }
    }
    address
}

pub(super) fn frame_transfer() -> FrameTransfer {
    match std::env::var("CUE_FRAME_TRANSFER").as_deref() {
        Ok("gpu-only") => FrameTransfer::GpuOnly,
        Ok("cpu-only") => FrameTransfer::CpuOnly,
        Ok("prefer-gpu") | Err(_) => FrameTransfer::PreferGpu,
        Ok(value) => {
            panic!("CUE_FRAME_TRANSFER must be prefer-gpu, gpu-only, or cpu-only, got {value}")
        }
    }
}
