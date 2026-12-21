use crate::{Job, Program};

/// Numeric version components, ignoring packaging suffixes.
fn numeric_version(value: &str) -> Option<String> {
    let value = value.trim();
    let version: String = value
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let version = version.trim_end_matches('.');
    if version.is_empty() || version.split('.').any(|part| part.parse::<u32>().is_err()) {
        None
    } else {
        Some(version.to_owned())
    }
}

#[cfg(windows)]
mod platform {
    use super::{Job, Program, numeric_version};
    use std::os::windows::process::CommandExt;
    use std::{
        collections::BTreeSet,
        io::ErrorKind,
        path::{Path, PathBuf},
        process::Command,
    };
    use winreg::{RegKey, enums::*};

    const NO_WINDOW: u32 = 0x08000000;

    fn command(name: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut cmd = Command::new(name);
        cmd.creation_flags(NO_WINDOW);
        cmd
    }

    fn optional_key(result: std::io::Result<RegKey>) -> Result<Option<RegKey>, String> {
        match result {
            Ok(key) => Ok(Some(key)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("Ошибка чтения реестра Windows: {e}")),
        }
    }

    fn optional_string(key: &RegKey, name: &str) -> Result<Option<String>, String> {
        match key.get_value(name) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("Ошибка чтения реестра Windows: {e}")),
        }
    }

    fn python_installations() -> Result<Vec<(String, PathBuf)>, String> {
        let mut found = Vec::new();
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
                let root = RegKey::predef(hive);
                let Some(core) = optional_key(
                    root.open_subkey_with_flags(r"Software\Python\PythonCore", KEY_READ | view),
                )?
                else {
                    continue;
                };
                for name in core.enum_keys() {
                    let name = name.map_err(|e| format!("Ошибка чтения реестра Python: {e}"))?;
                    let Some(version) = numeric_version(&name) else {
                        continue;
                    };
                    let Some(tag_key) =
                        optional_key(core.open_subkey_with_flags(&name, KEY_READ | view))?
                    else {
                        continue;
                    };
                    let registered_version = match tag_key.get_value::<String, _>("Version") {
                        Ok(v) => numeric_version(&v),
                        Err(e) if e.kind() == ErrorKind::NotFound => None,
                        Err(e) => return Err(format!("Ошибка чтения версии Python: {e}")),
                    };
                    let Some(path_key) = optional_key(
                        tag_key.open_subkey_with_flags("InstallPath", KEY_READ | view),
                    )?
                    else {
                        continue;
                    };
                    let executable = optional_string(&path_key, "ExecutablePath")?;
                    let install_dir = optional_string(&path_key, "")?;
                    let path = executable
                        .map(PathBuf::from)
                        .or_else(|| install_dir.map(|p| PathBuf::from(p).join("python.exe")));
                    if let Some(path) = path.filter(|p| p.is_file()) {
                        let full_version = registered_version.unwrap_or(version);
                        found.push((full_version, path));
                    }
                }
            }
        }
        Ok(found)
    }

    fn registered_installations(program: Program) -> Result<Vec<(String, PathBuf)>, String> {
        let (name_prefix, executable_dir) = match program {
            Program::Office => ("libreoffice", "program"),
            Program::PyCharm => ("pycharm community edition", "bin"),
            Program::Python => unreachable!("Python uses PythonCore registration"),
        };
        let mut found = Vec::new();
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
                let root = RegKey::predef(hive);
                let Some(uninstall) = optional_key(root.open_subkey_with_flags(
                    r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
                    KEY_READ | view,
                ))?
                else {
                    continue;
                };
                for name in uninstall.enum_keys() {
                    let name = name.map_err(|e| format!("Ошибка чтения списка программ: {e}"))?;
                    let Some(key) =
                        optional_key(uninstall.open_subkey_with_flags(name, KEY_READ | view))?
                    else {
                        continue;
                    };
                    let display: String = match key.get_value("DisplayName") {
                        Ok(v) => v,
                        Err(e) if e.kind() == ErrorKind::NotFound => continue,
                        Err(e) => return Err(format!("Ошибка чтения списка программ: {e}")),
                    };
                    let display_lower = display.to_ascii_lowercase();
                    if !display_lower.starts_with(name_prefix)
                        || (program == Program::Office && display_lower.contains("help pack"))
                    {
                        continue;
                    }
                    // PyCharm's DisplayVersion is the JetBrains build number.
                    let version = if program == Program::PyCharm {
                        numeric_version(display[name_prefix.len()..].trim())
                    } else {
                        optional_string(&key, "DisplayVersion")?.and_then(|v| numeric_version(&v))
                    };
                    let Some(version) = version else {
                        return Err(format!("Не удалось определить версию {display}."));
                    };
                    let path = optional_string(&key, "InstallLocation")?
                        .map(PathBuf::from)
                        .unwrap_or_default()
                        .join(executable_dir);
                    found.push((version, path));
                }
            }
        }
        Ok(found)
    }

    pub fn detect(program: Program) -> Result<Vec<String>, String> {
        let entries = match program {
            Program::Python => python_installations()?,
            Program::Office => office_installations()?,
            Program::PyCharm => registered_installations(program)?,
        };
        let versions: BTreeSet<_> = entries.into_iter().map(|(v, _)| v).collect();
        Ok(versions.into_iter().collect())
    }

    fn matches_version(actual: &str, expected: &str) -> bool {
        actual == expected
            || actual
                .strip_prefix(expected)
                .is_some_and(|rest| rest.starts_with('.'))
    }

    fn office_installations() -> Result<Vec<(String, PathBuf)>, String> {
        let registrations = registered_installations(Program::Office);
        let mut dirs: BTreeSet<_> = registrations
            .iter()
            .flatten()
            .map(|(_, dir)| dir)
            .filter(|dir| dir.is_absolute())
            .cloned()
            .collect();
        dirs.extend(
            ["ProgramFiles", "ProgramFiles(x86)"]
                .into_iter()
                .filter_map(std::env::var_os)
                .map(|root| PathBuf::from(root).join("LibreOffice").join("program")),
        );

        let mut installed = Vec::new();
        for dir in dirs {
            let executable = dir.join("soffice.exe");
            if !executable.is_file() {
                continue;
            }
            let output = command(crate::system_tool("powershell.exe"))
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "[Diagnostics.FileVersionInfo]::GetVersionInfo($env:KEI_OFFICE).ProductVersion",
                ])
                .env("KEI_OFFICE", &executable)
                .output()
                .map_err(|e| format!("Не удалось прочитать версию LibreOffice: {e}"))?;
            if !output.status.success() {
                return Err("Не удалось прочитать версию установленного LibreOffice.".into());
            }
            let version = numeric_version(&String::from_utf8_lossy(&output.stdout))
                .ok_or("В файле soffice.exe отсутствует номер версии LibreOffice.")?;
            installed.push((version, dir));
        }
        if installed.is_empty() {
            registrations?;
        }
        Ok(installed)
    }

    fn run_python_check(path: &Path, expected: &str) -> Result<(), String> {
        let output = command(path).args(["-I", "-c", "import sys, pip, tkinter, idlelib; print('.'.join(map(str, sys.version_info[:3])))"])
            .output().map_err(|e| format!("Не удалось запустить Python: {e}"))?;
        let version = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() || !matches_version(version.trim(), expected) {
            return Err("Не подтверждены версия Python, pip, tkinter и IDLE.".into());
        }
        Ok(())
    }

    fn check_python_path(path: &Path) -> Result<(), String> {
        // A running process retains its old environment after installation.
        // Read the persisted environment and launch a fresh Python process.
        let script = "$ErrorActionPreference='Stop'; $machine=[Environment]::GetEnvironmentVariable('Path','Machine'); $user=[Environment]::GetEnvironmentVariable('Path','User'); $env:Path=$machine+';'+$user; $resolved=(Get-Command python.exe -CommandType Application).Source; if (![string]::Equals($resolved,$env:KEI_PYTHON,[StringComparison]::OrdinalIgnoreCase)) { throw 'Python resolves to a different executable' }; $scripts=Join-Path (Split-Path $env:KEI_PYTHON) 'Scripts'; $entries=$env:Path.Split(';') | ForEach-Object { $_.TrimEnd([char]92) }; if ($entries -notcontains $scripts.TrimEnd([char]92)) { throw 'Scripts directory missing from PATH' }; & $resolved -I -c 'import sys; sys.exit(0)'; exit $LASTEXITCODE";
        let output = command(crate::system_tool("powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("KEI_PYTHON", path)
            .output()
            .map_err(|e| format!("Не удалось проверить PATH: {e}"))?;
        if !output.status.success() {
            return Err("PATH не разрешает целевой Python или его каталог Scripts. Проверьте порядок версий в PATH.".into());
        }
        Ok(())
    }

    fn disable_office_updates() -> Result<(), String> {
        let root = RegKey::predef(HKEY_CURRENT_USER);
        // LibreOffice reads policy values from this branch.
        let policies = [
            r"Software\Policies\LibreOffice\org.openoffice.Office.Jobs\Jobs\org.openoffice.Office.Jobs:Job['UpdateCheck']\Arguments\AutoCheckEnabled",
            r"Software\Policies\LibreOffice\org.openoffice.Office.Update\Update\Enabled",
        ];
        for path in policies {
            let (key, _) = root
                .create_subkey(path)
                .map_err(|e| format!("Не удалось отключить обновления LibreOffice: {e}"))?;
            key.set_value("Value", &"false")
                .map_err(|e| format!("Ошибка настройки обновлений: {e}"))?;
            key.set_value("Type", &"xs:boolean")
                .map_err(|e| format!("Ошибка настройки обновлений: {e}"))?;
            key.set_value("Final", &1u32)
                .map_err(|e| format!("Ошибка настройки обновлений: {e}"))?;
            let value: String = key.get_value("Value").map_err(|e| e.to_string())?;
            if value != "false" {
                return Err("Настройка обновлений не подтверждена.".into());
            }
        }
        Ok(())
    }

    fn create_shortcuts(program_dir: &Path) -> Result<(), String> {
        let writer = program_dir.join("swriter.exe");
        let calc = program_dir.join("scalc.exe");
        if !writer.is_file() || !calc.is_file() || !program_dir.join("soffice.exe").is_file() {
            return Err("Не найдены Writer и Calc в каталоге LibreOffice.".into());
        }
        let script = "$ErrorActionPreference='Stop'; $desktop=[Environment]::GetFolderPath('Desktop'); $shell=New-Object -ComObject WScript.Shell; foreach($entry in @(@('LibreOffice Writer',$env:KEI_WRITER),@('LibreOffice Calc',$env:KEI_CALC))) { $link=Join-Path $desktop ($entry[0]+'.lnk'); if (!(Test-Path -LiteralPath $link)) { $shortcut=$shell.CreateShortcut($link); $shortcut.TargetPath=$entry[1]; $shortcut.Save() }; if ($shell.CreateShortcut($link).TargetPath -ne $entry[1]) { throw 'Shortcut target mismatch' } }";
        let output = command(crate::system_tool("powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("KEI_WRITER", writer)
            .env("KEI_CALC", calc)
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err("Не удалось создать или подтвердить ярлыки Writer и Calc. Существующие ярлыки сохранены.".into());
        }
        Ok(())
    }

    pub fn verify(job: &Job) -> Result<(), String> {
        match job.program {
            Program::Python => {
                let (_, path) = python_installations()?
                    .into_iter()
                    .find(|(v, _)| {
                        matches_version(v, &job.version) || matches_version(&job.version, v)
                    })
                    .ok_or("Целевая версия Python отсутствует в реестре.")?;
                run_python_check(&path, &job.version)?;
                check_python_path(&path)?;
                if !path
                    .parent()
                    .is_some_and(|p| p.join("Lib").join("idlelib").is_dir())
                {
                    return Err("Не удалось подтвердить установку IDLE.".into());
                }
                Ok(())
            }
            Program::Office => {
                let installed = office_installations()?;
                let dir = office_target(&installed, &job.version)?;
                let policy = disable_office_updates();
                let shortcuts = create_shortcuts(dir);
                policy?;
                shortcuts
            }
            Program::PyCharm => {
                let installed =
                    registered_installations(job.program)?
                        .into_iter()
                        .any(|(version, dir)| {
                            matches_version(&version, &job.version)
                                && dir.is_absolute()
                                && dir.join("pycharm64.exe").is_file()
                        });
                if installed {
                    Ok(())
                } else {
                    Err("Не удалось подтвердить установку целевой версии PyCharm Community.".into())
                }
            }
        }
    }

    fn office_target<'a>(
        installed: &'a [(String, PathBuf)],
        version: &str,
    ) -> Result<&'a Path, String> {
        installed.iter().find(|(found, _)| matches_version(found, version))
            .map(|(_, dir)| dir.as_path())
            .ok_or_else(|| {
                if installed.is_empty() {
                    "WinGet сообщил об успехе, но файлы LibreOffice не найдены. Подробности в журнале WinGet.".into()
                } else {
                    let found = installed.iter().map(|(version, _)| version.as_str()).collect::<Vec<_>>().join(", ");
                    format!("Требуется версия LibreOffice {version}. По файлам найдены версии {found}.")
                }
            })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn confirms_the_executable_version_and_rejects_an_old_installation() {
            let dir = PathBuf::from(r"C:\Program Files\LibreOffice\program");
            let installed = [("26.8.3.1".into(), dir.clone())];
            assert_eq!(office_target(&installed, "26.8.3.1"), Ok(dir.as_path()));
            assert!(office_target(&installed, "26.8.2.1").is_err());
            assert!(office_target(&[], "26.8.3.1").is_err());
        }
    }
}

#[cfg(windows)]
pub use platform::{detect, verify};

#[cfg(not(windows))]
pub fn detect(_: Program) -> Result<Vec<String>, String> {
    Err("Поддерживается только Windows.".into())
}

#[cfg(not(windows))]
pub fn verify(_: &Job) -> Result<(), String> {
    Err("Поддерживается только Windows.".into())
}

#[cfg(test)]
mod tests {
    use super::numeric_version;

    #[test]
    fn parses_numeric_prefix() {
        assert_eq!(numeric_version(" 3.14.1 (64-bit)"), Some("3.14.1".into()));
        assert_eq!(numeric_version("unknown"), None);
        assert_eq!(numeric_version("3..14"), None);
    }
}
