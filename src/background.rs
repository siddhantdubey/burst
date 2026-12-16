use crate::{history, store};
use anyhow::{Result, bail, ensure};
use std::{
    env,
    fs::File,
    io::{BufRead, BufReader, Read, Seek},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn spawn(home: &Path, json: bool) -> Result<u8> {
    let mut errors = tempfile::tempfile()?;
    let mut driver = Command::new(env::current_exe()?)
        .arg("--driver")
        .args(env::args_os().skip(1))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(errors.try_clone()?)
        .spawn()?;
    // The child announces its ID only after it owns the run lock and has written the snapshot.
    let mut id = String::new();
    BufReader::new(driver.stdout.take().unwrap()).read_line(&mut id)?;
    if id.is_empty() {
        let status = driver.wait()?;
        errors.rewind()?;
        let mut detail = String::new();
        errors.take(16384).read_to_string(&mut detail)?;
        bail!(
            "could not start background run ({status}): {}",
            detail.trim()
        );
    }
    let id = id.trim();
    if json {
        history::show(&store::run_dir(home, id)?, true)?;
    } else {
        println!("{id}");
        eprintln!("wait with: burst wait {id}");
    }
    Ok(0)
}

pub fn wait(home: &Path, id: &str, timeout: Option<u64>, json: bool) -> Result<u8> {
    let dir = store::run_dir(home, id)?;
    let lock = File::open(dir.join("active"))?;
    if let Some(seconds) = timeout {
        let start = Instant::now();
        loop {
            match lock.try_lock_shared() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => (),
                Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
            }
            if start.elapsed() >= Duration::from_secs(seconds) {
                history::show(&dir, json)?;
                return Ok(124);
            }
            thread::sleep(Duration::from_millis(50));
        }
    } else {
        lock.lock_shared()?;
    }
    let summary: history::Summary = store::read(&dir.join("run.json"))?;
    drop(lock);
    history::show(&dir, json)?;
    ensure!(summary.exit.is_some(), "run {id} was interrupted");
    Ok(summary.exit.unwrap())
}
