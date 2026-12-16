use crate::{
    Job,
    history::{Summary, show},
    process,
    remote::{self, Remote},
    store, workspace,
};
use anyhow::{Result, ensure};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

fn private_temp() -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?)
}

pub struct Task<'a> {
    pub index: usize,
    pub args: Vec<String>,
    pub run: &'a Path,
    pub dir: &'a Path,
    pub timeout: u64,
    pub stream: bool,
}

impl Task<'_> {
    fn local(&self, isolated: bool, archive: Option<&Path>) -> Result<u8> {
        let mut cmd = Command::new(&self.args[0]);
        cmd.args(&self.args[1..])
            .env("BURST_INDEX", self.index.to_string())
            .env("BURST_OUT", self.dir.join("out"));
        let work = if isolated {
            Some(private_temp()?)
        } else {
            None
        };
        if let Some(work) = &work {
            if let Some(file) = archive {
                workspace::unpack(file, work.path())?;
            }
            cmd.current_dir(work.path());
        }
        process::task(
            &mut cmd,
            self.run,
            self.dir,
            Duration::from_secs(self.timeout),
            self.stream,
        )
    }
}

struct Batch<'a> {
    job: &'a Job,
    run: &'a Path,
    archive: Option<PathBuf>,
    jobs: usize,
    next: AtomicUsize,
    map: bool,
    stream: bool,
}

impl Batch<'_> {
    fn worker(&self, n: usize) -> Result<u8> {
        if process::cancelled(self.run) {
            return Ok(130);
        }
        let mut remote = if self.job.boat || !self.job.ssh.is_empty() {
            let ttl = (self.job.timeout as u64 + 90)
                .saturating_mul(self.jobs as u64)
                .saturating_add(300)
                .min(86400);
            Some(Remote::start(self.job, n, self.run, ttl)?)
        } else {
            None
        };
        let result = self.tasks(remote.as_mut());
        if let Some(remote) = remote {
            remote.finish(self.run, n)?;
        }
        result
    }

    fn tasks(&self, mut remote: Option<&mut Remote>) -> Result<u8> {
        if let Some(remote) = &mut remote {
            remote.prepare(self.archive.as_deref())?
        }
        let mut exit = 0;
        loop {
            let index = self.next.fetch_add(1, Ordering::Relaxed);
            if index >= self.jobs {
                break;
            }
            if process::cancelled(self.run) {
                return Ok(130);
            }
            let dir = self.run.join("tasks").join(index.to_string());
            fs::create_dir_all(dir.join("out"))?;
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
            let task = Task {
                index,
                dir: &dir,
                run: self.run,
                args,
                timeout: self.job.timeout.into(),
                stream: self.stream,
            };
            let result = match &remote {
                Some(r) => r.task(&task),
                None => task.local(self.map || self.job.empty, self.archive.as_deref()),
            };
            if let Err(e) = &result {
                fs::write(dir.join("error"), format!("{e:#}"))?
            }
            store::write(&dir.join("exit"), result.as_ref().unwrap_or(&1).to_string())?;
            let code = result?;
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
    let temp = private_temp()?;
    let archive = if !job.empty && (map.is_some() || backend != "local") {
        Some(workspace::snapshot(temp.path(), job.untracked)?)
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
    let mut summary = Summary {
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
        archive,
        jobs,
        next: AtomicUsize::new(0),
        map: map.is_some(),
        stream: map.is_none() && !json,
    };

    let mut exit = 0;
    let batch = &batch;
    thread::scope(|scope| {
        let threads = (0..workers)
            .map(|n| scope.spawn(move || batch.worker(n)))
            .collect::<Vec<_>>();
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
