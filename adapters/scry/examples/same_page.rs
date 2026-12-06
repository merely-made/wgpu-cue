// SPDX-License-Identifier: MPL-2.0
/// Render one HTML page through either Scry or Welding with the same host loop.

#[cfg(target_os = "macos")]
#[path = "same_page/app.rs"]
mod native;

#[cfg(target_os = "macos")]
fn main() {
    native::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    panic!("the Scry/Weld same-page comparison requires macOS");
}
