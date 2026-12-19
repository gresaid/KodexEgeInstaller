use crate::{Command, Event, Job, Program, packages, winget};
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
        winget::repair().map_err(|e| (true, e))
    } else {
        winget::check()
    };
    if let Err((can_repair, error)) = status {
        emit(Event::EnvironmentError(can_repair, error));
        return;
    }
    for program in [Program::Office, Program::Python] {
        match packages::detect(program) {
            Err(e) => emit(Event::Detected(program, vec![], Err(e))),
            Ok(installed) => {
                emit(Event::Stage(program, "Поиск версии в WinGet…".into()));
                emit(Event::Detected(program, installed, winget::latest(program)));
            }
        }
    }
}

fn execute(job: &Job, emit: &impl Fn(Event)) -> Result<String, Failure> {
    let p = job.program;
    emit(Event::Stage(
        p,
        format!("Загрузка и установка {}…", job.version),
    ));
    winget::install(job).map_err(Failure::Installer)?;
    emit(Event::Stage(p, "Проверка результата…".into()));
    let verified = packages::verify(job);
    match packages::detect(p) {
        Ok(installed) => emit(Event::Detected(p, installed, Ok(job.version.clone()))),
        Err(e) => emit(Event::Detected(p, vec![], Err(e))),
    }
    verified.map_err(Failure::Verification)?;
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
            tracing::info!(?e);
            if events.send(e).is_ok() {
                ctx.request_repaint();
            }
        };
        for command in commands {
            match command {
                Command::Scan => scan(false, &emit),
                Command::Repair => scan(true, &emit),
                Command::Run(jobs) => queue(jobs, &flag, &emit, |job| execute(job, &emit)),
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
            let jobs = [Program::Office, Program::Python].map(|program| Job {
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
            assert_eq!(count.get(), if stop { 1 } else { 2 });
            assert_eq!(results.get(), 2);
        }
    }
}
