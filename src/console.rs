use std::{
    ffi::OsStr,
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    process::{Command, ExitStatus},
    sync::atomic::{AtomicBool, Ordering},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::{
            Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON},
            JobObjects::{AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject},
            Threading::{
                CREATE_SUSPENDED, CreateProcessW, DeleteProcThreadAttributeList,
                EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE,
                InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, ResumeThread,
                STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
                WaitForSingleObject,
            },
        },
    },
    core::{PCWSTR, PWSTR},
};

const COLS: usize = 120;
const ROWS: usize = 32;
pub const FORCED_CANCELLATION_CODE: u32 = 0x8007042B; // ERROR_PROCESS_ABORTED

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pseudoconsole_captures_output_and_exit_code() {
        let mut cmd = Command::new(crate::system_tool("cmd.exe"));
        cmd.args(["/d", "/c", "echo LIVE & exit /b 17"]);
        let (tx, rx) = std::sync::mpsc::channel();
        let status = run(&cmd, &AtomicBool::new(false), |text| tx.send(text).unwrap()).unwrap();
        assert_eq!(status.code(), Some(17));
        assert!(rx.try_iter().any(|text| text.contains("LIVE")));
    }

    #[test]
    #[ignore = "requires a registered WinGet MSIX alias"]
    fn winget_starts_while_its_package_container_is_in_use() {
        use windows::Win32::System::Threading::{CREATE_NO_WINDOW, STARTUPINFOW};

        let path = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
            .join(r"Microsoft\WindowsApps\winget.exe");
        let program: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut cmd = Command::new(&path);
        cmd.arg("--version");
        let mut line = Vec::new();
        append_argument(&mut line, path.as_os_str());
        append_argument(&mut line, OsStr::new("--version"));
        line.push(0);
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        // Keep an instance in the MSIX container without letting it run any commands.
        let status = unsafe {
            CreateProcessW(
                PCWSTR(program.as_ptr()),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW | CREATE_SUSPENDED,
                None,
                PCWSTR::null(),
                &startup,
                &mut process,
            )
            .unwrap();
            let anchor = OwnedHandle::from_raw_handle(process.hProcess.0);
            let _thread = OwnedHandle::from_raw_handle(process.hThread.0);
            let status = run(&cmd, &AtomicBool::new(false), |_| {});
            let anchor = HANDLE(anchor.as_raw_handle());
            TerminateProcess(anchor, 0).unwrap();
            assert_eq!(WaitForSingleObject(anchor, 5_000), WAIT_OBJECT_0);
            status
        };
        assert!(status.unwrap().success());
    }

    #[test]
    fn screen_updates_progress_in_place_across_reads() {
        let mut screen = Screen::new();
        let input = "Загрузка\r\n  █  1 MB / 9 MB";
        for byte in input.as_bytes() {
            screen.update(std::slice::from_ref(byte));
        }
        assert_eq!(screen.text(), input.replace("\r", ""));
        screen.update(b"\x1b[2;1H\x1b[K  8 MB / 9 MB");
        assert_eq!(screen.text(), "Загрузка\n  8 MB / 9 MB");
    }

    #[test]
    fn cancellation_interrupts_a_running_console_process() {
        let mut cmd = Command::new(crate::system_tool("ping.exe"));
        cmd.args(["-n", "12", "127.0.0.1"]);
        let cancel = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let status = run(&cmd, &cancel, |_| cancel.store(true, Ordering::Release)).unwrap();
        assert!(cancel.load(Ordering::Acquire));
        assert_ne!(status.code(), Some(FORCED_CANCELLATION_CODE as i32));
        assert!(started.elapsed() < std::time::Duration::from_secs(8));
    }

    #[test]
    fn cancellation_forces_exit_when_ctrl_c_is_ignored() {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

        let mut cmd = Command::new(crate::system_tool("powershell.exe"));
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            concat!(
                "[Console]::TreatControlCAsInput = $true; ",
                "$child = Start-Process -FilePath (Join-Path $env:SystemRoot 'System32\\ping.exe') ",
                "-ArgumentList '-n 15 127.0.0.1' -NoNewWindow -PassThru; ",
                "[Console]::WriteLine(('READY:{0}:' -f $child.Id)); ",
                "Start-Sleep -Seconds 15",
            ),
        ]);
        let cancel = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();
        let status = run(&cmd, &cancel, |text| {
            if !cancel.load(Ordering::Acquire)
                && let Some(pid) = text
                    .lines()
                    .find_map(|line| line.strip_prefix("READY:")?.strip_suffix(':')?.parse().ok())
            {
                let child = unsafe {
                    OwnedHandle::from_raw_handle(
                        OpenProcess(PROCESS_SYNCHRONIZE, false, pid).unwrap().0,
                    )
                };
                tx.send(child).unwrap();
                cancel.store(true, Ordering::Release);
            }
        })
        .unwrap();
        assert_eq!(status.code(), Some(FORCED_CANCELLATION_CODE as i32));
        let child = rx.try_recv().unwrap();
        assert_eq!(
            unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), 2_000) },
            WAIT_OBJECT_0
        );
    }
}

struct Console(HPCON);

impl Drop for Console {
    fn drop(&mut self) {
        // The reader thread drains any final output during teardown.
        unsafe { ClosePseudoConsole(self.0) };
    }
}

struct Attributes {
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
    _storage: Vec<usize>,
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.list) };
    }
}

fn append_argument(line: &mut Vec<u16>, arg: &OsStr) {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    if !line.is_empty() {
        line.push(b' ' as u16);
    }
    if !arg.is_empty()
        && !arg
            .as_encoded_bytes()
            .iter()
            .any(|b| matches!(b, b' ' | b'\t' | b'"'))
    {
        line.extend(arg.encode_wide());
        return;
    }
    line.push(QUOTE);
    let mut slashes = 0;
    for unit in arg.encode_wide() {
        if unit == SLASH {
            slashes += 1;
        } else {
            let escapes = if unit == QUOTE { slashes + 1 } else { 0 };
            line.extend(std::iter::repeat_n(SLASH, slashes + escapes));
            line.push(unit);
            slashes = 0;
        }
    }
    line.extend(std::iter::repeat_n(SLASH, slashes * 2));
    line.push(QUOTE);
}

fn run_process(
    cmd: &Command,
    console: &Console,
    mut input: impl Write,
    cancel: &AtomicBool,
) -> Result<ExitStatus, windows::core::Error> {
    let program: Vec<_> = cmd.get_program().encode_wide().chain([0]).collect();
    let mut line = Vec::new();
    for arg in std::iter::once(cmd.get_program()).chain(cmd.get_args()) {
        append_argument(&mut line, arg);
    }
    line.push(0);

    // Windows initializes the opaque, pointer-aligned storage in place.
    unsafe {
        let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, PCWSTR::null())?.0);
        let job_handle = HANDLE(job.as_raw_handle());
        let mut size = 0;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
        let attributes = Attributes {
            list,
            _storage: storage,
        };
        UpdateProcThreadAttribute(
            attributes.list,
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
            Some(console.0.0 as *const _),
            size_of::<HPCON>(),
            None,
            None,
        )?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // Null standard handles let ConPTY initialize them even if the parent
        // was launched with redirected streams.
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.lpAttributeList = attributes.list;
        let mut process = PROCESS_INFORMATION::default();
        CreateProcessW(
            PCWSTR(program.as_ptr()),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED,
            None,
            PCWSTR::null(),
            &startup.StartupInfo,
            &mut process,
        )?;
        let thread = OwnedHandle::from_raw_handle(process.hThread.0);
        let handle = OwnedHandle::from_raw_handle(process.hProcess.0);
        let handle = HANDLE(handle.as_raw_handle());
        // MSIX activation assigns WinGet to its package job during CreateProcessW.
        // Nest our job afterward, before the child can run or spawn an installer.
        let started = AssignProcessToJobObject(job_handle, handle).and_then(|()| {
            if ResumeThread(HANDLE(thread.as_raw_handle())) == u32::MAX {
                Err(windows::core::Error::from_thread())
            } else {
                Ok(())
            }
        });
        if let Err(error) = started {
            if TerminateProcess(handle, FORCED_CANCELLATION_CODE).is_ok() {
                let _ = WaitForSingleObject(handle, INFINITE);
            }
            return Err(error);
        }
        loop {
            match WaitForSingleObject(handle, 100) {
                WAIT_OBJECT_0 => break,
                WAIT_TIMEOUT => {
                    if cancel.load(Ordering::Acquire) {
                        let grace_ms = match input.write_all(b"\x03") {
                            Ok(()) => 3_000,
                            Err(err) => {
                                tracing::warn!(%err, "Не удалось передать отмену через консоль");
                                0
                            }
                        };
                        match WaitForSingleObject(handle, grace_ms) {
                            WAIT_OBJECT_0 => {}
                            WAIT_TIMEOUT => {
                                TerminateJobObject(job_handle, FORCED_CANCELLATION_CODE)?;
                                if WaitForSingleObject(handle, INFINITE) != WAIT_OBJECT_0 {
                                    return Err(windows::core::Error::from_thread());
                                }
                            }
                            _ => return Err(windows::core::Error::from_thread()),
                        }
                        break;
                    }
                }
                _ => return Err(windows::core::Error::from_thread()),
            }
        }
        let mut code = 0;
        GetExitCodeProcess(handle, &mut code)?;
        Ok(ExitStatus::from_raw(code))
    }
}

pub fn run(
    cmd: &Command,
    cancel: &AtomicBool,
    emit: impl Fn(String) + Send,
) -> io::Result<ExitStatus> {
    let (input, input_writer) = io::pipe()?;
    let (output, writer) = io::pipe()?;
    // ConPTY duplicates these handles. Keep the input writer alive for cancellation.
    let console = Console(unsafe {
        CreatePseudoConsole(
            COORD {
                X: COLS as i16,
                Y: ROWS as i16,
            },
            HANDLE(input.as_raw_handle()),
            HANDLE(writer.as_raw_handle()),
            0,
        )?
    });
    drop(writer);
    drop(input);
    std::thread::scope(|scope| {
        scope.spawn(move || read_screen(output, emit));
        let status = run_process(cmd, &console, input_writer, cancel);
        drop(console);
        status.map_err(io::Error::from)
    })
}

fn read_screen(mut reader: impl Read, emit: impl Fn(String)) {
    let mut screen = Screen::new();
    let mut last = String::new();
    let mut buffer = [0; 4096];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => screen.update(&buffer[..n]),
            Err(err) => {
                tracing::warn!(%err, "Не удалось прочитать вывод WinGet");
                break;
            }
        }
        let text = screen.text();
        if !text.is_empty() && text != last {
            last.clone_from(&text);
            emit(text);
        }
    }
}

#[derive(Default)]
enum Escape {
    #[default]
    None,
    Start,
    Csi(Vec<u8>),
    String,
    StringEnd,
}

// Display the text and cursor movement emitted by ConPTY. Styling and terminal
// queries are ignored because this viewer provides no interactive input.
struct Screen {
    rows: Vec<Vec<char>>,
    row: usize,
    col: usize,
    escape: Escape,
    utf8: Vec<u8>,
}

impl Screen {
    fn new() -> Self {
        Self {
            rows: vec![vec![' '; COLS]; ROWS],
            row: 0,
            col: 0,
            escape: Escape::None,
            utf8: Vec::new(),
        }
    }

    fn text(&self) -> String {
        self.rows
            .iter()
            .map(|row| row.iter().collect::<String>().trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_owned()
    }

    fn newline(&mut self) {
        if self.row + 1 == ROWS {
            self.rows.rotate_left(1);
            self.rows[ROWS - 1].fill(' ');
        } else {
            self.row += 1;
        }
    }

    fn put(&mut self, ch: char) {
        if self.col == COLS {
            self.col = 0;
            self.newline();
        }
        self.rows[self.row][self.col] = ch;
        self.col += 1;
    }

    fn csi(&mut self, end: u8, args: &[u8]) {
        let mut args = args.split(|&b| b == b';').map(|v| {
            std::str::from_utf8(v)
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
        });
        let first = args.next().flatten().unwrap_or(0);
        let count = first.max(1);
        match end {
            b'H' | b'f' => {
                self.row = (count - 1).min(ROWS - 1);
                self.col = args
                    .next()
                    .flatten()
                    .unwrap_or(1)
                    .saturating_sub(1)
                    .min(COLS - 1);
            }
            b'A' => self.row = self.row.saturating_sub(count),
            b'B' => self.row = self.row.saturating_add(count).min(ROWS - 1),
            b'C' => self.col = self.col.saturating_add(count).min(COLS - 1),
            b'D' => self.col = self.col.saturating_sub(count),
            b'G' => self.col = (count - 1).min(COLS - 1),
            b'd' => self.row = (count - 1).min(ROWS - 1),
            b'K' => {
                let row = &mut self.rows[self.row];
                match first {
                    0 => row[self.col..].fill(' '),
                    1 => row[..self.col.saturating_add(1).min(COLS)].fill(' '),
                    2 => row.fill(' '),
                    _ => {}
                }
            }
            b'J' if first == 2 => self.rows.iter_mut().for_each(|row| row.fill(' ')),
            b'X' => {
                self.rows[self.row][self.col..self.col.saturating_add(count).min(COLS)].fill(' ')
            }
            _ => {}
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        self.utf8.extend_from_slice(bytes);
        let mut remaining = std::mem::take(&mut self.utf8);
        let utf8_len = match std::str::from_utf8(&remaining) {
            Err(err) if err.error_len().is_none() => err.valid_up_to(),
            _ => remaining.len(),
        };
        for ch in String::from_utf8_lossy(&remaining[..utf8_len]).chars() {
            self.escape = match std::mem::take(&mut self.escape) {
                Escape::None => match ch {
                    '\x1b' => Escape::Start,
                    '\r' => {
                        self.col = 0;
                        Escape::None
                    }
                    '\n' => {
                        self.newline();
                        Escape::None
                    }
                    '\x08' => {
                        self.col = self.col.saturating_sub(1);
                        Escape::None
                    }
                    '\t' => {
                        self.col = ((self.col / 8 + 1) * 8).min(COLS - 1);
                        Escape::None
                    }
                    ch if ch.is_control() => Escape::None,
                    ch => {
                        self.put(ch);
                        Escape::None
                    }
                },
                Escape::Start => match ch {
                    '[' => Escape::Csi(Vec::new()),
                    ']' | 'P' | '_' | '^' => Escape::String,
                    _ => Escape::None,
                },
                Escape::Csi(mut args) => match ch {
                    '@'..='~' => {
                        self.csi(ch as u8, &args);
                        Escape::None
                    }
                    ' '..='?' if args.len() < 128 => {
                        args.push(ch as u8);
                        Escape::Csi(args)
                    }
                    _ => Escape::None,
                },
                Escape::String => match ch {
                    '\x07' => Escape::None,
                    '\x1b' => Escape::StringEnd,
                    _ => Escape::String,
                },
                Escape::StringEnd if ch == '\\' => Escape::None,
                Escape::StringEnd => Escape::String,
            };
        }
        remaining.drain(..utf8_len);
        self.utf8 = remaining;
    }
}
