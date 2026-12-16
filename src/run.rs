use crate::{
    Job,
    budget::Reservations,
    history::{Summary, show},
    pool::{self, Allocation, Lease},
    process,
    recovery::{self, Recipe},
    remote::{self, Remote},
    store,
    task::Task,
    workspace,
};
use anyhow::{Result, ensure};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::Mutex,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    sync::mpsc::Sender,
    thread,
    time::Instant,
};

struct Batch<'a> {
    job: &'a Job,
    slots: &'a [Lease],
    budget: Option<&'a Reservations>,
    ttl: u64,
    run: &'a Path,
    snapshot: Option<&'a workspace::Snapshot>,
    pending: &'a [usize],
    pass: usize,
    transfers: Mutex<Vec<remote::Transfer>>,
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
        let slot = self.slots.get(n);
        let mut remote = if let Some(slot) = slot {
            slot.remote.as_ref().map(|r| r.for_run(self.run, self.pass))
        } else if self.job.boat || !self.job.ssh.is_empty() {
            let ticket = self.budget.map(|b| b.start(n)).transpose()?;
            Some(Remote::start(
                self.job, n, self.pass, self.run, self.ttl, ticket,
            )?)
        } else {
            None
        };
        let result = self.tasks(remote.as_mut(), slot, gate);
        if let Some(remote) = remote {
            remote.finish(self.run, n, self.pass)?;
        }
        result
    }

    fn tasks(
        &self,
        mut remote: Option<&mut Remote>,
        slot: Option<&Lease>,
        mut gate: Option<Sender<()>>,
    ) -> Result<u8> {
        if let Some(remote) = &mut remote
            && let Some(report) =
                remote.prepare(self.snapshot, slot.map(|s| s.dir.as_path()), self.run)?
        {
            self.transfers.lock().unwrap().push(report);
        }
        let mut exit = 0;
        loop {
            let offset = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(&index) = self.pending.get(offset) else {
                break;
            };
            if self.halted.load(Ordering::Acquire) {
                break;
            }
            if process::cancelled(self.run) {
                return Ok(130);
            }
            let dir = self.run.join("tasks").join(index.to_string());

            let args = if let Some(plan) = &self.job.plan {
                plan.arguments(&self.job.command, index)
            } else if self.map {
                self.job
                    .command
                    .iter()
                    .map(|arg| arg.replace("{i}", &index.to_string()))
                    .collect()
            } else {
                self.job.command.clone()
            };
            let mut task = Task {
                attempt: if self.pass > 1 {
                    recovery::next_attempt(self.run, index, &dir)?
                } else {
                    1
                },
                index,
                dir: &dir,
                run: self.run,
                args,
                timeout: self.job.timeout.into(),
                stream: self.stream,
                cache: slot.map(|s| s.dir.as_path()),
            };
            let result = task.execute(
                self.job,
                self.map || self.job.empty || self.job.resumable || slot.is_some(),
                self.snapshot.map(|s| s.archive.as_path()),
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
    ensure!(!job.command.is_empty(), "supply a command after --");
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
    let start = Instant::now();
    let run = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .prefix("")
        .rand_bytes(12)
        .tempdir_in(home)?;
    let dir = run.path();
    let temp = store::private_temp()?;
    let snapshot = if !job.empty
        && (map.is_some() || backend != "local" || job.resumable || job.pool.is_some())
    {
        let dest = if job.resumable { dir } else { temp.path() };
        Some(workspace::snapshot(home, dest, job.untracked)?)
    } else {
        None
    };
    fs::create_dir(dir.join("tasks"))?;
    let lock = fs::File::create(dir.join("active"))?;
    lock.lock()?;
    let id = dir.file_name().unwrap().to_str().unwrap().to_string();
    let jobs = map.unwrap_or(1);
    if let Some(input) = &snapshot {
        if let Some(plan) = &job.plan {
            plan.verify(input)?;
            store::save(&dir.join("plan.json"), plan)?;
        }
        store::save(&dir.join("input.json"), &input.manifest)?;
        if job.untracked {
            fs::write(dir.join("untracked"), "")?
        }
    }
    let mut summary = Summary {
        input: snapshot.as_ref().map(|s| s.manifest.digest.clone()),
        id,
        pool: job.pool.clone(),
        pool_id: job
            .plan
            .as_ref()
            .and_then(|p| p.schedule.as_ref())
            .and_then(|s| s.pool_id.clone()),
        backend: backend.into(),
        jobs,
        workers,
        sync: Vec::new(),
        uploaded_bytes: 0,
        resumable: job.resumable,
        errors: Vec::new(),
        pass: 1,
        reused: 0,
        exit: None,
        elapsed_ms: None,
    };
    let recipe = Recipe::save(dir, job, map.is_some(), snapshot.as_ref())?;
    let allocation = allocate(home, &mut summary, jobs)?;
    let budget = reserve(home, &recipe.job, &summary, jobs)?;
    let dir = run.keep();
    let pending = order(&recipe.job, jobs);
    Session {
        summary,
        recipe,
        snapshot,
        pending,
        allocation,
        budget,
        start,
    }
    .drive(&dir, json)
}

fn order(job: &Job, jobs: usize) -> Vec<usize> {
    job.plan
        .as_ref()
        .and_then(|p| p.schedule.as_ref())
        .map(|s| s.order.clone())
        .unwrap_or_else(|| (0..jobs).collect())
}

pub fn resume(home: &Path, id: &str, json: bool) -> Result<u8> {
    let start = Instant::now();
    let dir = store::run_dir(home, id)?;
    let lock = fs::File::open(dir.join("active"))?;
    ensure!(lock.try_lock().is_ok(), "run {id} is already active");
    let (mut recipe, snapshot) = Recipe::load(&dir)?;
    recipe.job.detach = false;
    let mut summary: Summary = store::read(&dir.join("run.json"))?;
    let pending = order(&recipe.job, summary.jobs)
        .into_iter()
        .filter(|i| !recovery::reusable(&dir.join("tasks").join(i.to_string())))
        .collect::<Vec<_>>();
    if pending.is_empty() {
        show(&dir, json)?;
        return Ok(summary.exit.unwrap_or(1));
    }
    summary.pass += 1;
    let allocation = allocate(home, &mut summary, pending.len())?;
    let budget = reserve(home, &recipe.job, &summary, pending.len())?;
    if dir.join("stop").try_exists()? {
        fs::remove_file(dir.join("stop"))?;
    }
    summary.errors.clear();
    summary.sync.clear();
    summary.uploaded_bytes = 0;
    summary.exit = None;
    summary.elapsed_ms = None;
    summary.reused = summary.jobs - pending.len();
    Session {
        summary,
        recipe,
        snapshot,
        pending,
        allocation,
        budget,
        start,
    }
    .drive(&dir, json)
}

fn allocate(home: &Path, summary: &mut Summary, pending: usize) -> Result<Option<Allocation>> {
    let Some(name) = &summary.pool else {
        return Ok(None);
    };
    if pending == 0 {
        return Ok(None);
    }
    let pool = pool::acquire(home, name, summary.workers.min(pending))?;
    ensure!(
        summary.pool_id.as_ref().is_none_or(|id| id == &pool.id),
        "pool {name} was replaced, start a new run"
    );
    summary.backend.clone_from(&pool.backend);
    summary.pool_id = Some(pool.id.clone());
    summary.workers = pool.slots.len();
    Ok(Some(pool))
}

fn reserve(
    home: &Path,
    job: &Job,
    summary: &Summary,
    pending: usize,
) -> Result<Option<Reservations>> {
    if !job.boat || pending == 0 {
        return Ok(None);
    }
    let ttl = job.ttl.unwrap_or_else(|| {
        (u64::from(job.timeout) + 90)
            .saturating_mul(pending as u64)
            .saturating_mul(1 + u64::from(job.retries))
            .saturating_add(300)
            .min(86400)
    });
    let owner = format!("run-{}-{}", summary.id, summary.pass);
    Ok(Some(Reservations::reserve(
        home,
        owner,
        summary.workers.min(pending),
        ttl,
    )?))
}

struct Session {
    summary: Summary,
    recipe: Recipe,
    snapshot: Option<workspace::Snapshot>,
    pending: Vec<usize>,
    allocation: Option<Allocation>,
    budget: Option<Reservations>,
    start: Instant,
}

impl Session {
    fn drive(self, dir: &Path, json: bool) -> Result<u8> {
        let Self {
            mut summary,
            recipe,
            snapshot,
            pending,
            allocation,
            budget,
            start,
        } = self;
        ctrlc::set_handler(|| process::INTERRUPTED.store(true, Ordering::Relaxed))?;
        let workers = summary.workers.min(pending.len());
        let job = &recipe.job;
        summary.save(dir)?;
        eprintln!(
            "burst {} · {} · {} task(s) on {workers} worker(s) · {} reused",
            summary.id,
            summary.backend,
            pending.len(),
            summary.reused
        );
        if job.detach {
            use std::io::Write;
            println!("{}", summary.id);
            std::io::stdout().flush()?;
        }
        let batch = Batch {
            job,
            budget: budget.as_ref(),
            ttl: budget.as_ref().map_or(0, |b| b.ttl),
            slots: allocation.as_ref().map_or(&[], |a| a.slots.as_slice()),
            run: dir,
            snapshot: snapshot.as_ref(),
            pending: &pending,
            pass: summary.pass,
            transfers: Mutex::new(Vec::new()),
            next: AtomicUsize::new(0),
            halted: AtomicBool::new(false),
            map: recipe.map,
            stream: !recipe.map && !json && !job.detach,
        };

        let mut exit = 0;
        let batch = &batch;
        thread::scope(|scope| {
            let mut threads = Vec::with_capacity(workers);
            let mut first = 0;
            if job.canary && workers > 0 {
                let (tx, rx) = std::sync::mpsc::channel();
                threads.push(scope.spawn(move || batch.worker(0, Some(tx))));
                first = if rx.recv().is_ok() { 1 } else { workers };
            }
            for n in first..workers {
                if batch.next.load(Ordering::Relaxed) >= pending.len() {
                    break;
                }
                threads.push(scope.spawn(move || batch.worker(n, None)));
            }
            for handle in threads {
                let code = handle.join().unwrap().unwrap_or_else(|e| {
                    summary.errors.push(format!("{e:#}"));
                    eprintln!("burst: {e:#}");
                    1
                });
                if exit == 0 {
                    exit = code
                }
            }
        });
        if process::cancelled(dir) {
            exit = 130
        }
        summary.sync = std::mem::take(&mut *batch.transfers.lock().unwrap());
        summary.uploaded_bytes = summary.sync.iter().map(|r| r.bytes).sum();
        summary.exit = Some(exit);
        summary.elapsed_ms = Some(start.elapsed().as_millis());
        summary.save(dir)?;
        if let Some(schedule) = job.plan.as_ref().and_then(|p| p.schedule.as_ref())
            && let Err(error) =
                crate::timing::record(dir.parent().unwrap(), dir, &summary, schedule)
        {
            eprintln!("could not save timing history: {error:#}");
        }
        if !job.detach && (json || recipe.map) {
            show(dir, json)?
        }
        Ok(exit)
    }
}
