use crate::{Action, EnvironmentIssue, Job, Program};
use std::process::{Command, ExitStatus, Output};
use std::sync::atomic::{AtomicBool, Ordering};

const OFFICE_ID: &str = "TheDocumentFoundation.LibreOffice";
const PYCHARM_ID: &str = "JetBrains.PyCharm.Community";
const REPAIR_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'

# Capture the error state before running the official commands.
$before = '$keiPreviousError = $Error[0]'
$bootstrap = @'
$progressPreference = 'silentlyContinue'
Write-Host "Installing WinGet PowerShell module from PSGallery..."
Install-PackageProvider -Name NuGet -Force | Out-Null
Install-Module -Name Microsoft.WinGet.Client -Force -Repository PSGallery | Out-Null
Write-Host "Using Repair-WinGetPackageManager cmdlet to bootstrap WinGet..."
Repair-WinGetPackageManager -AllUsers
Write-Host "Done."
'@

$after = @'
if ($Error[0] -and $Error[0] -ne $keiPreviousError) {
    [void](Read-Host 'Нажмите Enter, чтобы вернуться к установщику')
    exit 1
}
'@

$script = $before, $bootstrap, $after -join [Environment]::NewLine
$encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($script))
$shell = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'PowerShell\7\pwsh.exe'
if (!(Test-Path -LiteralPath $shell -PathType Leaf)) {
    $shell = Join-Path $PSHOME 'powershell.exe'
}
$process = Start-Process -FilePath $shell -WorkingDirectory $PSHOME -ArgumentList '-NoLogo', '-EncodedCommand', $encoded -Verb RunAs -WindowStyle Normal -Wait -PassThru
exit $process.ExitCode
"#;

fn command(name: &str) -> Command {
    let path = match name {
        "winget.exe" => {
            std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default())
                .join(r"Microsoft\WindowsApps\winget.exe")
        }
        _ => crate::system_tool(name),
    };
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

fn run(cmd: &mut Command) -> Result<Output, String> {
    cmd.output()
        .map_err(|e| format!("Не удалось запустить процесс: {e}"))
}

fn output_text(output: &Output) -> String {
    // WinGet writes UTF-8 when its output is redirected.
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn failure(status: ExitStatus) -> String {
    let code = status.code().map_or_else(
        || "неизвестен".to_owned(),
        |v| format!("0x{:08X}", v as u32),
    );
    let detail = match status.code().map(|v| v as u32) {
        Some(0x8A150011) => "Контрольная сумма не совпала. Установка остановлена.",
        Some(0x80070070 | 112) => "Освободите место на диске и повторите попытку.",
        Some(0x80070BC2 | 3010) => "Требуется перезагрузка Windows. После неё повторите проверку.",
        Some(0x8A150010) => "Нет подходящего установщика для этого компьютера.",
        Some(0x80072EE7 | 0x80072EFD) => "Проверьте подключение к интернету.",
        _ => "Проверьте доступность источника и повторите попытку.",
    };
    format!("{detail} Код {code}.")
}

fn winget() -> Command {
    command("winget.exe")
}

/// Check the minimum supported OS build and whether WinGet starts.
pub fn check() -> Result<(), (EnvironmentIssue, String)> {
    let system = EnvironmentIssue::System;
    if !cfg!(windows) {
        return Err((system, "Поддерживается только Windows 10 и 11 x64.".into()));
    }
    if std::env::consts::ARCH != "x86_64" {
        return Err((system, "Требуется Windows x64.".into()));
    }
    let build = run(command("reg.exe").args([
        "query",
        r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "/v",
        "CurrentBuildNumber",
    ]))
    .ok()
    .and_then(|o| {
        output_text(&o)
            .split_whitespace()
            .last()
            .and_then(|s| s.parse::<u32>().ok())
    });
    match build {
        Some(n) if n >= 17763 => {}
        Some(_) => return Err((system, "Требуется Windows 10 версии 1809 или новее.".into())),
        None => return Err((system, "Не удалось определить сборку Windows.".into())),
    }
    check_cli().map_err(|message| (EnvironmentIssue::WinGetUnavailable, message))
}

fn check_cli() -> Result<(), String> {
    match run(winget().arg("--version")) {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(format!("WinGet не запускается. {}", failure(o.status))),
        Err(_) => Err("WinGet отсутствует или не зарегистрирован.".into()),
    }
}

/// Invoke Microsoft's repair mechanism after the user consents.
pub fn repair() -> Result<(), String> {
    let o = run(command("powershell.exe").args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        REPAIR_SCRIPT,
    ]))?;
    check_cli().map_err(|message| {
        if !o.status.success() {
            tracing::warn!(stderr = %String::from_utf8_lossy(&o.stderr).trim(), "Ошибка восстановления WinGet");
            return format!("PowerShell завершил восстановление с ошибкой. {message}");
        }
        format!("После восстановления WinGet недоступен. {message}")
    })
}

fn numeric_version(s: &str) -> Option<Vec<u32>> {
    if !s.contains('.') || s.len() > 48 {
        return None;
    }
    s.split('.')
        .map(|part| {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                None
            } else {
                part.parse::<u32>().ok()
            }
        })
        .collect()
}

fn versions_from_show(text: &str) -> Vec<String> {
    let mut versions: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|s| numeric_version(s).is_some())
        .map(str::to_owned)
        .collect();
    versions.sort_by_key(|s| std::cmp::Reverse(numeric_version(s).unwrap_or_default()));
    versions.dedup();
    versions
}

fn python_ids(text: &str) -> Vec<String> {
    let mut ids: Vec<_> = text
        .split_whitespace()
        .filter_map(|word| {
            let suffix = word.strip_prefix("Python.Python.")?;
            let n = numeric_version(suffix)?;
            (n.len() == 2 && n[0] == 3).then(|| word.to_owned())
        })
        .collect();
    ids.sort_by_key(|id| {
        std::cmp::Reverse(
            numeric_version(id.trim_start_matches("Python.Python.")).unwrap_or_default(),
        )
    });
    ids.dedup();
    ids
}

fn show_versions(id: &str) -> Result<Vec<String>, String> {
    let o = run(winget().args([
        "show",
        "--id",
        id,
        "--exact",
        "--source",
        "winget",
        "--versions",
        "--accept-source-agreements",
        "--disable-interactivity",
    ]))?;
    if !o.status.success() {
        return Err(format!(
            "Не удалось получить версии {id}. {}",
            failure(o.status)
        ));
    }
    Ok(versions_from_show(&output_text(&o)))
}

fn show_package(id: &str, version: &str) -> Result<Output, String> {
    let mut cmd = winget();
    cmd.args([
        "show",
        "--id",
        id,
        "--exact",
        "--source",
        "winget",
        "--version",
        version,
        "--architecture",
        "x64",
        "--accept-source-agreements",
        "--disable-interactivity",
    ]);
    if id.starts_with("Python.") || id == PYCHARM_ID {
        cmd.args(["--scope", "user"]);
    }
    run(&mut cmd)
}

fn compatible(id: &str, version: &str) -> Result<bool, String> {
    let o = show_package(id, version)?;
    if o.status.success() {
        Ok(true)
    } else if o
        .status
        .code()
        .is_some_and(|code| code as u32 == 0x8A150010)
    {
        Ok(false)
    } else {
        Err(format!(
            "Не удалось проверить совместимость {id}. {}",
            failure(o.status)
        ))
    }
}

/// Return the newest stable version for which WinGet selects an x64 installer.
pub fn latest(program: Program) -> Result<String, String> {
    let ids = match program {
        Program::Office => vec![OFFICE_ID.to_owned()],
        Program::PyCharm => vec![PYCHARM_ID.to_owned()],
        Program::Python => {
            let o = run(winget().args([
                "search",
                "--id",
                "Python.Python.3",
                "--source",
                "winget",
                "--accept-source-agreements",
                "--disable-interactivity",
            ]))?;
            if !o.status.success() {
                return Err(format!(
                    "Не удалось найти ветки Python. {}",
                    failure(o.status)
                ));
            }
            python_ids(&output_text(&o))
        }
    };
    for id in ids {
        let versions = show_versions(&id)?;
        for version in versions {
            if program == Program::PyCharm && !version.starts_with("2025.2.") && version != "2025.2"
            {
                continue;
            }
            if program == Program::Python
                && !version.starts_with(&format!("{}.", id.trim_start_matches("Python.Python.")))
            {
                continue;
            }
            if compatible(&id, &version)? {
                package_id(program, &version)?;
                return Ok(version);
            }
        }
    }
    Err("Совместимый стабильный пакет x64 не найден. Проверьте интернет и источник WinGet.".into())
}

fn package_id(program: Program, version: &str) -> Result<String, String> {
    let parts = numeric_version(version).ok_or("Некорректная версия пакета.")?;
    match program {
        Program::Office => Ok(OFFICE_ID.to_owned()),
        Program::PyCharm if parts.starts_with(&[2025, 2]) => Ok(PYCHARM_ID.to_owned()),
        Program::PyCharm => Err("Поддерживается только PyCharm Community 2025.2.".into()),
        Program::Python if parts.len() >= 3 && parts[0] == 3 && parts[1] < 16 => {
            Ok(format!("Python.Python.{}.{}", parts[0], parts[1]))
        }
        Program::Python => {
            Err("Эта ветка Python не поддерживается традиционным установщиком.".into())
        }
    }
}

fn run_live(
    cmd: &Command,
    cancel: &AtomicBool,
    output: &(impl Fn(String) + Send + Sync),
) -> Result<ExitStatus, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Отменено до запуска процесса.".into());
    }
    crate::console::run(cmd, cancel, output)
        .map_err(|err| format!("Ошибка запуска процесса: {err}"))
}

pub fn prepare(
    job: &Job,
    cancel: &AtomicBool,
    stage: impl Fn(&str),
    output: impl Fn(String) + Send + Sync,
) -> Result<(), String> {
    let id = package_id(job.program, &job.version)?;
    if job.action == Action::Reinstall && job.program != Program::Office {
        return Err("Переустановка доступна только для LibreOffice.".into());
    }
    stage("Поиск установщика в WinGet…");
    let prepared = show_package(&id, &job.version).and_then(|info| {
        if !info.status.success() {
            return Err(failure(info.status));
        }
        if cancel.load(Ordering::Acquire) {
            return Err("Загрузка отменена.".into());
        }
        crate::installer_download::prepare(&id, job, &output_text(&info), cancel, &stage, &|cmd| {
            run_live(cmd, cancel, &output)
        })
    });
    if cancel.load(Ordering::Acquire) {
        return Err("Загрузка отменена.".into());
    }
    match prepared {
        Ok(()) => stage("Скачано. Ожидание установки…"),
        Err(error) if job.program != Program::Office => {
            tracing::warn!(package = %id, %error, "WinGet скачает установщик при запуске операции");
            stage("Ожидание загрузки через WinGet…");
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

/// Run one package operation and forward cancellation to WinGet.
pub fn install(
    job: &Job,
    cancel: &AtomicBool,
    stage: impl Fn(&str),
    output: impl Fn(String) + Send + Sync,
) -> Result<(), String> {
    let run = |cmd: &Command| run_live(cmd, cancel, &output);
    let id = package_id(job.program, &job.version)?;
    let reinstall = job.action == Action::Reinstall;
    if reinstall {
        tracing::info!(package = %id, "Удаление пакета через WinGet");
        stage("Удаление прежней версии LibreOffice…");
        let status = run(winget().args([
            "uninstall",
            "--id",
            &id,
            "--exact",
            "--source",
            "winget",
            "--silent",
            "--disable-interactivity",
            "--accept-source-agreements",
        ]))?;
        if !status.success() {
            return Err(format!(
                "Удаление LibreOffice не завершилось. {}",
                install_failure(status)
            ));
        }
    }
    let verb = if matches!(job.action, Action::Update) {
        "upgrade"
    } else {
        "install"
    };
    let mut cmd = winget();
    cmd.args([
        verb,
        "--id",
        &id,
        "--exact",
        "--source",
        "winget",
        "--version",
        &job.version,
        "--architecture",
        "x64",
        "--silent",
        "--disable-interactivity",
        "--accept-source-agreements",
        "--accept-package-agreements",
    ]);
    let pycharm_config;
    match job.program {
        Program::Office => {
            cmd.args([
                "--custom",
                concat!(
                    "ISCHECKFORPRODUCTUPDATES=0 CREATEDESKTOPLINK=0 REBOOT=ReallySuppress ",
                    "SELECT_WORD=1 SELECT_EXCEL=1 ",
                    // REMOVE alone leaves the main features unselected on a clean install.
                    "ADDLOCAL=ALL ",
                    "REMOVE=gm_p_Impress,gm_p_Draw,gm_p_Base,gm_p_Math",
                ),
            ]);
        }
        Program::Python => {
            // Python.Python.3.* packages use the traditional CPython installer.
            // The Python install manager has a different package ID.
            cmd.args(["--scope", "user", "--custom", "InstallAllUsers=0 InstallLauncherAllUsers=0 PrependPath=1 Include_pip=1 Include_tcltk=1 Include_doc=1 Include_test=0 AssociateFiles=1"]);
        }
        Program::PyCharm => {
            pycharm_config = tempfile::tempdir()
                .map_err(|e| format!("Не удалось создать каталог настроек PyCharm: {e}"))?;
            let path = pycharm_config.path().join("silent.config");
            std::fs::write(
                &path,
                "mode=user\r\nlauncher64=1\r\nupdatePATH=0\r\nupdateContextMenu=0\r\n.py=0\r\n",
            )
            .map_err(|e| format!("Не удалось записать настройки PyCharm: {e}"))?;
            cmd.args([
                "--scope",
                "user",
                "--custom",
                &format!("/CONFIG=\"{}\"", path.display()),
            ]);
        }
    }
    tracing::info!(package = %id, version = %job.version, action = verb, "Запуск WinGet");
    let install_error = |error| {
        if reinstall {
            format!("Старый LibreOffice удалён. Новая установка не завершилась. {error}")
        } else {
            error
        }
    };
    stage("Установка через WinGet…");
    let status = run(&cmd).map_err(install_error)?;
    tracing::info!(package=%id,code=?status.code(),"WinGet завершён");
    if status.success() {
        Ok(())
    } else {
        Err(install_error(install_failure(status)))
    }
}

fn install_failure(status: ExitStatus) -> String {
    if status.code() == Some(crate::console::FORCED_CANCELLATION_CODE as i32) {
        return "WinGet остановлен принудительно.".into();
    }
    if status
        .code()
        .is_some_and(|v| matches!(v as u32, 0x8A150005 | 0x800704C7 | 0x80070642 | 0xC000013A))
    {
        "Отменено пользователем или системой.".into()
    } else {
        format!("Ошибка WinGet. {}", failure(status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_sort_numerically_and_exclude_prereleases() {
        assert_eq!(
            versions_from_show("Version\n3.9.2\n3.14.1rc1\n3.13.10\n3.13.2\n"),
            ["3.13.10", "3.13.2", "3.9.2"]
        );
    }

    #[test]
    fn python_ids_are_exact_and_sorted() {
        assert_eq!(
            python_ids(
                "Python.Python.3.9 Python.Python.3.14 Python.Python.3.14-rc Python.Python.3.13"
            ),
            [
                "Python.Python.3.14",
                "Python.Python.3.13",
                "Python.Python.3.9"
            ]
        );
    }

    #[test]
    fn package_id_rejects_untrusted_version() {
        assert!(package_id(Program::Python, "3.14.1 --force").is_err());
    }

    #[test]
    fn python_id_uses_selected_branch() {
        assert_eq!(
            package_id(Program::Python, "3.14.1").as_deref(),
            Ok("Python.Python.3.14")
        );
    }
}
