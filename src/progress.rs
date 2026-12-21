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

    pub fn output(&mut self, text: String) {
        let now = Instant::now();
        if let Some((done, total)) = download_sizes(&text) {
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
                            if let (Some(speed), Some((_, _, sampled))) = (self.speed, self.sample)
                                && sampled.elapsed() < Duration::from_secs(5)
                            {
                                ui.separator();
                                ui.label(format!("≈ {:.1} МБ/с", speed / 1024.0_f64.powi(2)));
                            }
                        }
                    });
                    if running && let Some((done, total)) = download_sizes(&self.output) {
                        ui.add(
                            egui::ProgressBar::new((done / total) as f32)
                                .desired_width(ui.available_width())
                                .show_percentage(),
                        );
                    }
                    if running {
                        if cancelled {
                            ui.label("Останавливаем WinGet…");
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
                                ui.label("Ожидание вывода WinGet…");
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

fn display_output(text: &str) -> String {
    text.lines()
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

        progress.output("  ███  34.1 MB / 34.1 MB\nSuccessfully verified installer hash".into());
        assert_eq!(
            progress.output,
            "34.1 MB / 34.1 MB\nSuccessfully verified installer hash"
        );
        assert_eq!(download_sizes(&progress.output), None);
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
