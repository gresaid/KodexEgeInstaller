use std::time::{Duration, Instant};

use eframe::egui;

use crate::{Action, Job, Program};

pub enum WindowAction {
    None,
    CancelInstallation,
    Close,
}

pub struct Progress {
    job: Option<Job>,
    stage: String,
    output: String,
    last_update: Instant,
    sample: Option<(f64, f64, Instant)>,
    download: Option<(f64, f64)>,
    speed: Option<f64>,
    incomplete: usize,
    confirm_cancel: bool,
}

fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("winget-progress")
}

impl Progress {
    pub fn new() -> Self {
        Self {
            job: None,
            stage: "Подготовка к запуску WinGet…".into(),
            output: String::new(),
            last_update: Instant::now(),
            sample: None,
            download: None,
            speed: None,
            incomplete: 0,
            confirm_cancel: false,
        }
    }

    pub fn start(&mut self, job: Job) {
        *self = Self {
            job: Some(job),
            incomplete: self.incomplete,
            confirm_cancel: self.confirm_cancel,
            ..Self::new()
        };
    }

    pub fn stage(&mut self, program: Program, stage: &str) {
        if self.job.as_ref().is_some_and(|job| job.program == program) {
            self.stage = stage.into();
            self.last_update = Instant::now();
            self.sample = None;
            self.download = None;
            self.speed = None;
        }
    }

    pub fn result(&mut self, program: Program, result: &Result<String, String>) {
        self.incomplete += usize::from(result.is_err());
        let message = match result {
            Ok(message) | Err(message) => message,
        };
        self.stage(program, message);
    }

    pub fn output_for(&mut self, program: Program, text: String) {
        if self.job.as_ref().is_some_and(|job| job.program == program) {
            self.output(text);
        }
    }

    fn output(&mut self, text: String) {
        let now = Instant::now();
        self.download = download_sizes(&text);
        if let Some((done, total, speed)) = text.lines().last().and_then(curl_download) {
            self.download = Some((if total > 0.0 { done.min(total) } else { done }, total));
            self.sample = None;
            self.speed = Some(speed);
        } else if let Some((done, total)) = self.download {
            match self.sample {
                Some((previous, size, time)) if size == total && previous <= done => {
                    let elapsed = now.duration_since(time).as_secs_f64();
                    if done > previous && elapsed >= 0.5 {
                        self.speed = Some((done - previous) / elapsed);
                        self.sample = Some((done, total, now));
                    }
                }
                _ => {
                    self.sample = Some((done, total, now));
                    self.speed = None;
                }
            }
        } else {
            self.sample = None;
            self.speed = None;
        }
        self.output = display_output(&text);
        self.last_update = now;
    }

    pub fn succeeded(&self) -> bool {
        self.incomplete == 0
    }

    pub fn request_cancel(&mut self, ctx: &egui::Context) {
        self.confirm_cancel = true;
        ctx.send_viewport_cmd_to(viewport_id(), egui::ViewportCommand::Focus);
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        running: bool,
        cancelled: bool,
        completed: usize,
        total: usize,
    ) -> WindowAction {
        let mut action = WindowAction::None;
        ctx.show_viewport_immediate(
            viewport_id(),
            egui::ViewportBuilder::default()
                .with_title("Ход установки · WinGet")
                .with_inner_size([600., 600.])
                .with_min_inner_size([400., 300.])
                .with_close_button(!running),
            |ctx, class| {
                if class != egui::ViewportClass::EmbeddedWindow
                    && ctx.input(|input| input.viewport().close_requested())
                {
                    if running {
                        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    } else {
                        action = WindowAction::Close;
                    }
                }
                let draw = |ui: &mut egui::Ui| {
                    ui.heading(match &self.job {
                        Some(job) => format!("{} {}", job.program.name(), job.version),
                        None => "Установка программ".into(),
                    });
                    ui.label(&self.stage);
                    let elapsed = self.last_update.elapsed().as_secs();
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("Завершено {completed} из {total}"));
                        if self.incomplete > 0 {
                            ui.separator();
                            ui.label(format!(
                                "Было отменено или завершилось с ошибкой: {}",
                                self.incomplete
                            ));
                        }
                        if running {
                            ui.separator();
                            ui.label(format!("Без обновлений: {elapsed} с"));
                            if let Some(speed) = self.speed
                                && self.last_update.elapsed() < Duration::from_secs(5)
                            {
                                ui.separator();
                                if speed >= 1024.0_f64.powi(2) {
                                    ui.label(format!("≈ {:.1} МБ/с", speed / 1024.0_f64.powi(2)));
                                } else {
                                    ui.label(format!("≈ {:.0} КБ/с", speed / 1024.0));
                                }
                            }
                        }
                    });
                    if running && let Some((done, total)) = self.download {
                        ui.label(download_amounts(done, total));
                        if total > 0.0 {
                            ui.add(
                                egui::ProgressBar::new((done / total) as f32)
                                    .desired_width(ui.available_width())
                                    .show_percentage(),
                            );
                        }
                    }
                    if running {
                        if cancelled {
                            ui.label("Останавливаем загрузку и установку…");
                        } else if ui.button("Отменить").clicked() {
                            self.confirm_cancel = true;
                        }
                    }
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if self.output.is_empty() && running {
                                if self.download.is_none() && self.speed.is_none() {
                                    ui.label("Ожидание вывода установщика…");
                                }
                            } else {
                                ui.add(
                                    egui::Label::new(egui::RichText::new(&self.output))
                                        .wrap()
                                        .selectable(true),
                                );
                            }
                        });
                };
                if class == egui::ViewportClass::EmbeddedWindow {
                    egui::Window::new("Ход установки · WinGet").show(ctx, draw);
                } else {
                    egui::CentralPanel::default().show(ctx, draw);
                }
                if running && self.confirm_cancel && !cancelled {
                    let response = egui::Modal::new(egui::Id::unique("confirm-winget-cancel")).show(
                        ctx,
                        |ui| {
                            ui.set_max_width(360.);
                            ui.heading("Вы точно хотите отменить установку?");
                            ui.label("Если WinGet не ответит на отмену, его процессы будут остановлены принудительно. Прерванную установку может потребоваться запустить заново.");
                            if self.job.as_ref().is_some_and(|job| job.action == Action::Reinstall) {
                                ui.label("Если прежняя версия уже удалена, LibreOffice потребуется установить заново.");
                            }
                            ui.horizontal(|ui| {
                                if ui.button("Продолжить установку").clicked() {
                                    self.confirm_cancel = false;
                                }
                                if ui.button("Да, отменить").clicked() {
                                    self.confirm_cancel = false;
                                    action = WindowAction::CancelInstallation;
                                }
                            });
                        },
                    );
                    if response.should_close() {
                        self.confirm_cancel = false;
                    }
                }
            },
        );
        action
    }
}

fn download_amounts(done: f64, total: f64) -> String {
    fn size(mut bytes: f64) -> String {
        let mut unit = "Б";
        for next_unit in ["КБ", "МБ", "ГБ", "ТБ"] {
            if bytes < 1024.0 {
                break;
            }
            bytes /= 1024.0;
            unit = next_unit;
        }
        let value = format!("{bytes:.1}");
        let value = value.strip_suffix(".0").unwrap_or(&value).replace('.', ",");
        format!("{value} {unit}")
    }

    let done = size(done);
    if total > 0.0 {
        format!("Скачано {done} из {}", size(total))
    } else {
        format!("Скачано {done} · общий размер неизвестен")
    }
}

fn display_output(text: &str) -> String {
    text.lines()
        .filter(|line| {
            let line = line.trim_start();
            !line.starts_with("% Total")
                && !line.starts_with("Dload  Upload")
                && curl_download(line).is_none()
        })
        .map(|line| {
            if line.trim_start().starts_with(is_block) {
                line.trim_start_matches(|ch: char| is_block(ch) || ch.is_whitespace())
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn curl_download(line: &str) -> Option<(f64, f64, f64)> {
    // curl's default meter reports total size, downloaded bytes and current download speed.
    let columns: Vec<_> = line.split_whitespace().collect();
    let [
        percent,
        total,
        received_percent,
        received,
        sent_percent,
        _,
        _,
        _,
        _,
        elapsed,
        _,
        speed,
    ] = columns.as_slice()
    else {
        return None;
    };
    for value in [percent, received_percent, sent_percent] {
        value.parse::<u64>().ok()?;
    }
    if elapsed.bytes().filter(|&byte| byte == b':').count() != 2 && *elapsed != "--:--:--" {
        return None;
    }
    fn size(value: &str) -> Option<f64> {
        let power = match value.as_bytes().last()?.to_ascii_lowercase() {
            b'0'..=b'9' => 0,
            b'k' => 1,
            b'm' => 2,
            b'g' => 3,
            b't' => 4,
            b'p' => 5,
            _ => return None,
        };
        let digits = if power == 0 {
            value
        } else {
            &value[..value.len() - 1]
        };
        let amount = digits.parse::<f64>().ok()?;
        (amount.is_finite() && amount >= 0.0).then(|| amount * 1024.0_f64.powi(power))
    }
    Some((size(received)?, size(total)?, size(speed)?))
}

fn is_block(ch: char) -> bool {
    matches!(ch, '\u{2580}'..='\u{259f}')
}

fn download_sizes(text: &str) -> Option<(f64, f64)> {
    let line = text.lines().last()?;
    let (done, total) = line.rsplit_once('/')?;
    fn bytes(part: &str) -> Option<f64> {
        let mut words = part.split_whitespace().rev();
        let unit = match words.next()?.to_ascii_uppercase().as_str() {
            "B" | "BYTES" => 0,
            "KB" | "KIB" => 1,
            "MB" | "MIB" => 2,
            "GB" | "GIB" => 3,
            "TB" | "TIB" => 4,
            _ => return None,
        };
        let value = words.next()?.replace(',', ".").parse::<f64>().ok()?;
        (value.is_finite() && value >= 0.0).then(|| value * 1024.0_f64.powi(unit))
    }
    let (done, total) = (bytes(done)?, bytes(total)?);
    (total > 0.0 && done <= total).then_some((done, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_download_amounts_with_mixed_units() {
        assert_eq!(
            download_sizes("Downloading\n  █▒▒  256 KB / 1,5 MB"),
            Some((262_144.0, 1_572_864.0))
        );
        assert_eq!(download_sizes("Starting package install..."), None);
    }

    #[test]
    fn replaces_console_bars_without_losing_amounts_or_status() {
        let mut progress = Progress::new();
        progress.output("Downloading Python\n  ██▒  25.0 MB / 34.1 MB".into());
        assert_eq!(progress.output, "Downloading Python\n25.0 MB / 34.1 MB");
        assert_eq!(
            download_sizes(&progress.output),
            download_sizes("  ██▒  25.0 MB / 34.1 MB")
        );
        let (done, total) = progress.download.unwrap();
        assert_eq!(download_amounts(done, total), "Скачано 25 МБ из 34,1 МБ");

        progress.output("  ███  34.1 MB / 34.1 MB\nSuccessfully verified installer hash".into());
        assert_eq!(
            progress.output,
            "34.1 MB / 34.1 MB\nSuccessfully verified installer hash"
        );
        assert_eq!(download_sizes(&progress.output), None);
    }

    #[test]
    fn displays_curl_progress_and_speed_without_console_meter() {
        let mut progress = Progress::new();
        progress.start(Job {
            program: Program::Office,
            version: "26.8.3.1".into(),
            action: crate::Action::Install,
        });
        progress.output(
            "  % Total    % Received % Xferd  Average Speed   Time    Time     Time  Current\n                                 Dload  Upload   Total   Spent    Left  Speed\n 55  359M   55  198M    0     0  800k      0  0:07:39  0:04:13  0:03:26  910k"
                .into(),
        );
        assert_eq!(
            progress.download,
            Some((198.0 * 1_048_576.0, 359.0 * 1_048_576.0))
        );
        let (done, total) = progress.download.unwrap();
        assert_eq!(download_amounts(done, total), "Скачано 198 МБ из 359 МБ");
        assert_eq!(progress.speed, Some(910.0 * 1024.0));
        assert!(progress.output.is_empty());
        progress.output_for(Program::Python, "Вывод фоновой загрузки Python".into());
        assert_eq!(progress.speed, Some(910.0 * 1024.0));
        assert!(progress.output.is_empty());
        progress.output(
            "  0     0    0  512k    0     0   256k      0 --:--:--  0:00:02 --:--:--  256k".into(),
        );
        let (done, total) = progress.download.unwrap();
        assert_eq!(
            download_amounts(done, total),
            "Скачано 512 КБ · общий размер неизвестен"
        );
        progress.stage(Program::Office, "Проверка SHA-256");
        assert_eq!(progress.download, None);
        assert_eq!(progress.speed, None);
    }

    #[test]
    fn a_later_success_does_not_hide_an_earlier_failure() {
        let mut progress = Progress::new();
        let job = |program| Job {
            program,
            version: "1.0".into(),
            action: crate::Action::Install,
        };
        progress.start(job(Program::Python));
        progress.result(Program::Python, &Err("Failed".into()));
        progress.start(job(Program::PyCharm));
        progress.result(Program::PyCharm, &Ok("Installed".into()));
        assert!(!progress.succeeded());
    }
}
