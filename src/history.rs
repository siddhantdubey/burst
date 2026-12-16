use crate::{Action, plan::Plan, store};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

#[derive(Serialize, Deserialize)]
pub struct Summary {
    pub id: String,
    pub backend: String,
    pub input: Option<String>,
    pub pool: Option<String>,
    pub pool_id: Option<String>,
    pub jobs: usize,
    pub workers: usize,
    #[serde(default)]
    pub sync: Vec<crate::remote::Transfer>,
    #[serde(default)]
    pub uploaded_bytes: u64,
    #[serde(default)]
    pub resumable: bool,
    #[serde(default)]
    pub reused: usize,
    #[serde(default)]
    pub pass: usize,
    #[serde(default)]
    pub errors: Vec<String>,
    pub exit: Option<u8>,
    pub elapsed_ms: Option<u128>,
}

impl Summary {
    pub fn save(&self, path: &Path) -> Result<()> {
        store::save(&path.join("run.json"), self)
    }

    fn state(&self, path: &Path) -> Result<&'static str> {
        Ok(match self.exit {
            Some(0) => "done",
            Some(130) => "cancelled",
            Some(_) => "failed",
            None if fs::File::open(path.join("active"))?.try_lock().is_ok() => "interrupted",
            None if path.join("stop").exists() => "stopping",
            None => "running",
        })
    }
}

pub fn show(path: &Path, json: bool) -> Result<()> {
    let summary: Summary = store::read(&path.join("run.json"))?;
    let mut complete = 0;
    let mut failed = Vec::new();
    for dir in fs::read_dir(path.join("tasks"))? {
        let dir = dir?;
        let Ok(index) = dir.file_name().to_string_lossy().parse::<usize>() else {
            continue;
        };
        if let Ok(value) = fs::read_to_string(dir.path().join("exit")) {
            complete += 1;
            if value != "0" {
                failed.push(index)
            }
        }
    }
    failed.sort_unstable();
    let plan = store::read::<Plan>(&path.join("plan.json")).ok();
    let state = summary.state(path)?;
    if json {
        let mut value = serde_json::to_value(&summary)?;
        value["state"] = state.into();
        value["completed"] = complete.into();
        value["failed"] = failed.len().into();
        if let Some(p) = plan {
            value["kind"] = p.kind.into();
            if let Some(schedule) = p.schedule {
                value["decision"] = schedule.decision.into();
                value["estimates"] = serde_json::to_value(schedule.estimates)?;
            }
            value["failed_files"] = failed
                .iter()
                .filter_map(|&i| p.files.get(i).cloned())
                .collect::<Vec<_>>()
                .into();
        }
        value["failed_indices"] = failed.into();
        value["path"] = path.join("tasks").display().to_string().into();
        println!("{value}");
    } else {
        println!(
            "{}  {}  {state}  {complete}/{}  {} failed",
            summary.id,
            summary.backend,
            summary.jobs,
            failed.len()
        );
        for error in summary.errors {
            eprintln!("{error}");
        }
        if let Some(index) = failed.first() {
            if let Some(name) = plan.as_ref().and_then(|p| p.files.get(*index)) {
                eprintln!("failed: {name}");
            }
            eprintln!("inspect with: burst logs {} {index}", summary.id)
        }
    }
    Ok(())
}

fn recent(home: &Path, json: bool) -> Result<()> {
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
    Ok(())
}

fn costs(path: &Path, summary: &Summary, json: bool) -> Result<()> {
    ensure!(
        summary.backend == "boat",
        "cost reporting is only available for Boat"
    );
    ensure!(
        summary.pool.is_none(),
        "pooled workers are shared across runs, use the provider usage report"
    );
    let mut total = 0.;
    let mut reports = 0;
    let mut workers = 0;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("worker-") {
            workers += 1;
        } else if name.starts_with("cost-") {
            total += fs::read_to_string(entry.path())?.parse::<f64>()?;
            reports += 1;
        }
    }
    if json {
        println!(
            "{}",
            serde_json::json!({"dollars":total,"reported":reports,"workers":workers})
        )
    } else {
        println!("${total:.6} ({reports}/{} workers reported)", workers)
    }
    Ok(())
}

fn tail(path: &Path, bytes: u64) -> Result<Vec<u8>> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(bytes)))?;
    let mut data = Vec::new();
    file.take(bytes).read_to_end(&mut data)?;
    Ok(data)
}

fn logs(path: &Path, index: usize, bytes: u64, json: bool) -> Result<()> {
    let dir = path.join("tasks").join(index.to_string());
    ensure!(dir.is_dir(), "task {index} has not started");
    let stdout = tail(&dir.join("stdout"), bytes)?;
    let stderr = tail(&dir.join("stderr"), bytes)?;
    let error = tail(&dir.join("error"), bytes)?;
    if json {
        let plan = store::read::<Plan>(&path.join("plan.json")).ok();
        let file = plan.as_ref().and_then(|p| p.files.get(index));
        let exit = fs::read_to_string(dir.join("exit"))
            .ok()
            .and_then(|s| s.parse::<u8>().ok());
        println!(
            "{}",
            serde_json::json!({"index":index,"file":file,"exit":exit,"stdout":String::from_utf8_lossy(&stdout),"stderr":String::from_utf8_lossy(&stderr),"error":String::from_utf8_lossy(&error),"out":dir.join("out")})
        );
    } else {
        io::stdout().write_all(&stdout)?;
        io::stderr().write_all(&stderr)?;
        if !error.is_empty() {
            eprintln!("{}", String::from_utf8_lossy(&error))
        }
    }
    Ok(())
}

pub fn inspect(home: &Path, action: Action, json: bool) -> Result<()> {
    use Action::*;
    let id = match &action {
        Status { id: None } => return recent(home, json),
        Status { id: Some(id) } | Stop { id } | Collect { id } | Costs { id } | Logs { id, .. } => {
            id
        }
        _ => unreachable!(),
    };
    let path = store::run_dir(home, id)?;
    match action {
        Stop { .. } => {
            let summary: Summary = store::read(&path.join("run.json"))?;
            ensure!(
                matches!(summary.state(&path)?, "running" | "stopping"),
                "run is no longer active"
            );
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
        Logs { index, bytes, .. } => logs(&path, index, bytes, json),
        Costs { .. } => costs(&path, &store::read(&path.join("run.json"))?, json),
        _ => show(&path, json),
    }
}
