use crate::{Job, run, timing, workspace};
use anyhow::{Result, bail, ensure};
use clap::Args;
use globset::GlobBuilder;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path, thread};

#[derive(Args)]
pub struct Options {
    /// Maximum concurrent workers. Defaults to the CPU count capped at eight, or one for new Boat workers.
    #[arg(short,long,value_parser=clap::value_parser!(u16).range(1..=256))]
    workers: Option<u16>,
    /// One task for each matching input. Pass {file} as a separate argument.
    #[arg(long, value_name = "GLOB")]
    each: Option<String>,
    /// Choose local or this existing pool using successful historical runs
    #[arg(long,value_name="NAME",conflicts_with_all=["ssh","boat","pool"])]
    compare: Option<String>,
    #[command(flatten)]
    pub job: Job,
}

#[derive(Serialize, Deserialize)]
pub struct Plan {
    pub kind: String,
    pub files: Vec<String>,
    pub reason: String,
    inventory: String,
    pub schedule: Option<timing::Schedule>,
}

fn node(name: &str) -> bool {
    let path = Path::new(name);
    if !matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("js" | "cjs" | "mjs" | "ts" | "cts" | "mts")
    ) {
        return false;
    }
    let parts = name.split('/');
    if parts.clone().any(|s| s == "node_modules") {
        return false;
    }
    let stem = path.file_stem().unwrap().to_str().unwrap();
    parts.into_iter().any(|s| s == "test")
        || stem == "test"
        || stem.starts_with("test-")
        || [".test", "-test", "_test"]
            .iter()
            .any(|s| stem.ends_with(s))
}

fn pytest(name: &str) -> bool {
    let mut parts = name.rsplit('/');
    let file = parts.next().unwrap();
    file.ends_with(".py")
        && (file.starts_with("test_") || file.ends_with("_test.py"))
        && !parts.any(|part| {
            part.starts_with('.') || matches!(part, "node_modules" | "venv" | "build" | "dist")
        })
}

fn custom_pytest(paths: &[String]) -> Result<bool> {
    for path in paths {
        if matches!(
            path.as_str(),
            "pytest.ini"
                | "pytest.toml"
                | ".pytest.ini"
                | ".pytest.toml"
                | "pyproject.toml"
                | "tox.ini"
                | "setup.cfg"
        ) {
            let text = fs::read_to_string(path)?;
            if [
                "testpaths",
                "python_files",
                "norecursedirs",
                "addopts",
                "collect_ignore",
            ]
            .iter()
            .any(|s| text.contains(s))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

impl Plan {
    fn discover(paths: &[String], command: &mut Vec<String>, each: Option<&str>) -> Result<Self> {
        let inventory = workspace::hash(&serde_json::to_vec(paths)?);
        let single = |reason: &str| Self {
            kind: "single".into(),
            files: vec![],
            reason: reason.into(),
            schedule: None,
            inventory: inventory.clone(),
        };
        if let Some(pattern) = each {
            let glob = GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()?
                .compile_matcher();
            ensure!(
                command.iter().skip(1).any(|arg| arg == "{file}"),
                "pass {{file}} as a separate argument after the program"
            );
            let files: Vec<_> = paths.iter().filter(|p| glob.is_match(p)).cloned().collect();
            ensure!(!files.is_empty(), "no snapshot files match {pattern}");
            return Ok(Self {
                kind: "each".into(),
                files,
                reason: format!("input pattern {pattern}"),
                schedule: None,
                inventory,
            });
        }
        if command.is_empty() {
            match (
                paths.iter().any(|p| node(p)),
                paths.iter().any(|p| pytest(p)),
            ) {
                (true, false) => command.extend(["node".into(), "--test".into()]),
                (false, true) => command.push("pytest".into()),
                (true, true) => bail!(
                    "found Node and pytest suites. Select one with -- node --test or -- pytest"
                ),
                (false, false) => {
                    bail!("no supported tests detected. Use --each GLOB -- program '{{file}}'")
                }
            }
        }
        let args: Vec<_> = command.iter().map(String::as_str).collect();
        let (kind, skip, detect): (&str, usize, fn(&str) -> bool) = match args.as_slice() {
            ["node", "--test", ..] => ("node", 2, node),
            ["pytest", ..] => ("pytest", 1, pytest),
            ["python" | "python3", "-m", "pytest", ..] => ("pytest", 3, pytest),
            _ => return Ok(single("unknown command, preserving one invocation")),
        };
        let mut flags = Vec::new();
        let mut selected = Vec::new();
        for &arg in &args[skip..] {
            if kind == "pytest"
                && matches!(
                    arg,
                    "-q" | "--quiet"
                        | "-v"
                        | "-vv"
                        | "-s"
                        | "--disable-warnings"
                        | "--no-header"
                        | "--no-summary"
                        | "--tb=short"
                        | "--tb=line"
                )
            {
                flags.push(arg.to_owned());
                continue;
            }
            let path = arg.strip_prefix("./").unwrap_or(arg).trim_end_matches('/');
            if arg.starts_with('-')
                || path.is_empty()
                || path.contains("::")
                || path.contains(['*', '?', '[', '{'])
            {
                return Ok(single(
                    "custom options or selectors, preserving one invocation",
                ));
            }
            if paths.binary_search_by(|p| p.as_str().cmp(path)).is_ok() {
                selected.push(path.to_owned());
            } else if kind == "pytest"
                && (path == "." || paths.iter().any(|p| p.starts_with(&format!("{path}/"))))
            {
                let prefix = format!("{path}/");
                let matches = paths
                    .iter()
                    .filter(|p| detect(p) && (path == "." || p.starts_with(&prefix)))
                    .cloned()
                    .collect::<Vec<_>>();
                if matches.is_empty() {
                    return Ok(single("no conventional files in a requested directory"));
                }
                selected.extend(matches);
            } else {
                return Ok(single("path outside the snapshot or custom selector"));
            }
        }
        if selected.is_empty() {
            selected = paths.iter().filter(|p| detect(p)).cloned().collect();
        }
        if selected.is_empty() {
            return Ok(single("no conventional test files found"));
        }
        if kind == "pytest" && custom_pytest(paths)? {
            return Ok(single(
                "custom pytest discovery settings, preserving one invocation",
            ));
        }
        selected.sort_unstable();
        if selected.windows(2).any(|w| w[0] == w[1]) {
            return Ok(single("overlapping selections, preserving one invocation"));
        }
        command.truncate(skip);
        command.extend(flags);
        command.push("{file}".into());
        Ok(Self {
            kind: kind.into(),
            files: selected,
            reason: "one isolated task per test file".into(),
            schedule: None,
            inventory,
        })
    }

    pub fn verify(&self, snapshot: &workspace::Snapshot) -> Result<()> {
        let paths = snapshot.manifest.files.keys().collect::<Vec<_>>();
        ensure!(
            workspace::hash(&serde_json::to_vec(&paths)?) == self.inventory,
            "input list changed during planning, try again"
        );
        Ok(())
    }

    pub fn arguments(&self, template: &[String], index: usize) -> Vec<String> {
        template
            .iter()
            .map(|arg| {
                if arg == "{file}" && !self.files.is_empty() {
                    format!("./{}", self.files[index])
                } else {
                    arg.clone()
                }
            })
            .collect()
    }
}

pub fn dispatch(home: &Path, options: Options, execute: bool, json: bool) -> Result<u8> {
    let mut job = options.job;
    ensure!(!job.empty, "automatic planning requires a Git workspace");
    let paths = workspace::paths(home, job.untracked)?;
    let mut plan = Plan::discover(&paths, &mut job.command, options.each.as_deref())?;
    let count = plan.files.len().max(1);
    ensure!(count <= 1_000_000, "maximum 1,000,000 tasks");
    let workers = options
        .workers
        .map(usize::from)
        .unwrap_or_else(|| {
            if job.boat {
                return 1;
            }
            thread::available_parallelism()
                .map_or(1, usize::from)
                .min(8)
        })
        .min(count);
    let schedule = timing::choose(home, &mut job, &plan, options.compare.as_deref(), workers)?;
    let workers = schedule.workers;
    let backend = &schedule.backend;
    if !execute {
        if json {
            println!(
                "{}",
                serde_json::json!({"kind":plan.kind,"command":job.command,"jobs":count,"workers":workers,"backend":backend,"pool":job.pool,"files":plan.files,"reason":plan.reason,"decision":schedule.decision,"estimates":schedule.estimates,"dispatch_order":schedule.order})
            );
        } else {
            println!(
                "{} · {backend} · {count} task(s) on {workers} worker(s)",
                plan.kind
            );
            println!("{} · {}", plan.reason, schedule.decision);
            for (i, file) in plan.files.iter().enumerate() {
                println!("{i:>4}  {file}")
            }
        }
        return Ok(0);
    }
    eprintln!("{} · {} · {}", plan.kind, plan.reason, schedule.decision);
    plan.schedule = Some(schedule);
    job.plan = Some(Box::new(plan));
    run::execute(home, job, Some(count), workers, json)
}
