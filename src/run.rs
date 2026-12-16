use crate::{
    Job,
    history::{Summary, show},
    process,
    remote::{self, Remote},
    store,
    task::Task,
    workspace,
};
use anyhow::{Result, ensure};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    sync::mpsc::Sender,
    thread,
    time::Instant,
};

struct Batch<'a> {
    job: &'a Job,
    run: &'a Path,
    archive: Option<PathBuf>,
    jobs: usize,
    next: AtomicUsize,
    halted: AtomicBool,
    map: bool,
    stream: bool,
}

impl Batch<'_> {
    fn worker(&self, n: usize, gate: Option<Sender<()>>) -> Result<u8> {
        if process::cancelled(self.run) {
            return Ok(130);
        }
        let mut remote = if self.job.boat || !self.job.ssh.is_empty() {
            let ttl = (self.job.timeout as u64 + 90)
                .saturating_mul(self.jobs as u64)
                .saturating_mul(1 + u64::from(self.job.retries))
                .saturating_add(300)
                .min(86400);
            Some(Remote::start(self.job, n, self.run, ttl)?)
        } else {
            None
        };
        let result = self.tasks(remote.as_mut(), gate);
        if let Some(remote) = remote {
            remote.finish(self.run, n)?;
        }
        result
    }

    fn tasks(&self, mut remote: Option<&mut Remote>, mut gate: Option<Sender<()>>) -> Result<u8> {
        if let Some(remote) = &mut remote {
            remote.prepare(self.archive.as_deref())?
        }
        let mut exit = 0;
        loop {
            let index = self.next.fetch_add(1, Ordering::Relaxed);
            if index >= self.jobs || self.halted.load(Ordering::Acquire) {
                break;
            }
            if process::cancelled(self.run) {
                return Ok(130);
            }
            let dir = self.run.join("tasks").join(index.to_string());

            let args = self
                .job
                .command
                .iter()
                .map(|a| {
                    if self.map {
                        a.replace("{i}", &index.to_string())
                    } else {
                        a.clone()
                    }
                })
                .collect();
            let mut task = Task {
                attempt: 1,
                index,
                dir: &dir,
                run: self.run,
                args,
                timeout: self.job.timeout.into(),
                stream: self.stream,
            };
            let result = task.execute(
                self.job,
                self.map || self.job.empty,
                self.archive.as_deref(),
                remote.as_deref(),
            );
            if !matches!(result, Ok(0)) && (self.job.fail_fast || gate.is_some()) {
                self.halted.store(true, Ordering::Release);
            }
            let code = result?;
            if code == 0
                && let Some(tx) = gate.take()
            {
                tx.send(())?;
            }
            if code != 0 {
                eprintln!("task {index} exited {code}: {}", dir.display());
                if exit == 0 {
                    exit = code
                }
            }
        }
        Ok(exit)
    }
}

pub fn execute(
    home: &Path,
    job: Job,
    map: Option<usize>,
    workers: usize,
    json: bool,
) -> Result<u8> {
    ensure!(
        job.ssh.iter().all(|h| remote::valid_host(h)),
        "invalid SSH host"
    );
    let backend = if job.boat {
        "boat"
    } else if job.ssh.is_empty() {
        "local"
    } else {
        "ssh"
    };
    ctrlc::set_handler(|| process::INTERRUPTED.store(true, Ordering::Relaxed))?;
    let start = Instant::now();
    let temp = store::private_temp()?;
    let snapshot = if !job.empty && (map.is_some() || backend != "local") {
        Some(workspace::snapshot(home, temp.path(), job.untracked)?)
    } else {
        None
    };
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .prefix("")
        .rand_bytes(12)
        .tempdir_in(home)?
        .keep();
    fs::create_dir(dir.join("tasks"))?;
    let lock = fs::File::create(dir.join("active"))?;
    lock.lock()?;
    let id = dir.file_name().unwrap().to_str().unwrap().to_string();
    let jobs = map.unwrap_or(1);
    if let Some(input) = &snapshot {
        store::save(&dir.join("input.json"), &input.manifest)?;
        if job.untracked {
            fs::write(dir.join("untracked"), "")?
        }
    }
    let mut summary = Summary {
        input: snapshot.as_ref().map(|s| s.manifest.digest.clone()),
        id,
        backend: backend.into(),
        jobs,
        workers,
        exit: None,
        elapsed_ms: None,
    };
    summary.save(&dir)?;
    eprintln!(
        "burst {} · {backend} · {jobs} task(s) on {workers} worker(s)",
        summary.id
    );
    let batch = Batch {
        job: &job,
        run: &dir,
        archive: snapshot.map(|s| s.archive),
        jobs,
        next: AtomicUsize::new(0),
        halted: AtomicBool::new(false),
        map: map.is_some(),
        stream: map.is_none() && !json,
    };

    let mut exit = 0;
    let batch = &batch;
    thread::scope(|scope| {
        let mut threads = Vec::with_capacity(workers);
        let mut first = 0;
        if job.canary {
            let (tx, rx) = std::sync::mpsc::channel();
            threads.push(scope.spawn(move || batch.worker(0, Some(tx))));
            first = if rx.recv().is_ok() { 1 } else { workers };
        }
        for n in first..workers {
            if batch.next.load(Ordering::Relaxed) >= jobs {
                break;
            }
            threads.push(scope.spawn(move || batch.worker(n, None)));
        }
        for handle in threads {
            let code = handle.join().unwrap().unwrap_or_else(|e| {
                eprintln!("burst: {e:#}");
                1
            });
            if exit == 0 {
                exit = code
            }
        }
    });
    if process::cancelled(&dir) {
        exit = 130
    }
    summary.exit = Some(exit);
    summary.elapsed_ms = Some(start.elapsed().as_millis());
    summary.save(&dir)?;
    if json || map.is_some() {
        show(&dir, json)?
    }
    Ok(exit)
}
