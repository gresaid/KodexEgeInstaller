#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Program {
    Office,
    Python,
    PyCharm,
}
impl Program {
    pub const ALL: [Self; 3] = [Self::Office, Self::Python, Self::PyCharm];

    pub fn name(self) -> &'static str {
        match self {
            Self::Office => "LibreOffice",
            Self::Python => "Python",
            Self::PyCharm => "PyCharm",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Install,
    Update,
    Reinstall,
}
#[derive(Clone, Debug)]
pub struct Job {
    pub program: Program,
    pub version: String,
    pub action: Action,
}
pub enum Command {
    Scan,
    Repair,
    Run(Vec<Job>),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvironmentIssue {
    System,
    WinGetUnavailable,
    WinGetRepairFailed,
}

#[derive(Debug)]
pub enum Event {
    EnvironmentError(EnvironmentIssue, String),
    Detected(Program, Vec<String>, Result<String, String>), // installed, latest or error
    Stage(Program, String),
    Started(Job),
    ProcessOutput(Program, String),
    Result(Program, Result<String, String>),
    Done,
}
