use anyhow::{Context, Result, bail};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    fs::File,
    io::{self, Write},
    os::unix::process::{CommandExt, ExitStatusExt},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub static INTERRUPTED: AtomicBool = AtomicBool::new(false);

pub fn cancelled(dir: &Path) -> bool {
    INTERRUPTED.load(Ordering::Relaxed) || dir.join("stop").exists()
}

pub fn checked(cmd: &mut Command) -> Result<String> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd.output().with_context(|| format!("starting {name}"))?;
    if !out.status.success() {
        bail!(
            "{name} {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

struct Logs {
    stdout: File,
    stderr: File,
}

impl Logs {
    fn drain(&mut self) -> io::Result<()> {
        let mut out = io::stdout().lock();
        io::copy(&mut self.stdout, &mut out)?;
        out.flush()?;
        io::copy(&mut self.stderr, &mut io::stderr().lock())?;
        Ok(())
    }
}

pub fn task(
    cmd: &mut Command,
    run: &Path,
    dir: &Path,
    limit: Duration,
    mut stream: bool,
) -> Result<u8> {
    let stdout = dir.join("stdout");
    let stderr = dir.join("stderr");
    cmd.stdin(Stdio::null())
        .stdout(File::create(&stdout)?)
        .stderr(File::create(&stderr)?);
    // Separate read handles let a background grandchild keep its logs without blocking Burst.
    let mut logs = Logs {
        stdout: File::open(stdout)?,
        stderr: File::open(stderr)?,
    };
    let mut child = cmd
        .process_group(0)
        .spawn()
        .with_context(|| format!("starting {:?}", cmd.get_program()))?;
    let start = Instant::now();
    let mut delay = Duration::from_micros(500);
    loop {
        let status = child.try_wait()?;
        if stream && logs.drain().is_err() {
            stream = false;
        }
        if let Some(status) = status {
            return Ok(status
                .code()
                .unwrap_or(128 + status.signal().unwrap_or_default()) as u8);
        }
        let stop = cancelled(run);
        if stop || start.elapsed() >= limit {
            let _ = killpg(Pid::from_raw(child.id() as i32), Signal::SIGKILL);
            child.wait()?;
            return Ok(if stop { 130 } else { 124 });
        }
        thread::sleep(delay);
        delay = (delay * 2).min(Duration::from_millis(20));
    }
}
