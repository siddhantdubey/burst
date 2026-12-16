use crate::store;
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt,
    fs::File,
    path::{Path, PathBuf},
    str::FromStr,
};

#[derive(Subcommand)]
pub enum Action {
    /// Set or update shared limits for Boat starts from this BURST_HOME
    Set(Limits),
    /// Show usage, reservations and current limits
    Status,
    /// Start a fresh accounting period, keeping limits
    Reset,
    /// Remove limits, keeping usage
    Clear,
    /// Account for a failed or interrupted launch after checking Boat
    Reconcile {
        reservation: String,
        /// Confirm the worker is gone. Charges its entire reserved lifetime.
        #[arg(long, required = true)]
        confirm_stopped: bool,
    },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
struct Usd(u64);

impl FromStr for Usd {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        let (dollars, cents) = value.split_once('.').unwrap_or((value, ""));
        ensure!(
            !dollars.is_empty()
                && dollars
                    .bytes()
                    .chain(cents.bytes())
                    .all(|b| b.is_ascii_digit())
                && cents.len() <= 6,
            "use a decimal USD amount with up to six fractional digits"
        );
        let amount = dollars.parse::<u64>()?;
        ensure!(amount <= 1_000_000, "maximum USD amount is 1000000");
        let fraction = format!("{cents:0<6}").parse::<u64>()?;
        Ok(Self(amount * 1_000_000 + fraction))
    }
}

impl TryFrom<String> for Usd {
    type Error = anyhow::Error;
    fn try_from(value: String) -> Result<Self> {
        value.parse()
    }
}

impl fmt::Display for Usd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:06}", self.0 / 1_000_000, self.0 % 1_000_000)
    }
}

impl From<Usd> for String {
    fn from(value: Usd) -> String {
        value.to_string()
    }
}

#[derive(Args, Default, Serialize, Deserialize)]
pub struct Limits {
    /// Total sandbox launches in the current accounting period
    #[arg(long)]
    starts: Option<u64>,
    /// Live plus pending sandboxes, including idle pools
    #[arg(long)]
    workers: Option<u64>,
    /// Combined worker-seconds, reserving each new worker's full TTL
    #[arg(long)]
    seconds: Option<u64>,
    /// Modelled cost ceiling, with rates you supply
    #[arg(long, requires_all=["hourly","per_start"])]
    usd: Option<Usd>,
    /// Conservative USD per worker-hour
    #[arg(long, requires = "usd")]
    hourly: Option<Usd>,
    /// Conservative USD fee per launch, including any overages
    #[arg(long, requires = "usd")]
    per_start: Option<Usd>,
}

#[derive(Serialize, Deserialize)]
struct Hold {
    owner: String,
    seconds: u64,
    started: Option<u64>,
    sandbox: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Usage {
    starts: u64,
    seconds: u64,
    reported_micros: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    limits: Limits,
    used: Usage,
    reservations: BTreeMap<String, Hold>,
}

impl Ledger {
    fn totals(&self) -> (u64, u64, Option<Usd>) {
        let starts = self.used.starts + self.reservations.len() as u64;
        let reserved = self.reservations.values().map(|h| h.seconds).sum::<u64>();
        let seconds = self.used.seconds + reserved;
        let cost = self
            .limits
            .hourly
            .zip(self.limits.per_start)
            .map(|(rate, fee)| {
                let estimate = |time: u64| (u128::from(rate.0) * u128::from(time)).div_ceil(3600);
                let spent = estimate(self.used.seconds).max(self.used.reported_micros.into());
                let total = spent + estimate(reserved) + u128::from(starts) * u128::from(fee.0);
                Usd(total.try_into().unwrap_or(u64::MAX))
            });
        (starts, seconds, cost)
    }

    fn check(&self) -> Result<()> {
        let (starts, seconds, usd) = self.totals();
        let workers = self.reservations.len() as u64;
        for (name, value, max) in [
            ("starts", starts, self.limits.starts),
            ("workers", workers, self.limits.workers),
            ("worker-seconds", seconds, self.limits.seconds),
        ] {
            if let Some(max) = max {
                ensure!(
                    value <= max,
                    "Boat budget would exceed {max} {name} (requires {value})"
                );
            }
        }
        if let Some(limit) = self.limits.usd {
            let cost = usd.context("missing budget rates")?;
            ensure!(
                cost.0 <= limit.0,
                "Boat budget would exceed ${limit} (requires ${cost})"
            );
        }
        Ok(())
    }

    fn settle(&mut self, key: &str, reported: Option<f64>, full: bool) -> Result<()> {
        let hold = self
            .reservations
            .remove(key)
            .context("unknown reservation")?;
        self.used.starts += 1;
        let actual = hold.started.map(|t| store::now().saturating_sub(t) + 1);
        self.used.seconds += if full || reported.is_none() {
            hold.seconds.max(actual.unwrap_or(0))
        } else {
            actual.unwrap_or(hold.seconds)
        };
        if let Some(dollars) = reported {
            self.used.reported_micros = self
                .used
                .reported_micros
                .saturating_add((dollars * 1e6).ceil() as u64);
        }
        Ok(())
    }
}

fn transaction<T>(home: &Path, update: impl FnOnce(&mut Ledger) -> Result<T>) -> Result<T> {
    let guard = store::lock_file(&home.join("budget.lock"))?;
    guard.lock()?;
    let path = home.join("budget.json");
    let mut ledger = if path.try_exists()? {
        store::read(&path)?
    } else {
        Ledger::default()
    };
    let result = update(&mut ledger)?;
    store::save_durable(&path, &ledger)?;
    Ok(result)
}

pub struct Reservations {
    pub ttl: u64,
    home: PathBuf,
    owner: String,
    _lock: File,
}

impl Reservations {
    pub fn reserve(home: &Path, owner: String, workers: usize, ttl: u64) -> Result<Self> {
        let lock = store::lock_file(&home.join(format!(".{owner}.active")))?;
        lock.try_lock().context("budget owner already active")?;
        transaction(home, |ledger| {
            for n in 0..workers {
                let key = format!("{owner}-{n}");
                ensure!(
                    !ledger.reservations.contains_key(&key),
                    "unsettled reservation {key}"
                );
                ledger.reservations.insert(
                    key,
                    Hold {
                        owner: owner.clone(),
                        seconds: ttl,
                        started: None,
                        sandbox: None,
                    },
                );
            }
            ledger.check()
        })?;
        Ok(Self {
            home: home.to_owned(),
            owner,
            ttl,
            _lock: lock,
        })
    }

    pub fn start(&self, n: usize) -> Result<Ticket> {
        let ticket = Ticket::new(&self.home, format!("{}-{n}", self.owner));
        transaction(&self.home, |ledger| {
            let hold = ledger
                .reservations
                .get_mut(&ticket.key)
                .context("missing reservation")?;
            ensure!(hold.started.is_none(), "duplicate launch");
            hold.started = Some(store::now());
            Ok(())
        })?;
        Ok(ticket)
    }
}

impl Drop for Reservations {
    fn drop(&mut self) {
        if let Err(error) = transaction(&self.home, |ledger| {
            ledger
                .reservations
                .retain(|_, h| h.owner != self.owner || h.started.is_some());
            Ok(())
        }) {
            eprintln!("budget cleanup: {error:#}");
        }
    }
}

#[derive(Clone)]
pub struct Ticket {
    home: PathBuf,
    key: String,
}

impl Ticket {
    pub fn new(home: &Path, key: String) -> Self {
        Self {
            home: home.to_owned(),
            key,
        }
    }
    pub fn label(&self) -> String {
        format!("burst={}", self.key)
    }

    pub fn bind(&self, host: &str) -> Result<()> {
        transaction(&self.home, |ledger| {
            ledger
                .reservations
                .get_mut(&self.key)
                .context("missing reservation")?
                .sandbox = Some(host.to_owned());
            Ok(())
        })
    }

    pub fn confirmed_stopped(&self) -> Result<()> {
        transaction(&self.home, |ledger| {
            if ledger.reservations.contains_key(&self.key) {
                ledger.settle(&self.key, None, true)?;
            }
            Ok(())
        })
    }

    pub fn finish(&self, usage: Option<f64>) -> Result<()> {
        transaction(&self.home, |ledger| ledger.settle(&self.key, usage, false))
    }
}

pub fn dispatch(home: &Path, action: Action, json: bool) -> Result<u8> {
    transaction(home, |ledger| {
        match action {
            Action::Set(new) => {
                let prev = &mut ledger.limits;
                ensure!(
                    new.starts.is_some()
                        || new.seconds.is_some()
                        || new.workers.is_some()
                        || new.usd.is_some(),
                    "supply at least one limit"
                );
                prev.starts = new.starts.or(prev.starts);
                prev.workers = new.workers.or(prev.workers);
                prev.seconds = new.seconds.or(prev.seconds);
                if new.usd.is_some() {
                    ensure!(
                        new.hourly.is_some_and(|r| r.0 > 0),
                        "hourly rate must be positive"
                    );
                    prev.usd = new.usd;
                    prev.hourly = new.hourly;
                    prev.per_start = new.per_start;
                }
            }
            Action::Status => (),
            Action::Clear => ledger.limits = Limits::default(),
            Action::Reset => {
                ensure!(
                    ledger.reservations.is_empty(),
                    "close or reconcile outstanding workers first"
                );
                ledger.used = Usage::default();
            }
            Action::Reconcile { reservation, .. } => {
                let hold = ledger
                    .reservations
                    .get(&reservation)
                    .context("unknown reservation")?;
                let lock = store::lock_file(&home.join(format!(".{}.active", hold.owner)))?;
                lock.try_lock().context("reservation is still in use")?;
                if let Some(id) = hold.owner.strip_prefix("pool-") {
                    ensure!(
                        !crate::pool::registered(home, id)?,
                        "close the pool first. If every worker was stopped externally, use burst pool close NAME --confirm-stopped"
                    );
                }
                if hold.started.is_none() {
                    ledger.reservations.remove(&reservation);
                } else {
                    ledger.settle(&reservation, None, true)?;
                }
            }
        }
        let (starts, seconds, usd) = ledger.totals();
        let workers = ledger.reservations.len();
        if json {
            println!(
                "{}",
                serde_json::json!({"limits":ledger.limits,"used":ledger.used,"reservations":ledger.reservations,"workers":workers,"starts":starts,"seconds":seconds,"estimated_usd":usd})
            );
        } else {
            println!("Boat · {starts} starts · {seconds} worker-seconds · {workers} reserved");
            if let Some(estimate) = usd {
                println!("modelled cost including holds: ${estimate}")
            }
            println!("limits: {}", serde_json::to_string(&ledger.limits)?);
            for (key, h) in &ledger.reservations {
                println!(
                    "{key}  {}  {}s",
                    h.sandbox.as_deref().unwrap_or("pending"),
                    h.seconds
                );
            }
        }
        Ok(0)
    })
}
