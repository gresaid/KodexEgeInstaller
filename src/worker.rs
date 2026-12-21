use crate::{Command, EnvironmentIssue, Event, Job, Program, packages, winget};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, Sender},
};

pub struct Worker {
    pub tx: Sender<Command>,
    pub rx: Receiver<Event>,
    pub cancel: Arc<AtomicBool>,
}
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("Отменено до запуска установщика.")]
    Cancelled,
    #[error("{0}")]
    Installer(String),
    #[error("Требуется проверка. {0}")]
    Verification(String),
}
fn scan(repair: bool, emit: &impl Fn(Event)) {
    let status = if repair {
        winget::repair().map_err(|message| (EnvironmentIssue::WinGetRepairFailed, message))
    } else {
        winget::check()
    };
    if let Err((issue, message)) = status {
        emit(Event::EnvironmentError(issue, message));
        return;
    }
    for program in Program::ALL {
        match packages::detect(program) {
            Err(e) => emit(Event::Detected(program, vec![], Err(e))),
            Ok(installed) => {
                emit(Event::Stage(program, "Поиск версии в WinGet…".into()));
                emit(Event::Detected(program, installed, winget::latest(program)));
            }
        }
    }
}

fn execute(
    job: &Job,
    cancel: &AtomicBool,
    emit: &(impl Fn(Event) + Sync),
) -> Result<String, Failure> {
    let p = job.program;
    emit(Event::Started(job.clone()));
    let installation = winget::install(
        job,
        cancel,
        |stage| emit(Event::Stage(p, stage.into())),
        |text| emit(Event::WinGetOutput(text)),
    )
    .map_err(Failure::Installer);
    let result = installation.and_then(|()| {
        emit(Event::Stage(p, "Проверка результата…".into()));
        packages::verify(job).map_err(Failure::Verification)
    });
    if !matches!(result, Err(Failure::Installer(_))) || cancel.load(Ordering::Acquire) {
        match packages::detect(p) {
            Ok(installed) => emit(Event::Detected(p, installed, Ok(job.version.clone()))),
            Err(e) => emit(Event::Detected(p, vec![], Err(e))),
        }
    }
    if p == Program::PyCharm
        && let Err(Failure::Verification(error)) = &result
    {
        tracing::warn!(version = %job.version, %error, "Не удалось проверить установку PyCharm");
        return Ok(format!("WinGet завершил установку версии {}.", job.version));
    }
    result?;
    if p == Program::Office {
        return Ok(format!(
            "Версия {} установлена. Writer и Calc найдены, ярлыки проверены, политика обновлений записана.",
            job.version
        ));
    }
    Ok(format!("Версия {} установлена и проверена.", job.version))
}

fn queue(
    jobs: Vec<Job>,
    cancel: &AtomicBool,
    emit: &impl Fn(Event),
    run: impl Fn(&Job) -> Result<String, Failure>,
) {
    for job in jobs {
        let result = if cancel.load(Ordering::Acquire) {
            Err(Failure::Cancelled)
        } else {
            run(&job)
        };
        emit(Event::Result(
            job.program,
            result.map_err(|e| e.to_string()),
        ));
    }
}

pub fn start(ctx: eframe::egui::Context) -> Worker {
    let (tx, commands) = mpsc::channel();
    let (events, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    std::thread::spawn(move || {
        let emit = |e: Event| {
            if !matches!(e, Event::WinGetOutput(_)) {
                tracing::info!(?e);
            }
            if events.send(e).is_ok() {
                ctx.request_repaint();
            }
        };
        for command in commands {
            match command {
                Command::Scan => scan(false, &emit),
                Command::Repair => scan(true, &emit),
                Command::Run(jobs) => queue(jobs, &flag, &emit, |job| execute(job, &flag, &emit)),
            }
            emit(Event::Done);
        }
    });
    let _ = tx.send(Command::Scan);
    Worker { tx, rx, cancel }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    #[test]
    fn queue_continues_after_error_but_honours_cancellation() {
        for stop in [false, true] {
            let cancel = AtomicBool::new(false);
            let jobs = Program::ALL.map(|program| Job {
                program,
                version: "1.0".into(),
                action: crate::Action::Install,
            });
            let count = Cell::new(0);
            let results = Cell::new(0);
            queue(
                jobs.into(),
                &cancel,
                &|_| results.set(results.get() + 1),
                |_| {
                    count.set(count.get() + 1);
                    cancel.store(stop, Ordering::Release);
                    Err(Failure::Installer("test".into()))
                },
            );
            assert_eq!(count.get(), if stop { 1 } else { Program::ALL.len() });
            assert_eq!(results.get(), Program::ALL.len());
        }
    }
}
