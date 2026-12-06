#[cfg(target_os = "macos")]
fn main() {
    use cef_156 as cef;
    let executable = std::env::current_exe().expect("helper executable path");
    let loader = cef::library_loader::LibraryLoader::new(&executable, true);
    if !loader.load() {
        eprintln!("Cue helper could not load the Chromium Embedded Framework");
        std::process::exit(1);
    }
    let args = cef::args::Args::new();
    let code = welding::CefRuntime::try_run_subprocess(&args, welding::CefSandboxMode::Sandboxed)
        .unwrap_or_else(|error| {
            eprintln!("Cue helper could not start CEF subprocess: {error}");
            1
        });
    std::process::exit(code);
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("the Cue CEF helper is macOS-only");
    std::process::exit(1);
}
