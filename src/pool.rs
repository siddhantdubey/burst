use crate::{
    budget::{Reservations, Ticket},
    remote::{self, Remote},
    store,
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, TryLockError},
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub enum Action {
    /// Set up reusable workers with a private cache per slot
    Create(Create),
    /// List worker counts, current occupancy and expiration times
    List,
    /// Remove idle workers, their caches and any associated sandboxes
    Close {
        name: String,
        /// All Boat workers were already stopped externally. Account their full TTL.
        #[arg(long)]
        confirm_stopped: bool,
    },
}

#[derive(Args)]
pub struct Create {
    name: String,
    /// Create local cache directories
    #[arg(long, group = "kind")]
    local: bool,
    /// Connect to this host (repeat to assign slots round-robin)
    #[arg(long, group = "kind")]
    ssh: Vec<String>,
    /// Create paid Boat workers
    #[arg(long, group = "kind")]
    boat: bool,
    /// Start Boat workers from a saved snapshot
    #[arg(long, requires = "boat")]
    from: Option<String>,
    /// Maximum Boat pool lifetime in seconds
    #[arg(long, requires = "boat", value_parser=clap::value_parser!(u64).range(60..=86400))]
    ttl: Option<u64>,
    /// Number of independent slots. Defaults to one per host.
    #[arg(short, long, value_parser=clap::value_parser!(u16).range(1..=256))]
    workers: Option<u16>,
}

#[derive(Serialize, Deserialize)]
struct Pool {
    name: String,
    id: String,
    backend: String,
    ready: bool,
    expires: Option<u64>,
    hosts: Vec<String>,
    #[serde(default)]
    accounted: bool,
}

pub struct Lease {
    _lock: File,
    pub dir: PathBuf,
    pub remote: Option<Remote>,
}

pub struct Allocation {
    _lock: File,
    pub id: String,
    pub backend: String,
    pub slots: Vec<Lease>,
}

fn path(home: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        (1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "pool names must contain 1 to 64 letters, digits, hyphens or underscores"
    );
    Ok(home.join("pools").join(name))
}

fn lock(dir: &Path, exclusive: bool) -> Result<File> {
    let parent = dir.parent().unwrap();
    store::private_dir(parent)?;
    // The guard is outside the pool so deleting/recreating a name cannot split the lock.
    let guard = store::lock_file(&dir.with_extension("lock"))?;
    let result = if exclusive {
        guard.try_lock()
    } else {
        guard.try_lock_shared()
    };
    result.context("pool is busy")?;
    Ok(guard)
}

impl Pool {
    fn expired(&self) -> bool {
        self.expires.is_some_and(|end| end <= store::now())
    }

    fn target(&self, dir: &Path, n: usize) -> Result<Option<Remote>> {
        if self.backend == "local" {
            return Ok(None);
        }
        let root = format!(".burst-pool-{}-{n}", self.id);
        Ok(Some(Remote::pool(
            &self.hosts[n],
            self.backend == "boat",
            root,
            dir.join(n.to_string()),
            self.accounted.then(|| {
                Ticket::new(
                    dir.parent().unwrap().parent().unwrap(),
                    format!("pool-{}-{n}", self.id),
                )
            }),
        )?))
    }

    fn save(&self, dir: &Path) -> Result<()> {
        store::save(&dir.join("pool.json"), self)
    }

    fn status(&self, dir: &Path) -> Result<serde_json::Value> {
        let mut busy = 0;
        for i in 0..self.hosts.len() {
            let file = File::open(dir.join(i.to_string()).join("lease"))?;
            if let Err(TryLockError::WouldBlock) = file.try_lock() {
                busy += 1;
            }
        }
        let state = if !self.ready {
            "incomplete"
        } else if self.expired() {
            "expired"
        } else {
            "ready"
        };
        Ok(
            serde_json::json!({"name":self.name,"id":self.id,"backend":self.backend,
            "state":state, "workers":self.hosts.len(),"busy":busy,"expires":self.expires}),
        )
    }

    fn close(&mut self, dir: &Path, confirm_stopped: bool) -> Result<()> {
        ensure!(
            !confirm_stopped || self.backend == "boat",
            "--confirm-stopped only applies to Boat pools"
        );
        self.ready = false;
        self.save(dir)?;
        while !self.hosts.is_empty() {
            let i = self.hosts.len() - 1;
            if let Some(remote) = self.target(dir, i)? {
                if confirm_stopped {
                    remote.confirmed_stopped()?;
                } else {
                    remote.destroy()?;
                }
            }
            self.hosts.pop();
            self.save(dir)?;
        }
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}

fn create(home: &Path, config: Create) -> Result<serde_json::Value> {
    ensure!(
        config.local || config.boat || !config.ssh.is_empty(),
        "choose --local, --ssh HOST or --boat"
    );
    ensure!(
        !config.boat || config.ttl.is_some(),
        "set --ttl SECONDS for a Boat pool"
    );
    ensure!(
        config.ssh.iter().all(|h| remote::valid_host(h)),
        "invalid SSH host"
    );
    let count = config
        .workers
        .map(usize::from)
        .unwrap_or(config.ssh.len().max(1));
    ensure!(count <= 256, "maximum 256 workers");
    let dir = path(home, &config.name)?;
    let _lock = lock(&dir, true)?;
    ensure!(!dir.try_exists()?, "pool {} already exists", config.name);
    let backend = if config.local {
        "local"
    } else if config.boat {
        "boat"
    } else {
        "ssh"
    };
    let mut pool = Pool {
        name: config.name,
        id: store::unique_id()?,
        backend: backend.into(),
        ready: false,
        expires: config.ttl.map(|ttl| store::now() + ttl),
        hosts: Vec::new(),
        accounted: config.boat,
    };
    let budget = config
        .ttl
        .map(|ttl| Reservations::reserve(home, format!("pool-{}", pool.id), count, ttl))
        .transpose()?;
    store::private_dir(&dir)?;
    pool.save(&dir)?;
    let mut setup = || -> Result<()> {
        for n in 0..count {
            let slot = dir.join(n.to_string());
            store::private_dir(&slot.join("cache"))?;
            File::create(slot.join("lease"))?;
            let host = if let Some(end) = pool.expires {
                let remaining = end.saturating_sub(store::now());
                ensure!(remaining >= 30, "pool expired while starting");
                let ticket = budget.as_ref().context("missing reservation")?.start(n)?;
                remote::provision(config.from.as_deref(), remaining, &ticket)?
            } else if config.local {
                String::new()
            } else {
                config.ssh[n % config.ssh.len()].clone()
            };
            pool.hosts.push(host);
            pool.save(&dir)?;
            if let Some(remote) = pool.target(&dir, n)? {
                remote.initialize()?;
            }
        }
        pool.ready = true;
        pool.save(&dir)
    };
    if let Err(error) = setup() {
        if let Err(cleanup) = pool.close(&dir, false) {
            eprintln!(
                "cleanup failed: {cleanup:#}. Retry with burst pool close {}",
                pool.name
            );
        }
        return Err(error);
    }
    pool.status(&dir)
}

pub fn acquire(home: &Path, name: &str, count: usize) -> Result<Allocation> {
    let dir = path(home, name)?;
    let guard = lock(&dir, false)?;
    let pool: Pool =
        store::read(&dir.join("pool.json")).with_context(|| format!("cannot open pool {name}"))?;
    ensure!(
        pool.ready && !pool.expired(),
        "pool {name} expired or incomplete, run burst pool close {name}"
    );
    let mut slots = Vec::new();
    for n in 0..pool.hosts.len() {
        if slots.len() >= count {
            break;
        }
        let slot = dir.join(n.to_string());
        let file = File::open(slot.join("lease"))?;
        match file.try_lock() {
            Ok(()) => slots.push(Lease {
                _lock: file,
                dir: slot,
                remote: pool.target(&dir, n)?,
            }),
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    ensure!(!slots.is_empty(), "all workers in pool {name} are busy");
    Ok(Allocation {
        _lock: guard,
        id: pool.id,
        backend: pool.backend,
        slots,
    })
}

pub struct Info {
    pub id: String,
    pub available: usize,
    pub backend: String,
}

pub fn inspect(home: &Path, name: &str) -> Result<Info> {
    let dir = path(home, name)?;
    let guard = lock(&dir, false)?;
    let pool: Pool = store::read(&dir.join("pool.json"))?;
    let mut available = 0;
    if !pool.expired() && pool.ready {
        for n in 0..pool.hosts.len() {
            let slot = File::open(dir.join(n.to_string()).join("lease"))?;
            if slot.try_lock().is_ok() {
                available += 1
            }
        }
    }
    drop(guard);
    Ok(Info {
        id: pool.id,
        available,
        backend: pool.backend,
    })
}

pub fn registered(home: &Path, id: &str) -> Result<bool> {
    let root = home.join("pools");
    if root.try_exists()? {
        for entry in fs::read_dir(root)? {
            let config = entry?.path().join("pool.json");
            if config.is_file() && store::read::<Pool>(&config)?.id == id {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub fn dispatch(home: &Path, action: Action, json: bool) -> Result<u8> {
    let results = match action {
        Action::Create(config) => vec![create(home, config)?],
        Action::List => {
            let mut results = Vec::new();
            let pools = home.join("pools");
            if pools.try_exists()? {
                for entry in fs::read_dir(pools)? {
                    let dir = entry?.path();
                    if !dir.join("pool.json").is_file() {
                        continue;
                    }
                    let pool: Pool = store::read(&dir.join("pool.json"))?;
                    results.push(pool.status(&dir)?);
                }
            }
            results.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
            results
        }
        Action::Close {
            name,
            confirm_stopped,
        } => {
            let dir = path(home, &name)?;
            let _lock = lock(&dir, true)?;
            if !dir.is_dir() {
                bail!("unknown pool {name}")
            }
            let mut pool: Pool = store::read(&dir.join("pool.json"))?;
            pool.close(&dir, confirm_stopped)?;
            vec![
                serde_json::json!({"name":name,"state":"closed","workers":0,"busy":0,"backend":pool.backend}),
            ]
        }
    };
    for row in results {
        if json {
            println!("{row}")
        } else {
            println!(
                "{}  {}  {}  {}/{} busy",
                row["name"].as_str().unwrap(),
                row["backend"].as_str().unwrap(),
                row["state"].as_str().unwrap(),
                row["busy"],
                row["workers"]
            );
        }
    }
    Ok(0)
}
