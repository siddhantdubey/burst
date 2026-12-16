use crate::Action;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub fn home() -> Result<PathBuf> {
    let path = match env::var_os("BURST_HOME") {
        Some(path) => PathBuf::from(path),
        None => {
            PathBuf::from(env::var_os("HOME").context("set BURST_HOME or HOME")?).join(".burst")
        }
    };
    fs::create_dir_all(&path)?;
    path.canonicalize().map_err(Into::into)
}

#[derive(Serialize, Deserialize)]
pub struct Summary {
    pub id: String,
    pub backend: String,
    pub jobs: usize,
    pub workers: usize,
    pub exit: Option<u8>,
    pub elapsed_ms: Option<u128>,
}

impl Summary {
    pub fn save(&self, path: &Path) -> Result<()> {
        fs::write(path.join("new.json"), serde_json::to_vec(self)?)?;
        fs::rename(path.join("new.json"), path.join("run.json"))?;
        Ok(())
    }
}

pub fn show(path: &Path, json: bool) -> Result<()> {
    let summary: Summary = serde_json::from_slice(&fs::read(path.join("run.json"))?)?;
    let mut complete = 0;
    let mut failed = 0;
    for dir in fs::read_dir(path.join("tasks"))? {
        if let Ok(value) = fs::read_to_string(dir?.path().join("exit")) {
            complete += 1;
            if value != "0" {
                failed += 1
            }
        }
    }
    let state = match summary.exit {
        Some(0) => "done",
        Some(130) => "cancelled",
        Some(_) => "failed",
        None if fs::File::open(path.join("active"))?.try_lock().is_ok() => "interrupted",
        None if path.join("stop").exists() => "stopping",
        None => "running",
    };
    if json {
        let mut value = serde_json::to_value(&summary)?;
        value["state"] = state.into();
        value["completed"] = complete.into();
        value["failed"] = failed.into();
        value["path"] = path.join("tasks").display().to_string().into();
        println!("{value}");
    } else {
        println!(
            "{}  {}  {state}  {complete}/{}  {failed} failed",
            summary.id, summary.backend, summary.jobs
        );
    }
    Ok(())
}

pub fn inspect(home: &Path, action: Action, json: bool) -> Result<()> {
    use Action::*;
    let id = match &action {
        Status { id: None } => {
            let mut runs = Vec::new();
            for entry in fs::read_dir(home)? {
                let path = entry?.path();
                let file = path.join("run.json");
                if file.is_file() {
                    runs.push((file.metadata()?.modified()?, path))
                }
            }
            runs.sort_unstable();
            for (_, dir) in runs.iter().rev().take(20) {
                show(dir, json)?
            }
            return Ok(());
        }
        Status { id: Some(id) } | Stop { id } | Collect { id } | Costs { id } => id,
        _ => unreachable!(),
    };
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()),
        "invalid run ID"
    );
    let path = home.join(id);
    let summary: Summary =
        serde_json::from_slice(&fs::read(path.join("run.json")).context("unknown run")?)?;
    match action {
        Stop { .. } => {
            ensure!(summary.exit.is_none(), "run already finished");
            fs::write(path.join("stop"), "")?;
            show(&path, json)
        }
        Collect { .. } => {
            let tasks = path.join("tasks");
            if json {
                println!("{}", serde_json::json!({"path":tasks}))
            } else {
                println!("{}", tasks.display())
            }
            Ok(())
        }
        Costs { .. } => {
            let mut total = 0.;
            let mut reports = 0;
            for n in 0..summary.workers {
                if let Ok(raw) = fs::read_to_string(path.join(format!("cost-{n}"))) {
                    total += raw.parse::<f64>()?;
                    reports += 1;
                }
            }
            ensure!(
                summary.backend == "boat",
                "cost reporting is only available for Boat"
            );
            if json {
                println!(
                    "{}",
                    serde_json::json!({"dollars":total,"reported":reports,"workers":summary.workers})
                )
            } else {
                println!(
                    "${total:.6} ({reports}/{} workers reported)",
                    summary.workers
                )
            }
            Ok(())
        }
        _ => show(&path, json),
    }
}
