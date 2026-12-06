// SPDX-License-Identifier: MPL-2.0
//! Concrete system-WebView adapters. Engines keep platform policy.
#![forbid(unsafe_code)]
#[cfg(any(
    all(target_os = "windows", feature = "scry-windows"),
    all(
        target_os = "linux",
        any(
            feature = "scry-wpe",
            feature = "scry-webkitgtk",
            feature = "scry-webkit6"
        )
    )
))]
mod system;
#[cfg(any(
    all(target_os = "windows", feature = "scry-windows"),
    all(
        target_os = "linux",
        any(
            feature = "scry-wpe",
            feature = "scry-webkitgtk",
            feature = "scry-webkit6"
        )
    )
))]
pub use system::ScryNativeSurface;
#[cfg(all(target_os = "windows", feature = "scry-windows"))]
pub type WebView2Surface =
    ScryNativeSurface<scrying::webview2_composition_producer::WebView2CompositionProducer>;
#[cfg(all(target_os = "linux", feature = "scry-wpe"))]
pub type WpeSurface = ScryNativeSurface<scrying::wpe_producer::WpeProducer>;
#[cfg(all(target_os = "linux", feature = "scry-webkitgtk"))]
pub type WebKitGtkSurface = ScryNativeSurface<scrying::webkitgtk_producer::WebKitGtkProducer>;
#[cfg(all(target_os = "linux", feature = "scry-webkit6"))]
pub type WebKit6Surface = ScryNativeSurface<scrying::webkit6_producer::WebKit6Producer>;
#[cfg(target_os = "macos")]
mod wk;
#[cfg(target_os = "macos")]
pub use wk::*;
