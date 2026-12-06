#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use cef::build_util::mac::{BundleInfo, bundle};
    use cef_156 as cef;

    std::env::set_current_dir(env!("CARGO_MANIFEST_DIR"))?;
    let output = std::env::args_os()
        .nth(1)
        .map(std::path::PathBuf::from)
        .ok_or("pass an output directory under your configured Cargo target directory")?;
    std::fs::create_dir_all(&output)?;
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .ok_or("set CARGO_TARGET_DIR to your configured Cargo target directory")?;
    let app = bundle(
        &output,
        &target.join("debug"),
        "same-page-app",
        "cue-same-page-helper",
        None,
        BundleInfo {
            name: "same-page-app".into(),
            identifier: "made.merely.wgpu-cue.same-page".into(),
            display_name: "Cue same page".into(),
            development_region: "English".into(),
            version: semver::Version::new(0, 1, 0),
        },
    )?;
    println!("built {}", app.display());
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("the Cue CEF app bundler is macOS-only");
    std::process::exit(1);
}
