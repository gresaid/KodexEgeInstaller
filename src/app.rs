use std::sync::atomic::Ordering;

use eframe::egui::{self, Color32, RichText, TextureHandle};

use crate::progress::WindowAction;
use crate::{Action, Command, EnvironmentIssue, Event, Job, Program};

struct Card {
    program: Program,
    installed: Vec<String>,
    latest: Option<String>,
    error: Option<String>,
    selected: bool,
    choice: Option<bool>,
    action: Action,
    stage: Option<String>,
    result: Option<Result<String, String>>,
    icon: Option<TextureHandle>,
}

impl Card {
    fn new(program: Program, icon: Option<TextureHandle>) -> Self {
        Self {
            program,
            installed: Vec::new(),
            latest: None,
            error: None,
            selected: false,
            choice: None,
            action: Action::Install,
            stage: Some("Проверка…".into()),
            result: None,
            icon,
        }
    }

    fn name(&self) -> &'static str {
        self.program.name()
    }

    fn description(&self) -> &'static str {
        match self.program {
            Program::Office => "Writer и Calc",
            Program::Python => "IDLE, pip и Tcl/Tk",
            Program::PyCharm => "2025.2",
        }
    }

    fn can_select(&self) -> bool {
        self.latest.is_some() && self.error.is_none()
    }

    fn ready_to_run(&self) -> bool {
        self.selected
            && self.can_select()
            && (self.installed.is_empty()
                || self.update_available()
                || (self.program == Program::Office && self.action == Action::Reinstall))
    }

    fn update_available(&self) -> bool {
        self.latest.as_ref().is_some_and(|latest| {
            !self.installed.is_empty()
                && self
                    .installed
                    .iter()
                    .all(|version| crate::newer(latest, version))
        })
    }
}

pub struct App {
    updates: crate::updates::Updates,
    log: Option<std::path::PathBuf>,
    worker: crate::worker::Worker,
    app_icon: Option<TextureHandle>,
    cards: [Card; Program::ALL.len()],
    busy: bool,
    running: bool,
    completed: usize,
    total: usize,
    environment: Option<(EnvironmentIssue, String)>,
    startup_scan: bool,
    repair_failed: bool,
    notice: Option<String>,
    confirm_repair: bool,
    progress: Option<crate::progress::Progress>,
}

fn texture(ctx: &egui::Context, name: &str, data: &[u8]) -> Option<TextureHandle> {
    let image = image::load_from_memory(data).ok()?.into_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Some(ctx.load_texture(
        name,
        egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw()),
        egui::TextureOptions::LINEAR,
    ))
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        log: std::io::Result<Option<std::path::PathBuf>>,
    ) -> Self {
        let (log, notice) = match log {
            Ok(path) => (path, None),
            Err(err) => (
                None,
                Some(format!(
                    "Журнал отключён. Не удалось открыть файл рядом с программой. {err}"
                )),
            ),
        };
        let ctx = &cc.egui_ctx;
        if let Ok(font) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
            let mut fonts = egui::FontDefinitions::default();
            fonts
                .font_data
                .insert("Segoe UI".into(), egui::FontData::from_owned(font).into());
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                family.insert(0, "Segoe UI".into());
            }
            ctx.set_fonts(fonts);
        }
        ctx.all_styles_mut(|style| {
            style.visuals.widgets.inactive.corner_radius = 8.into();
            style.spacing.item_spacing = egui::vec2(10.0, 8.0);
            style.spacing.button_padding = egui::vec2(14.0, 8.0);
        });
        let cards = [
            Card::new(
                Program::Office,
                texture(ctx, "office", include_bytes!("../assets/libreoffice.png")),
            ),
            Card::new(
                Program::Python,
                texture(ctx, "python", include_bytes!("../assets/python.png")),
            ),
            Card::new(
                Program::PyCharm,
                texture(ctx, "pycharm", include_bytes!("../assets/pycharm.png")),
            ),
        ];
        Self {
            worker: crate::worker::start(ctx.clone()),
            app_icon: texture(ctx, "app", include_bytes!("../assets/app.ico")),
            updates: crate::updates::Updates::new(ctx),
            cards,
            busy: true,
            running: false,
            completed: 0,
            total: 0,
            environment: None,
            startup_scan: true,
            repair_failed: false,
            notice,
            log,
            confirm_repair: false,
            progress: None,
        }
    }

    fn events(&mut self) {
        while let Ok(event) = self.worker.rx.try_recv() {
            match event {
                Event::EnvironmentError(issue, message) => {
                    self.environment = Some((issue, message));
                    if self.startup_scan && issue == EnvironmentIssue::WinGetUnavailable {
                        self.confirm_repair = true;
                    }
                    if issue == EnvironmentIssue::WinGetRepairFailed {
                        self.repair_failed = true;
                    }
                    for card in &mut self.cards {
                        card.stage = None;
                    }
                }
                Event::Detected(program, installed, latest) => {
                    self.repair_failed = false;
                    if let Some(card) = self.cards.iter_mut().find(|c| c.program == program) {
                        card.installed = installed;
                        card.stage = None;
                        card.result = None;
                        match latest {
                            Ok(version) => {
                                card.latest = Some(version);
                                card.error = None;
                                card.selected = card.choice.unwrap_or(card.installed.is_empty())
                                    && (card.installed.is_empty() || card.update_available());
                                card.action = Action::Install;
                            }
                            Err(error) => {
                                card.latest = None;
                                card.error = Some(error);
                                card.selected = false;
                            }
                        }
                    }
                }
                Event::Stage(program, stage) => {
                    if self.running
                        && let Some(progress) = &mut self.progress
                    {
                        progress.stage(program, &stage);
                    }
                    if let Some(card) = self.cards.iter_mut().find(|c| c.program == program) {
                        card.stage = Some(stage);
                    }
                }
                Event::Started(job) => {
                    if let Some(progress) = &mut self.progress {
                        let program = job.program;
                        progress.start(job);
                        if let Some(stage) = self
                            .cards
                            .iter()
                            .find(|card| card.program == program)
                            .and_then(|card| card.stage.as_deref())
                        {
                            progress.stage(program, stage);
                        }
                    }
                }
                Event::ProcessOutput(program, text) => {
                    if let Some(progress) = &mut self.progress {
                        progress.output_for(program, text);
                    }
                }
                Event::Result(program, result) => {
                    if let Some(progress) = &mut self.progress {
                        progress.result(program, &result);
                    }
                    if let Some(card) = self.cards.iter_mut().find(|c| c.program == program) {
                        card.stage = None;
                        card.choice = Some(false);
                        card.result = Some(result);
                        card.selected = false;
                    }
                    self.completed += 1;
                }
                Event::Done => {
                    self.startup_scan = false;
                    if self.running
                        && self.completed == self.total
                        && self
                            .progress
                            .as_ref()
                            .is_some_and(|progress| progress.succeeded())
                    {
                        self.progress = None;
                    }
                    self.busy = false;
                    self.running = false;
                    for card in &mut self.cards {
                        card.stage = None;
                    }
                }
            }
        }
    }

    fn scan(&mut self) {
        self.environment = None;
        self.notice = None;
        self.busy = true;
        self.running = false;
        for card in &mut self.cards {
            card.stage = Some("Проверка…".into());
            card.selected = false;
            card.latest = None;
            card.error = None;
        }
        if self.worker.tx.send(Command::Scan).is_err() {
            self.busy = false;
            self.notice = Some("Фоновая очередь недоступна.".into());
        }
    }

    fn run(&mut self) {
        let jobs: Vec<_> = self
            .cards
            .iter()
            .filter(|c| c.ready_to_run())
            .filter_map(|c| {
                Some(Job {
                    program: c.program,
                    version: c.latest.clone()?,
                    action: c.action,
                })
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        self.notice = None;
        self.total = jobs.len();
        self.completed = 0;
        self.worker.cancel.store(false, Ordering::SeqCst);
        for card in &mut self.cards {
            if card.selected {
                card.stage = Some("В очереди".into());
                card.result = None;
            }
        }
        self.busy = true;
        self.running = true;
        if self.worker.tx.send(Command::Run(jobs)).is_err() {
            self.busy = false;
            self.running = false;
            self.notice = Some("Фоновая очередь недоступна.".into());
        } else {
            self.progress = Some(crate::progress::Progress::new());
        }
    }

    fn cancel_installation(&mut self) {
        self.worker.cancel.store(true, Ordering::SeqCst);
    }
}

fn muted(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(
        RichText::new(text)
            .size(13.0)
            .color(ui.visuals().weak_text_color()),
    );
}

fn accent() -> Color32 {
    Color32::from_rgb(37, 99, 235)
}

impl App {
    fn draw_card(ui: &mut egui::Ui, card: &mut Card, busy: bool) {
        let selectable = !busy
            && card.can_select()
            && (card.installed.is_empty()
                || card.update_available()
                || card.program == Program::Office);
        let sense = if selectable {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        };
        let card_response = ui
            .scope_builder(egui::UiBuilder::new().sense(sense), |ui| {
                Self::draw_card_contents(ui, card, selectable);
            })
            .response;
        if selectable
            && card_response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
        {
            card.selected = !card.selected;
            card.choice = Some(card.selected);
        }
    }

    fn draw_card_contents(ui: &mut egui::Ui, card: &mut Card, selectable: bool) {
        let selected = card.selected;
        let border = if selected {
            accent()
        } else {
            ui.visuals().widgets.noninteractive.bg_stroke.color
        };
        let fill = ui.visuals().faint_bg_color;
        egui::Frame::new()
            .fill(fill)
            .stroke(egui::Stroke::new(1.0, border))
            .corner_radius(12)
            .inner_margin(16)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    if let Some(icon) = &card.icon {
                        ui.add(egui::Image::new((icon.id(), egui::vec2(38.0, 38.0))));
                    } else {
                        ui.label(
                            RichText::new(card.name().chars().next().unwrap_or('?').to_string())
                                .size(26.0)
                                .color(accent()),
                        );
                    }
                    ui.vertical(|ui| {
                        ui.set_max_width(240.0);
                        ui.label(RichText::new(card.name()).size(19.0).strong());
                        muted(ui, card.description());
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                selectable,
                                egui::Checkbox::without_text(&mut card.selected),
                            )
                            .changed()
                        {
                            card.choice = Some(card.selected);
                        }
                    });
                });
                ui.add_space(6.0);
                if let Some(stage) = &card.stage {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(stage);
                    });
                } else if let Some(error) = &card.error {
                    ui.colored_label(
                        Color32::from_rgb(210, 82, 65),
                        format!("Проверка не завершена: {error}"),
                    );
                } else if card.latest.is_none() {
                    muted(ui, "Проверка недоступна");
                } else if card.installed.is_empty() {
                    ui.colored_label(ui.visuals().weak_text_color(), "Не установлено");
                    if let Some(latest) = &card.latest {
                        muted(ui, format!("Доступна версия {latest}"));
                    }
                } else {
                    ui.colored_label(
                        Color32::from_rgb(42, 155, 106),
                        format!("Установлено: {}", card.installed.join(", ")),
                    );
                    if let Some(latest) = &card.latest {
                        muted(ui, format!("Доступная версия: {latest}"));
                    }
                    if card.selected {
                        let mut show_update = false;
                        if card.update_available() {
                            let latest = card.latest.as_deref().unwrap_or_default();
                            let same_branch = card.program != Program::Python
                                || card
                                    .installed
                                    .iter()
                                    .any(|v| v.split('.').take(2).eq(latest.split('.').take(2)));
                            if card.action != Action::Reinstall {
                                card.action = if same_branch {
                                    Action::Update
                                } else {
                                    Action::Install
                                };
                            }
                            show_update = same_branch;
                        }
                        if show_update || card.program == Program::Office {
                            ui.separator();
                        }
                        if show_update {
                            ui.radio_value(&mut card.action, Action::Update, "Обновить до доступной версии");
                        }
                        if card.program == Program::Office {
                            ui.radio_value(&mut card.action, Action::Reinstall, "Переустановить")
                                .on_hover_text("Удалить установленный LibreOffice и установить доступную версию.");
                        }
                    }
                }
                if let Some(result) = &card.result {
                    ui.separator();
                    match result {
                        Ok(message) => {
                            ui.colored_label(Color32::from_rgb(42, 155, 106), message);
                        }
                        Err(message) => {
                            let warn = message.starts_with("Требуется проверка");
                            ui.colored_label(
                                if warn {
                                    ui.visuals().warn_fg_color
                                } else {
                                    ui.visuals().error_fg_color
                                },
                                message,
                            );
                        }
                    }
                }
            });
    }
}

impl eframe::App for App {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.events();
        let ctx = ui.ctx().clone();
        let updating = self.updates.ui(&ctx, self.busy || self.confirm_repair);
        egui::Frame::new()
            .fill(ui.visuals().panel_fill)
            .inner_margin(20)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                if updating {
                    ui.disable();
                }
                ui.horizontal(|ui| {
                    if let Some(icon) = &self.app_icon {
                        ui.add(egui::Image::new((icon.id(), egui::vec2(38.0, 38.0))));
                    }
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Установка программ").size(23.0).strong());
                        ui.horizontal_wrapped(|ui| {
                            muted(ui, "Подготовка к ЕГЭ по информатике");
                            if ui.link("Канал в Telegram").clicked() {
                                crate::open("https://t.me/infocodex".as_ref());
                            }
                        });
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.updates.version(ui)
                    });
                });
                ui.add_space(14.0);
                if let Some((issue, message)) = &self.environment {
                    egui::Frame::new()
                        .fill(ui.visuals().faint_bg_color)
                        .corner_radius(10)
                        .inner_margin(12)
                        .show(ui, |ui| {
                            ui.colored_label(Color32::from_rgb(210, 82, 65), message);
                            if *issue != EnvironmentIssue::System {
                                ui.horizontal(|ui| {
                                    if ui.button("Восстановить WinGet").clicked() {
                                        self.confirm_repair = true;
                                    }
                                    if self.repair_failed && ui.button("App Installer").clicked() {
                                        crate::open_store();
                                    }
                                });
                            }
                        });
                    ui.add_space(8.0);
                }
                let available = (ui.available_height() - 72.0).max(100.0);
                egui::ScrollArea::vertical()
                    .max_height(available)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        for card in &mut self.cards {
                            Self::draw_card(ui, card, self.busy || self.environment.is_some());
                            ui.add_space(5.0);
                        }
                        if let Some(notice) = &self.notice {
                            ui.colored_label(Color32::from_rgb(210, 82, 65), notice);
                        }
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    if self.running {
                        muted(
                            ui,
                            format!("Завершено {} из {}", self.completed, self.total),
                        );
                    } else {
                        let count = self.cards.iter().filter(|c| c.selected).count();
                        muted(ui, format!("Выбрано программ: {count}"));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.running {
                            if ui
                                .add_enabled(
                                    !self.worker.cancel.load(Ordering::Acquire),
                                    egui::Button::new("Отменить"),
                                )
                                .clicked()
                                && let Some(progress) = &mut self.progress
                            {
                                progress.request_cancel(&ctx);
                            }
                        } else {
                            let selected = self.cards.iter().any(Card::ready_to_run);
                            if ui
                                .add_enabled(
                                    !self.busy && selected && self.environment.is_none(),
                                    egui::Button::new(
                                        RichText::new("Установить").color(Color32::WHITE).strong(),
                                    )
                                    .fill(accent()),
                                )
                                .clicked()
                            {
                                self.run();
                            }
                            if ui
                                .add_enabled(!self.busy, egui::Button::new("Проверить"))
                                .clicked()
                            {
                                self.updates.check(&ctx);
                                self.scan();
                            }
                        }
                        if let Some(path) = &self.log
                            && ui.button("Журнал").clicked()
                        {
                            crate::open(path.as_os_str());
                        }
                    });
                });
            });
        if self.confirm_repair {
            egui::Modal::new(egui::Id::unique("repair")).show(&ctx, |ui| { ui.set_max_width(360.); ui.heading("Восстановление WinGet");
                ui.label("Восстановление WinGet откроется в PowerShell. Подтвердите запрос прав администратора Windows.");
                ui.horizontal(|ui| {
                    if !self.busy && ui.button("Восстановить").clicked() {
                        self.confirm_repair = false;
                        self.busy = true;
                        for card in &mut self.cards {card.stage=Some("Восстановление WinGet…".into());}
                        self.environment = None;
                        if self.worker.tx.send(Command::Repair).is_err() {
                            self.busy = false;
                            self.notice = Some("Фоновая очередь недоступна.".into());
                        }
                    }
                    if ui.button("Отмена").clicked() { self.confirm_repair = false; }
                });
            });
        }
        if self.busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        if self.running && ctx.input(|input| input.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        if let Some(progress) = &mut self.progress {
            match progress.show(
                &ctx,
                self.running,
                self.worker.cancel.load(Ordering::Acquire),
                self.completed,
                self.total,
            ) {
                WindowAction::None => {}
                WindowAction::CancelInstallation => self.cancel_installation(),
                WindowAction::Close => self.progress = None,
            }
        }
    }
}
