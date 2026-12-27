//! Runs the bundled `ffmpeg.exe` / `ffprobe.exe` without a console window.

use std::ffi::c_void;
use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::OnceLock;
use std::thread::JoinHandle;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::core::PCWSTR;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Next to the exe, or in `FFMPEG_HOME` (set by `build.ps1` for tests).
fn tool_path(name: &str) -> PathBuf {
    let file = format!("{name}.exe");
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(&file)))
        .filter(|path| path.is_file())
        .or_else(|| std::env::var_os("FFMPEG_HOME").map(|dir| Path::new(&dir).join(&file)))
        .unwrap_or_else(|| PathBuf::from(file))
}

pub fn ffmpeg() -> Command {
    let mut cmd = tool("ffmpeg");
    cmd.args(["-hide_banner", "-nostdin", "-nostats", "-loglevel", "error", "-y"]);
    cmd
}

pub fn ffprobe() -> Command {
    let mut cmd = tool("ffprobe");
    cmd.args(["-loglevel", "error"]);
    cmd
}

fn tool(name: &str) -> Command {
    let mut cmd = Command::new(tool_path(name));
    cmd.creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null());
    cmd
}

/// A running tool that is killed when dropped, or when this app dies.
pub struct Process {
    child: Child,
    stderr: Option<JoinHandle<String>>,
}

impl Process {
    pub fn spawn(cmd: &mut Command) -> Result<Self, String> {
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed to start {}: {e}", cmd.get_program().to_string_lossy()))?;
        kill_with_app(&child);
        let stderr = child.stderr.take().map(|mut pipe| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                String::from_utf8_lossy(&bytes).into_owned()
            })
        });
        Ok(Self { child, stderr })
    }

    pub fn take_stdout(&mut self) -> ChildStdout {
        self.child.stdout.take().expect("stdout is piped and taken once")
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }

    /// Waits for the exit and returns the last error line if the tool failed.
    pub fn finish(mut self) -> Result<(), String> {
        let status = self.child.wait().map_err(|e| e.to_string())?;
        let log = self.stderr.take().and_then(|t| t.join().ok()).unwrap_or_default();
        if status.success() {
            return Ok(());
        }
        let line = log.lines().rev().find(|l| !l.trim().is_empty());
        Err(line.map_or_else(|| format!("FFmpeg failed ({status})"), |l| l.trim().to_string()))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
        let _ = self.child.wait();
    }
}

/// Runs a tool to its end and returns what it printed.
pub fn output(cmd: &mut Command) -> Result<Vec<u8>, String> {
    let mut process = Process::spawn(cmd)?;
    let mut out = Vec::new();
    process.take_stdout().read_to_end(&mut out).map_err(|e| e.to_string())?;
    process.finish()?;
    Ok(out)
}

fn kill_with_app(child: &Child) {
    static JOB: OnceLock<isize> = OnceLock::new();
    let job = *JOB.get_or_init(|| unsafe {
        let Ok(job) = CreateJobObjectW(None, PCWSTR::null()) else {
            return 0;
        };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let _ = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast::<c_void>(),
            size_of_val(&info) as u32,
        );
        job.0 as isize
    });
    if job != 0 {
        unsafe {
            let _ = AssignProcessToJobObject(HANDLE(job as *mut c_void), HANDLE(child.as_raw_handle()));
        }
    }
}
