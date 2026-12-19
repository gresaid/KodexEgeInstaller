use eframe::egui;
use semver::Version;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::Write, os::windows::process::CommandExt, process::Command, sync::mpsc, time::Duration,
};
use tempfile::TempDir;

const API: &str = "https://api.github.com/repos/gresaid/KodexEgeInstaller/releases/latest";
const DOWNLOAD: &str = "https://github.com/gresaid/KodexEgeInstaller/releases/download";
const EXE: &str = "KodexEgeInstaller.exe";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
type Result<T> = std::result::Result<T, String>;

#[derive(Clone)]
struct Release {
    version: Version,
    hash: String,
    size: u64,
}

fn parse(data: &Value) -> Result<Option<Release>> {
    if data["draft"] != false || data["prerelease"] != false {
        return Ok(None);
    }
    let version = data["tag_name"]
        .as_str()
        .and_then(|s| s.strip_prefix('v'))
        .and_then(|s| Version::parse(s).ok())
        .ok_or("Некорректная версия релиза")?;
    if !version.pre.is_empty()
        || !version.build.is_empty()
        || version <= Version::parse(CURRENT).map_err(|e| e.to_string())?
    {
        return Ok(None);
    }
    let asset = data["assets"]
        .as_array()
        .and_then(|list| {
            list.iter()
                .find(|a| a["name"] == EXE && a["state"] == "uploaded")
        })
        .ok_or("В релизе нет EXE")?;
    let hash = asset["digest"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("Нет SHA-256 для проверки файла")?
        .to_ascii_lowercase();
    let size = asset["size"]
        .as_u64()
        .filter(|s| (1..=128 * 1024 * 1024).contains(s))
        .ok_or("Недопустимый размер файла")?;
    Ok(Some(Release {
        version,
        hash,
        size,
    }))
}

fn client(seconds: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(seconds)))
        .user_agent(concat!("KodexEgeInstaller/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn check() -> Result<Option<Release>> {
    let mut response = match client(12).get(API).call() {
        Ok(r) => r,
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(_) => return Err("Не удалось проверить GitHub Releases".into()),
    };
    let data = response
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    parse(&serde_json::from_slice(&data).map_err(|_| "Некорректный ответ GitHub")?)
}

fn verify(bytes: &[u8], release: &Release) -> Result<()> {
    let digest = Sha256::digest(bytes);
    let hex = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .concat();
    if bytes.len() as u64 != release.size || hex != release.hash {
        return Err("Размер или SHA-256 не совпадает. Обновление отменено.".into());
    }
    Ok(())
}

fn download(release: &Release) -> Result<TempDir> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = tempfile::Builder::new()
        .prefix(".kodex-")
        .tempdir_in(exe.parent().ok_or("Не найдена папка программы")?)
        .map_err(|_| "Нет доступа к папке программы для записи")?;
    let bytes = client(180)
        .get(format!("{DOWNLOAD}/v{}/{EXE}", release.version))
        .call()
        .map_err(|_| "Не удалось скачать обновление")?
        .body_mut()
        .with_config()
        .limit(release.size + 1)
        .read_to_vec()
        .map_err(|_| "Ошибка загрузки обновления")?;
    verify(&bytes, release)?;
    let mut file =
        std::fs::File::create_new(dir.path().join("new.exe")).map_err(|e| e.to_string())?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| e.to_string())?;
    Ok(dir)
}

fn replace(dir: TempDir, hash: &str) -> std::io::Result<()> {
    Command::new(crate::system_tool("powershell.exe"))
        .creation_flags(0x08000000)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("replace.ps1"),
        ])
        .env("KODEX_EXE", std::env::current_exe()?)
        .env("KODEX_DIR", dir.path())
        .env("KODEX_HASH", hash)
        .env("KODEX_PID", std::process::id().to_string())
        .spawn()?;
    let _ = dir.keep();
    Ok(())
}

enum State {
    Checking,
    Idle,
    Available(Release),
    Downloaded(TempDir, String),
    Error(String),
}
pub struct Updates {
    tx: mpsc::Sender<State>,
    rx: mpsc::Receiver<State>,
    state: State,
    downloading: bool,
}

impl Updates {
    pub fn new(ctx: &egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut this = Self {
            tx,
            rx,
            state: State::Idle,
            downloading: false,
        };
        this.check(ctx);
        this
    }
    fn task(&self, ctx: &egui::Context, job: impl FnOnce() -> Result<State> + Send + 'static) {
        let ctx = ctx.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(job().unwrap_or_else(State::Error));
            ctx.request_repaint();
        });
    }
    pub fn check(&mut self, ctx: &egui::Context) {
        if matches!(self.state, State::Checking) || self.downloading {
            return;
        }
        self.state = State::Checking;
        self.task(ctx, || Ok(check()?.map_or(State::Idle, State::Available)));
    }
    pub fn ui(&mut self, ctx: &egui::Context, busy: bool) -> bool {
        if let Ok(state) = self.rx.try_recv() {
            self.downloading = false;
            self.state = match state {
                State::Downloaded(dir, hash) => match replace(dir, &hash) {
                    Ok(()) => {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        return true;
                    }
                    Err(e) => State::Error(e.to_string()),
                },
                other => other,
            };
        }
        if self.downloading {
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            egui::Modal::new(egui::Id::unique("loading")).show(ctx, |ui| {
                ui.spinner();
                ui.label("Загрузка и проверка обновления…");
            });
            return true;
        }
        if busy {
            return false;
        }
        if let State::Available(release) = &self.state {
            let release = release.clone();
            egui::Modal::new(egui::Id::unique("update")).show(ctx,|ui|{
                ui.set_max_width(350.);
                ui.heading(format!("Доступна версия {}",release.version));
                ui.label(format!("Установлена версия {CURRENT}. Скачать обновление с GitHub и перезапустить программу?"));
                ui.horizontal(|ui|{
                    if ui.button("Обновить").clicked(){
                        self.state=State::Idle;
                        self.downloading=true;
                        self.task(ctx,move||Ok(State::Downloaded(download(&release)?,release.hash)));
                    }
                    if ui.button("Позже").clicked(){self.state=State::Idle;}
                });
            });
            return true;
        }
        false
    }
    pub fn version(&self, ui: &mut egui::Ui) {
        let text = format!("v{CURRENT}");
        if let State::Error(msg) = &self.state {
            ui.colored_label(ui.visuals().warn_fg_color, format!("{text} !"))
                .on_hover_text(msg);
        } else {
            ui.weak(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn fixture() -> Value {
        json!({"tag_name":"v99.0.0","draft":false,"prerelease":false,"assets":[{"name":EXE,"state":"uploaded","size":3,"digest":"sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}]})
    }
    #[test]
    fn newer_release_requires_exact_asset_and_hash() {
        let mut data = fixture();
        let release = parse(&data).unwrap().unwrap();
        assert!(verify(b"abc", &release).is_ok());
        assert!(verify(b"abd", &release).is_err());
        data["assets"][0]["digest"] = Value::Null;
        assert!(parse(&data).is_err());
        data["assets"][0]["name"] = json!("other.exe");
        assert!(parse(&data).is_err());
    }
    #[test]
    fn ignores_old_current_and_preview_releases() {
        let mut data = fixture();
        for tag in ["v0.0.1", &format!("v{CURRENT}"), "v99.0.0-beta.1"] {
            data["tag_name"] = json!(tag);
            assert!(parse(&data).unwrap().is_none());
        }
        for flag in ["draft", "prerelease"] {
            let mut data = fixture();
            data[flag] = json!(true);
            assert!(parse(&data).unwrap().is_none());
        }
    }

    #[test]
    #[ignore = "network access to GitHub"]
    fn github_api() {
        check().unwrap();
    }

    #[test]
    fn replacement_and_rollback() {
        use std::fs;
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("test file.exe");
        for code in [0, 1] {
            let staging = root.path().join("staging");
            fs::create_dir(&staging).unwrap();
            let source = root.path().join("dummy.rs");
            fs::write(
                &source,
                format!("fn main() {{std::process::exit({code});}}"),
            )
            .unwrap();
            let next = staging.join("new.exe");
            assert!(
                Command::new("rustc")
                    .args(["-C", "debuginfo=0", "-C", "strip=symbols"])
                    .arg(&source)
                    .arg("-o")
                    .arg(root.path().join("dummy.exe"))
                    .status()
                    .unwrap()
                    .success()
            );
            fs::copy(root.path().join("dummy.exe"), &next).unwrap();
            let bytes = fs::read(&next).unwrap();
            fs::write(&exe, b"original").unwrap();
            let hash = Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .concat();
            let output = Command::new(crate::system_tool("powershell.exe"))
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    include_str!("replace.ps1"),
                ])
                .env("KODEX_EXE", &exe)
                .env("KODEX_DIR", &staging)
                .env("KODEX_HASH", hash)
                .env("KODEX_PID", "2147483647")
                .env("KODEX_TEST", "1")
                .output()
                .unwrap();
            assert_eq!(
                output.status.success(),
                code == 0,
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                fs::read(&exe).unwrap(),
                if code == 0 {
                    bytes
                } else {
                    b"original".to_vec()
                }
            );
            assert!(!staging.exists());
        }
    }
}
