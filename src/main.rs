mod artifact;
mod background;
mod budget;
mod history;
mod plan;
mod pool;
mod process;
mod recovery;
mod remote;
mod run;
mod skill;
mod store;
mod task;
mod timing;
mod workspace;

use anyhow::{Result, ensure};
use clap::{Args, Parser, Subcommand};
use std::{num::NonZeroUsize, process::ExitCode};

#[derive(Parser)]
#[command(version, about = "Run commands on local, SSH or Boat workers")]
struct Cli {
    #[arg(long, global = true, help = "Emit machine-readable results on stdout")]
    json: bool,
    #[arg(long, hide = true)]
    driver: bool,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Discover independent tasks without running project code or contacting workers
    Plan(plan::Options),
    /// Run discovered tests or one command per matching file
    Auto(plan::Options),
    /// Inspect or install the Codex and Claude Code skill
    #[command(subcommand)]
    Skill(skill::Action),
    /// Set shared limits on paid Boat workers
    #[command(subcommand)]
    Budget(budget::Action),
    /// Manage named workers and their caches
    #[command(subcommand)]
    Pool(pool::Action),
    /// Execute one command
    Run(Job),
    /// Run indexed tasks in isolated working directories
    Map {
        #[arg(short, long, help = "Task count (defaults to worker count)")]
        jobs: Option<NonZeroUsize>,
        #[arg(short, long, default_value = "2", help = "Maximum concurrent workers")]
        workers: NonZeroUsize,
        #[command(flatten)]
        job: Job,
    },
    /// Retry failed, unfinished or damaged tasks from an original snapshot
    Resume { id: String },
    /// Preview the files an isolated task would receive
    Files {
        #[arg(long)]
        untracked: bool,
    },
    /// Check the current workspace against the inputs of a previous run
    Verify { id: String },
    /// Show this user's recent runs, or details for one run
    Status { id: Option<String> },
    /// Read the tail of one task's stdout and stderr
    Logs {
        id: String,
        #[arg(default_value_t = 0)]
        index: usize,
        #[arg(long, default_value_t = 16384, help = "Maximum bytes per stream")]
        bytes: u64,
    },
    /// Wait for the run and return its exit code
    Wait {
        id: String,
        /// Stop waiting after this many seconds without stopping the run
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// Request cancellation of a running batch
    Stop { id: String },
    /// List collected files and optionally recheck their contents
    Artifacts {
        id: String,
        index: Option<usize>,
        #[arg(long)]
        verify: bool,
    },
    /// Print the directory containing per-task outputs
    Collect { id: String },
    /// Show reported Boat usage for a run
    Costs { id: String },
}

#[derive(Args, serde::Serialize, serde::Deserialize)]
struct Job {
    /// Lease workers from a named pool
    #[arg(long, conflicts_with_all=["boat","ssh"])]
    #[serde(default)]
    pool: Option<String>,
    /// Run on an SSH host (repeat to assign workers round-robin)
    #[arg(long, conflicts_with = "boat")]
    ssh: Vec<String>,
    /// Provision temporary Boat sandboxes
    #[arg(long)]
    boat: bool,
    /// Override the requested Boat lifetime in seconds
    #[arg(long,requires="boat",value_parser=clap::value_parser!(u64).range(60..=86400))]
    ttl: Option<u64>,
    /// Start Boat workers from a saved snapshot
    #[arg(long, requires = "boat")]
    from: Option<String>,
    /// Include untracked, non-ignored files in snapshots
    #[arg(long, conflicts_with = "empty")]
    untracked: bool,
    /// Start with an empty workspace, without Git or uploads
    #[arg(long)]
    empty: bool,
    /// Require this regular file under BURST_OUT on success. Repeat for multiple files.
    #[arg(long,value_name="PATH",value_parser=artifact::validate)]
    #[serde(default)]
    expect: Vec<String>,
    /// Seconds allowed per task
    #[arg(long, default_value="900", value_parser=clap::value_parser!(u32).range(1..=86400))]
    timeout: u32,
    /// Return a run ID and keep working in the background
    #[arg(long)]
    detach: bool,
    /// Keep argv and a private snapshot for replay. Always run isolated.
    #[arg(long)]
    resumable: bool,
    /// Run the first task successfully before starting more workers
    #[arg(long)]
    canary: bool,
    /// Stop scheduling new tasks on the first permanent failure
    #[arg(long)]
    fail_fast: bool,
    /// Extra attempts for idempotent tasks, off by default
    #[arg(long, default_value_t=0, value_parser=clap::value_parser!(u8).range(0..=10))]
    retries: u8,
    /// Retry only these exit codes (75 means temporary failure)
    #[arg(long, value_delimiter=',', default_value="75", value_parser=clap::value_parser!(u8).range(1..))]
    retry_on: Vec<u8>,
    /// Also retry remote execution or transfer errors. The command may already have run.
    #[arg(long, requires = "retries")]
    retry_transport: bool,
    #[arg(skip)]
    plan: Option<Box<plan::Plan>>,
    /// Program and arguments. Map replaces {i} with the zero-based index.
    #[arg(last = true)]
    command: Vec<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("burst: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(cli: Cli) -> Result<u8> {
    use Action::*;
    if let Skill(action) = cli.command {
        return skill::dispatch(action, cli.json);
    }
    let home = store::home()?;
    if matches!(&cli.command, Run(job) | Map{job, ..} | Auto(plan::Options{job,..}) if job.detach) {
        if !cli.driver {
            return background::spawn(&home, cli.json);
        }
        nix::unistd::setsid()?;
    }
    match cli.command {
        Artifacts { id, index, verify } => artifact::show(&home, &id, index, verify, cli.json),
        Plan(options) => plan::dispatch(&home, options, false, cli.json),
        Auto(options) => plan::dispatch(&home, options, true, cli.json),
        Budget(action) => budget::dispatch(&home, action, cli.json),
        Pool(action) => pool::dispatch(&home, action, cli.json),
        Wait { id, timeout } => background::wait(&home, &id, timeout, cli.json),
        Files { untracked } => {
            workspace::list(&home, untracked, cli.json)?;
            Ok(0)
        }
        Verify { id } => workspace::verify(&home, &id, cli.json),
        Resume { id } => run::resume(&home, &id, cli.json),
        Run(job) => run::execute(&home, job, None, 1, cli.json),
        Map { jobs, workers, job } => {
            let count = jobs.unwrap_or(workers).get();
            ensure!(count <= 1_000_000, "maximum 1,000,000 tasks");
            let workers = workers.get().min(count);
            ensure!(workers <= 256, "maximum 256 workers");
            run::execute(&home, job, Some(count), workers, cli.json)
        }
        cmd => {
            history::inspect(&home, cmd, cli.json)?;
            Ok(0)
        }
    }
}
