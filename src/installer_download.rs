use crate::{Job, Program};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufRead, BufReader},
    process::{Command, ExitStatus},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const TDF_STABLE: &str = "https://download.documentfoundation.org/libreoffice/stable/";
const MIRROR_COUNTRIES: [&str; 3] = ["by", "ru", "de"];

fn installer_info(show: &str, program: Program) -> Option<(&str, &str)> {
    // WinGet prints the installer URL directly before its SHA-256 in every locale.
    let values = show
        .lines()
        .filter_map(|line| line.split_whitespace().last());
    let (url, hash) = values.clone().zip(values.skip(1)).find(|(url, hash)| {
        url.starts_with("https://")
            && hash.len() == 64
            && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
    })?;
    if program == Program::Office
        && !(url.starts_with(TDF_STABLE) && url.contains("/win/x86_64/") && url.ends_with(".msi"))
    {
        return None;
    }
    Some((url, hash))
}

fn mirror_urls<'a>(page: &'a str, url: &str) -> Vec<&'a str> {
    let filename = url.rsplit('/').next().unwrap_or_default();
    let mut mirrors = Vec::new();
    for item in page
        .split("<li>")
        .skip(1)
        .filter_map(|entry| entry.split_once("</li>"))
    {
        let Some((anchor, details)) = item.0.split_once("</a>") else {
            continue;
        };
        let Some((country, _)) = details
            .trim()
            .strip_prefix('(')
            .and_then(|text| text.split_once(", prio "))
        else {
            continue;
        };
        if !MIRROR_COUNTRIES
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(country))
        {
            continue;
        }
        let Some((_, attr)) = anchor.split_once("href=") else {
            continue;
        };
        let Some(quote @ ('"' | '\'')) = attr.chars().next() else {
            continue;
        };
        let Some((link, _)) = attr[1..].split_once(quote) else {
            continue;
        };
        if link != url
            && link.starts_with("https://")
            && link
                .rsplit_once('/')
                .is_some_and(|(_, name)| name == filename)
            && !mirrors.contains(&link)
        {
            mirrors.push(link);
        }
    }
    mirrors
}

pub fn prepare(
    id: &str,
    job: &Job,
    show: &str,
    cancel: &AtomicBool,
    stage: &impl Fn(&str),
    run: &impl Fn(&Command) -> Result<ExitStatus, String>,
) -> Result<(), String> {
    let (url, hash) = installer_info(show, job.program)
        .ok_or("WinGet не вернул HTTPS-адрес и SHA-256 установщика x64.")?;
    // WinGet looks for a file named by its SHA-256 before downloading from the manifest URL.
    let cache = std::env::temp_dir()
        .join("WinGet")
        .join(format!("{id}.{}", job.version));
    let installer = cache.join(hash);
    if installer.is_file() {
        return verify_cached_installer(&installer, hash);
    }

    let office = job.program == Program::Office;
    let page;
    let urls = if office {
        stage("Поиск зеркал LibreOffice…");
        page = mirror_page(url)?;
        let mirrors = mirror_urls(&page, url);
        if mirrors.is_empty() {
            return Err(format!(
                "В списке нет HTTPS-зеркал LibreOffice для стран {}.",
                MIRROR_COUNTRIES.join(", ")
            ));
        }
        mirrors
    } else {
        vec![url]
    };
    fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    for url in urls.into_iter().take(3) {
        if cancel.load(Ordering::Acquire) {
            return Err("Загрузка отменена.".into());
        }
        let host = url["https://".len()..]
            .split('/')
            .next()
            .unwrap_or_default();
        stage(&format!("Загрузка {} с {host}…", job.program.name()));
        let file = tempfile::NamedTempFile::new_in(&cache).map_err(|e| e.to_string())?;
        let status = run(Command::new(crate::system_tool("curl.exe"))
            .args([
                "--disable",
                "--globoff",
                "--fail",
                "--location",
                "--max-redirs",
                if office { "0" } else { "5" },
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--connect-timeout",
                "8",
                "--speed-time",
                "20",
                "--speed-limit",
                "131072",
                "--max-filesize",
                "1073741824",
                "--output",
            ])
            .arg(file.path())
            .arg(url))?;
        if !status.success() || cancel.load(Ordering::Acquire) {
            continue;
        }
        stage(&format!("Проверка SHA-256 {}…", job.program.name()));
        if !hash_matches(file.as_file(), hash).map_err(|e| e.to_string())? {
            tracing::warn!(host, "SHA-256 установщика не совпал с манифестом WinGet");
            continue;
        }
        if cancel.load(Ordering::Acquire) {
            return Err("Загрузка отменена.".into());
        }
        return match file.persist_noclobber(&installer) {
            Ok(_) => Ok(()),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
                verify_cached_installer(&installer, hash)
            }
            Err(e) => Err(e.error.to_string()),
        };
    }
    Err(format!(
        "Не удалось скачать проверенный установщик {}.",
        job.program.name()
    ))
}

fn mirror_page(url: &str) -> Result<String, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .into();
    agent
        .get(format!("{url}.mirrorlist"))
        .call()
        .and_then(|mut response| {
            response
                .body_mut()
                .with_config()
                .limit(512 * 1024)
                .read_to_string()
        })
        .map_err(|e| format!("Не удалось прочитать список зеркал: {e}"))
}

fn verify_cached_installer(path: &std::path::Path, hash: &str) -> Result<(), String> {
    let valid = fs::File::open(path)
        .and_then(|file| hash_matches(&file, hash))
        .map_err(|e| format!("Не удалось проверить файл в кэше WinGet: {e}"))?;
    if valid {
        Ok(())
    } else {
        Err("SHA-256 файла в кэше WinGet не совпадает с манифестом.".into())
    }
}

fn hash_matches(file: &fs::File, hash: &str) -> io::Result<bool> {
    let mut reader = BufReader::new(file);
    let mut digest = Sha256::new();
    loop {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            break;
        }
        digest.update(bytes);
        let len = bytes.len();
        reader.consume(len);
    }
    let actual: String = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(actual.eq_ignore_ascii_case(hash))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_msi_url_instead_of_deriving_it_from_the_winget_version() {
        let url = format!("{TDF_STABLE}26.8.3/win/x86_64/LibreOffice_26.8.3_Win_x86-64.msi");
        let hash = "0E6918C273EABBDBBD800EE0DACBBF130A14C13C2E4CEC861B06DD59E015BF94";
        let show = format!("Версия: 26.8.3.1\r\n  URL: {url}\r\n  SHA256: {hash}\r\n");
        assert_eq!(
            installer_info(&show, Program::Office),
            Some((url.as_str(), hash))
        );
        assert_eq!(
            installer_info(&show.replace("x86_64", "aarch64"), Program::Office),
            None
        );
    }

    #[test]
    fn takes_unique_https_mirrors_from_allowed_countries_in_list_order() {
        let page = r#"
            <li><a href="https://excluded.de/office.msi">Excluded by metadata</a> (us, prio 100)</li>
            <li><a href="http://a.example/office.msi">HTTP</a> (by, prio 100)</li>
            <li><a href="https://b.example/office.msi">B</a> (de, prio 80)</li>
            <li><a href='https://c.example/office.msi'>Swedish mirror</a> (SE, prio 150)</li>
            <li><a href="https://b.example/office.msi">Duplicate</a> (de, prio 80)</li>
            <li><a href="https://d.example/other.msi">Different file</a> (by, prio 100)</li>
            <li><a href='https://e.example/office.msi'>Italian mirror</a> (IT, prio 100)</li>
            <li><a href='https://f.example/office.msi'>Belarusian mirror</a> (BY, prio 100)</li>
            <li><a href="https://origin.example/office.msi">Original URL</a> (ru, prio 100)</li>
            <li><a href="https://unlisted.ru/office.msi">No metadata</a></li>
        "#;
        assert_eq!(
            mirror_urls(page, "https://origin.example/office.msi"),
            [
                "https://b.example/office.msi",
                "https://f.example/office.msi"
            ],
        );
    }
}
