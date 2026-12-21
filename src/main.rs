#![windows_subsystem = "windows"]
mod app;
mod console;
mod installer_download;
mod model;
mod packages;
mod progress;
mod updates;
mod winget;
mod worker;
use eframe::egui;
pub use model::*;
use std::{fs, path::PathBuf};

fn system_tool(name: &str) -> PathBuf {
    let system =
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
            .join("System32");
    if name == "powershell.exe" {
        system.join(r"WindowsPowerShell\v1.0\powershell.exe")
    } else {
        system.join(name)
    }
}

fn open(target: &std::ffi::OsStr) {
    use std::os::windows::ffi::OsStrExt;
    use windows::{Win32::UI::Shell::ShellExecuteW, core::PCWSTR};
    let path: Vec<_> = target.encode_wide().chain([0]).collect();
    // The null-terminated target lives until ShellExecuteW returns.
    unsafe {
        let _ = ShellExecuteW(
            None,
            None,
            PCWSTR(path.as_ptr()),
            None,
            None,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        );
    }
}
pub fn open_store() {
    open("https://apps.microsoft.com/detail/9nblggh4nns1".as_ref());
}
pub fn newer(latest: &str, installed: &str) -> bool {
    fn parts(v: &str) -> impl Iterator<Item = u32> + '_ {
        v.split('.')
            .map(|x| x.parse().unwrap_or_default())
            .chain(std::iter::repeat(0))
            .take(8)
    }
    parts(latest).cmp(parts(installed)).is_gt()
}
fn init_log(enabled: bool) -> std::io::Result<Option<PathBuf>> {
    if !enabled {
        return Ok(None);
    }
    let path = std::env::current_exe()?.with_extension("log");
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    use tracing_subscriber::{Layer, prelude::*};
    let layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(file))
        .with_filter(
            tracing_subscriber::filter::Targets::new()
                .with_target(module_path!(), tracing::Level::INFO),
        );
    tracing_subscriber::registry()
        .with(layer)
        .try_init()
        .map_err(std::io::Error::other)?;
    Ok(Some(path))
}
#[test]
fn no_log_by_default() {
    assert!(matches!(init_log(false), Ok(None)));
}
fn main() -> eframe::Result {
    let log = init_log(std::env::args_os().skip(1).any(|arg| arg == "--log"));
    tracing::info!("KodexEgeInstaller {}", env!("CARGO_PKG_VERSION"));
    let window_size = [706., 680.];
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size(window_size)
        .with_min_inner_size(window_size);
    if let Ok(icon) = image::load_from_memory(include_bytes!("../assets/app.ico")) {
        let img = icon.into_rgba8();
        viewport = viewport.with_icon(egui::IconData {
            width: img.width(),
            height: img.height(),
            rgba: img.into_raw(),
        });
    }
    eframe::run_native(
        "KodexEgeInstaller",
        eframe::NativeOptions {
            viewport,
            centered: true,
            ..Default::default()
        },
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, log)))),
    )
}
#[test]
fn compares_numeric_components() {
    assert!(newer("3.15.10", "3.15.9"));
    assert!(!newer("26.2.1", "26.2.1.0"));
}
#[test]
#[ignore = "requires a live WinGet source and an existing Windows profile"]
fn live_detection() {
    winget::check().unwrap();
    for p in Program::ALL {
        let local = packages::detect(p).unwrap();
        let latest = winget::latest(p).unwrap();
        println!("{p:?} {local:?} -> {latest}");
    }
}
