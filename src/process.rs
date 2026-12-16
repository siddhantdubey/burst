use anyhow::{Context, Result, bail};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::{
        fs::FileExt,
        process::{CommandExt, ExitStatusExt},
    },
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

fn launch(
    cmd: &mut Command,
    run: Option<&Path>,
    limit: Duration,
    mut logs: Option<Logs>,
) -> Result<u8> {
    if run.is_some_and(cancelled) {
        return Ok(130);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| format!("starting {:?}", cmd.get_program()))?;
    let start = Instant::now();
    let mut delay = Duration::from_micros(250);
    loop {
        let status = child.try_wait()?;
        if let Some(stream) = &mut logs
            && stream.drain(status.is_some()).is_err()
        {
            logs = None;
        }
        if let Some(status) = status {
            return Ok(status
                .code()
                .unwrap_or(128 + status.signal().unwrap_or_default()) as u8);
        }
        let stop = run.is_some_and(cancelled);
        if stop || start.elapsed() >= limit {
            let _ = killpg(Pid::from_raw(child.id() as i32), Signal::SIGKILL);
            child.wait()?;
            return Ok(if stop { 130 } else { 124 });
        }
        thread::sleep(delay);
        let ceiling = if start.elapsed() < Duration::from_millis(100) {
            2
        } else {
            20
        };
        delay = (delay * 2).min(Duration::from_millis(ceiling));
    }
}

fn bounded_text(file: &File, limit: u64) -> Result<String> {
    let mut bytes = vec![0; file.metadata()?.len().min(limit) as usize];
    file.read_exact_at(&mut bytes, 0)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn checked(cmd: &mut Command, seconds: u64, run: Option<&Path>) -> Result<String> {
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    cmd.stdout(stdout.try_clone()?).stderr(stderr.try_clone()?);
    let code = launch(cmd, run, Duration::from_secs(seconds), None)?;
    if code != 0 {
        let name = cmd.get_program().to_string_lossy();
        let error = bounded_text(&stderr, 16384)?;
        bail!("{name} exited {code}: {}", error.trim())
    }
    bounded_text(&stdout, 1024 * 1024)
}

struct Logs {
    stdout: File,
    stderr: File,
}

impl Logs {
    fn drain(&mut self, finished: bool) -> io::Result<()> {
        let limit = |file: &File| {
            if finished {
                file.metadata().map(|m| m.len())
            } else {
                Ok(65536)
            }
        };
        let mut out = io::stdout().lock();
        let count = limit(&self.stdout)?;
        io::copy(&mut Read::by_ref(&mut self.stdout).take(count), &mut out)?;
        out.flush()?;
        let count = limit(&self.stderr)?;
        io::copy(
            &mut Read::by_ref(&mut self.stderr).take(count),
            &mut io::stderr().lock(),
        )?;
        Ok(())
    }
}

pub fn task(
    cmd: &mut Command,
    run: &Path,
    dir: &Path,
    limit: Duration,
    stream: bool,
) -> Result<u8> {
    let stdout = dir.join("stdout");
    let stderr = dir.join("stderr");
    cmd.stdout(File::create(&stdout)?)
        .stderr(File::create(&stderr)?);
    // Regular files let us return even if a background grandchild inherits the descriptors.
    let logs = if stream {
        Some(Logs {
            stdout: File::open(stdout)?,
            stderr: File::open(stderr)?,
        })
    } else {
        None
    };
    launch(cmd, Some(run), limit, logs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_have_a_deadline_and_bounded_output() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & wait"]);
        let start = Instant::now();
        assert!(
            checked(&mut cmd, 0, None)
                .unwrap_err()
                .to_string()
                .contains("124")
        );
        assert!(start.elapsed() < Duration::from_secs(2));
        let mut noisy = Command::new("sh");
        noisy.args(["-c", "head -c 1100000 /dev/zero"]);
        assert_eq!(checked(&mut noisy, 5, None).unwrap().len(), 1024 * 1024);
    }
}
