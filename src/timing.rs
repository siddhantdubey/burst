use crate::{Job, history::Summary, plan::Plan, pool, store, workspace};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{cmp::Reverse, env, path::Path};

const WINDOW: u64 = 7 * 86400;
const KEEP: usize = 9;

#[derive(Serialize, Deserialize)]
struct Sample {
    at: u64,
    elapsed_ms: u64,
    tasks: Vec<u64>,
}

#[derive(Serialize, Deserialize)]
pub struct Estimate {
    pub target: String,
    pub workers: usize,
    pub samples: usize,
    pub median_ms: Option<u64>,
}

#[derive(Serialize, Deserialize)]
pub struct Schedule {
    pub estimates: Vec<Estimate>,
    pub decision: String,
    pub order: Vec<usize>,
    pub pool_id: Option<String>,
    pub backend: String,
    pub workers: usize,
    key: String,
}

fn median(mut values: Vec<u64>) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let n = values.len();
    Some(values[n / 2].midpoint(values[(n - 1) / 2]))
}

fn history(home: &Path, key: &str) -> Result<Vec<Sample>> {
    let file = home.join("timings").join(format!("{key}.json"));
    if !file.try_exists()? {
        return Ok(Vec::new());
    }
    let mut samples: Vec<Sample> = store::read(&file)?;
    let cutoff = store::now().saturating_sub(WINDOW);
    samples.retain(|s| s.at >= cutoff);
    Ok(samples)
}

struct Candidate {
    estimate: Estimate,
    backend: String,
    pool_id: Option<String>,
    samples: Vec<Sample>,
    key: String,
}

impl Candidate {
    fn load(
        home: &Path,
        shape: &str,
        target: &str,
        backend: String,
        pool_id: Option<String>,
        workers: usize,
    ) -> Self {
        let identity = pool_id.as_deref().unwrap_or(&backend);
        let key = workspace::hash(format!("{shape}/{identity}/{workers}").as_bytes());
        let samples = history(home, &key).unwrap_or_else(|e| {
            eprintln!("ignoring unreadable timing history: {e:#}");
            Vec::new()
        });
        let estimate = Estimate {
            target: target.to_string(),
            workers,
            samples: samples.len(),
            median_ms: median(samples.iter().map(|s| s.elapsed_ms).collect()),
        };
        Self {
            estimate,
            backend,
            pool_id,
            samples,
            key,
        }
    }
}

fn prefer_pool(local: &Estimate, pool: &Estimate) -> (bool, String) {
    if pool.workers == 0 {
        return (false, format!("{} has no available slots", pool.target));
    }
    match (local.median_ms, pool.median_ms) {
        (Some(a), Some(b)) => {
            let faster = b.saturating_add(20) <= a && b.saturating_mul(10) <= a.saturating_mul(9);
            let reason = if faster { "pool wins" } else { "keeping local" };
            (
                faster,
                format!(
                    "local {a} ms, {} {b} ms. {reason} with a 10% and 20 ms margin",
                    pool.target
                ),
            )
        }
        _ => (
            false,
            format!(
                "using local until both targets have a successful sample. Measure {} with --pool {}",
                pool.target, pool.target
            ),
        ),
    }
}

pub fn choose(
    home: &Path,
    job: &mut Job,
    plan: &Plan,
    compare: Option<&str>,
    workers: usize,
) -> Result<Schedule> {
    let cwd = env::current_dir()?;
    let mut signature = cwd.as_os_str().as_encoded_bytes().to_vec();
    signature.extend(serde_json::to_vec(&(
        &job.command,
        &job.ssh,
        &job.from,
        job.canary,
        job.untracked,
        job.resumable,
        &plan.files,
    ))?);
    let shape = workspace::hash(&signature);
    let backend = if job.boat {
        "boat"
    } else if !job.ssh.is_empty() {
        "ssh"
    } else {
        "local"
    };
    let direct = Candidate::load(home, &shape, backend, backend.into(), None, workers);
    let mut estimates = Vec::new();
    let mut decision = format!("requested {backend}");
    let chosen = if let Some(name) = compare.or(job.pool.as_deref()) {
        let info = pool::inspect(home, name)?;
        let pool = Candidate::load(
            home,
            &shape,
            name,
            info.backend,
            Some(info.id),
            workers.min(info.available),
        );
        if compare.is_some() {
            let (prefer, why) = prefer_pool(&direct.estimate, &pool.estimate);
            decision = why;
            if prefer {
                job.pool = Some(name.to_owned());
                estimates.push(direct.estimate);
                pool
            } else {
                estimates.push(pool.estimate);
                direct
            }
        } else {
            ensure!(info.available > 0, "pool {name} unavailable or busy");
            decision = format!("requested pool {name}");
            pool
        }
    } else {
        direct
    };
    let mut order: Vec<_> = (0..plan.files.len().max(1)).collect();
    if !chosen.samples.is_empty() {
        let costs: Vec<_> = order
            .iter()
            .map(|&i| {
                median(
                    chosen
                        .samples
                        .iter()
                        .filter_map(|s| s.tasks.get(i).copied())
                        .collect(),
                )
                .unwrap_or(0)
            })
            .collect();
        let first = usize::from(job.canary);
        order[first..].sort_by_key(|&i| Reverse(costs[i]));
    }
    let workers = chosen.estimate.workers;
    estimates.insert(0, chosen.estimate);
    Ok(Schedule {
        estimates,
        decision,
        order,
        pool_id: chosen.pool_id,
        workers,
        backend: chosen.backend,
        key: chosen.key,
    })
}

#[derive(Deserialize)]
struct TaskResult {
    elapsed_ms: u64,
    attempt: u32,
}

pub fn record(home: &Path, run: &Path, summary: &Summary, schedule: &Schedule) -> Result<()> {
    if summary.exit != Some(0) || summary.pass != 1 || schedule.workers != summary.workers {
        return Ok(());
    }
    let mut tasks = Vec::with_capacity(summary.jobs);
    for i in 0..summary.jobs {
        let result: TaskResult =
            store::read(&run.join("tasks").join(i.to_string()).join("result.json"))?;
        if result.attempt != 1 {
            return Ok(());
        }
        tasks.push(result.elapsed_ms);
    }
    let dir = home.join("timings");
    store::private_dir(&dir)?;
    let key = &schedule.key;
    let guard = store::lock_file(&dir.join(format!("{key}.lock")))?;
    guard.lock()?;
    let mut samples = history(home, key)?;
    samples.push(Sample {
        at: store::now(),
        elapsed_ms: summary.elapsed_ms.unwrap_or_default() as u64,
        tasks,
    });
    samples.drain(..samples.len().saturating_sub(KEEP));
    store::save(&dir.join(format!("{key}.json")), &samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_and_margin_reject_noise() {
        let timed = |ms| Estimate {
            target: "bench".into(),
            workers: 1,
            samples: 3,
            median_ms: Some(ms),
        };
        assert_eq!(median(vec![500, 21, 22]), Some(22));
        assert_eq!(median(vec![100, 200]), Some(150));
        assert!(!prefer_pool(&timed(1000), &timed(940)).0);
        assert!(!prefer_pool(&timed(30), &timed(15)).0);
        assert!(prefer_pool(&timed(1000), &timed(850)).0);
    }
}
