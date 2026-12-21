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
    #[error("Ошибка подготовки установщика. {0}")]
    Download(String),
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
    let installation = winget::install(
        job,
        cancel,
        |stage| emit(Event::Stage(p, stage.into())),
        |text| emit(Event::ProcessOutput(p, text)),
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
    prepare: impl Fn(&Job) -> Result<(), Failure> + Send,
    run: impl Fn(&Job) -> Result<String, Failure>,
) {
    std::thread::scope(|scope| {
        let (ready, prepared) = mpsc::channel();
        let download_jobs = &jobs;
        scope.spawn(move || {
            for job in download_jobs {
                let result = if cancel.load(Ordering::Acquire) {
                    Err(Failure::Cancelled)
                } else {
                    prepare(job)
                };
                if ready.send(result).is_err() {
                    break;
                }
            }
        });
        for job in &jobs {
            emit(Event::Started(job.clone()));
            let preparation = prepared
                .recv()
                .unwrap_or_else(|error| Err(Failure::Download(error.to_string())));
            let result = if cancel.load(Ordering::Acquire) {
                Err(Failure::Cancelled)
            } else {
                preparation.and_then(|()| run(job))
            };
            emit(Event::Result(
                job.program,
                result.map_err(|e| e.to_string()),
            ));
        }
    });
}

pub fn start(ctx: eframe::egui::Context) -> Worker {
    let (tx, commands) = mpsc::channel();
    let (events, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    std::thread::spawn(move || {
        let emit = |e: Event| {
            if !matches!(e, Event::ProcessOutput(..)) {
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
                Command::Run(jobs) => queue(
                    jobs,
                    &flag,
                    &emit,
                    |job| {
                        let program = job.program;
                        winget::prepare(
                            job,
                            &flag,
                            |stage| emit(Event::Stage(program, stage.into())),
                            |text| emit(Event::ProcessOutput(program, text)),
                        )
                        .map_err(Failure::Download)
                    },
                    |job| execute(job, &flag, &emit),
                ),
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
                &|event| {
                    if matches!(event, Event::Result(..)) {
                        results.set(results.get() + 1);
                    }
                },
                |_| Ok(()),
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

    #[test]
    fn downloads_the_next_package_during_installation() {
        let jobs = [Program::Office, Program::Python].map(|program| Job {
            program,
            version: "1.0".into(),
            action: crate::Action::Install,
        });
        let (installing, first_install) = mpsc::channel();
        let (downloaded, next_download) = mpsc::channel();
        let timeout = std::time::Duration::from_secs(5);
        queue(
            jobs.into(),
            &AtomicBool::new(false),
            &|event| {
                if let Event::Result(_, result) = event {
                    result.unwrap();
                }
            },
            move |job| {
                if job.program == Program::Python {
                    first_install.recv_timeout(timeout).unwrap();
                    downloaded.send(()).unwrap();
                }
                Ok(())
            },
            |job| {
                if job.program == Program::Office {
                    installing.send(()).unwrap();
                    next_download.recv_timeout(timeout).unwrap();
                }
                Ok("Installed".into())
            },
        );
    }
}
