mod sync;
use crate::{
    Job,
    budget::Ticket,
    process::{self, checked},
    workspace,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
pub use sync::Transfer;

#[derive(Clone)]
pub struct Remote {
    host: String,
    boat: bool,
    ticket: Option<Ticket>,
    root: String,
    socket_dir: PathBuf,
    prepared: bool,
    cached_source: bool,
    pooled: bool,
}

fn quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\"'\"'"))
}

fn boat(action: &str) -> Command {
    let mut cmd = Command::new("boat");
    cmd.args(["--no-update", action]);
    cmd
}

pub fn provision(from: Option<&str>, ttl: u64, ticket: &Ticket) -> Result<String> {
    let mut cmd = boat("new");
    cmd.args([
        "--no-env",
        "--no-snapshots",
        "--json",
        "--ttl",
        &ttl.to_string(),
    ]);
    cmd.arg("--label").arg(ticket.label());
    if let Some(name) = from {
        cmd.arg("--from").arg(name);
    }
    let events = checked(&mut cmd, 180, None).with_context(|| {
        format!(
            "launch outcome unknown, check boat list --label {}",
            ticket.label()
        )
    })?;
    for line in events.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if event["event"] == "ready"
            && let Some(id) = event["id"].as_str()
        {
            ensure!(valid_host(id), "invalid sandbox ID");
            if let Err(e) = ticket.bind(id) {
                checked(boat("stop").arg(id), 60, None)
                    .with_context(|| format!("stop sandbox {id} manually"))?;
                return Err(e);
            }
            return Ok(id.into());
        }
    }
    bail!("Boat returned no ready sandbox; check boat list")
}

pub fn valid_host(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"@._-".contains(&c))
}

impl Remote {
    pub fn pool(
        host: &str,
        boat: bool,
        root: String,
        socket_dir: PathBuf,
        ticket: Option<Ticket>,
    ) -> Result<Self> {
        ensure!(
            valid_host(host) && valid_host(&root),
            "invalid pool configuration"
        );
        Ok(Self {
            host: host.into(),
            ticket,
            socket_dir,
            boat,
            root,
            prepared: false,
            cached_source: false,
            pooled: true,
        })
    }

    pub fn initialize(&self) -> Result<()> {
        checked(&mut self.exec(&format!("set -eu; command -v tar >/dev/null; command -v timeout >/dev/null; mkdir -m 700 {0}; mkdir -m 700 {0}/cache", self.root), 30),45,None)?;
        Ok(())
    }

    fn stop(&self) -> Result<Option<f64>> {
        let usage = checked(boat("usage").args([&self.host, "--json"]), 20, None);
        checked(boat("stop").arg(&self.host), 60, None)
            .with_context(|| format!("stop sandbox {} manually", self.host))?;
        let cost = usage
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v["dollars"].as_f64())
            .filter(|v| v.is_finite() && *v >= 0.);
        if let Some(ticket) = &self.ticket {
            ticket.finish(cost)?;
        }
        Ok(cost)
    }

    pub fn confirmed_stopped(&self) -> Result<()> {
        if let Some(ticket) = &self.ticket {
            ticket.confirmed_stopped()?
        }
        Ok(())
    }

    pub fn destroy(&self) -> Result<()> {
        if self.boat {
            self.stop()?;
        } else {
            checked(
                &mut self.exec(&format!("rm -rf {}", self.root), 30),
                45,
                None,
            )?;
            self.disconnect();
        }
        Ok(())
    }

    pub fn for_run(&self, run: &Path, pass: usize) -> Self {
        let mut remote = self.clone();
        let id = run.file_name().unwrap().to_str().unwrap();
        remote.root = format!("{}/run-{id}-{pass}", self.root);
        remote
    }

    pub fn start(
        job: &Job,
        worker: usize,
        pass: usize,
        run: &Path,
        ttl: u64,
        ticket: Option<Ticket>,
    ) -> Result<Self> {
        let host = if job.boat {
            provision(
                job.from.as_deref(),
                ttl,
                ticket.as_ref().context("missing launch reservation")?,
            )?
        } else {
            job.ssh[worker % job.ssh.len()].clone()
        };
        let id = run.file_name().unwrap().to_str().unwrap();
        let socket_dir = run.join(format!("ssh-{pass}-{worker}"));
        if !job.boat {
            crate::store::private_dir(&socket_dir)?;
        }
        let remote = Self {
            ticket,
            socket_dir,
            host,
            boat: job.boat,
            prepared: false,
            cached_source: false,
            pooled: false,
            root: format!(".burst-{id}-{pass}-{worker}"),
        };
        if remote.boat {
            eprintln!("worker {worker}: {}", remote.host);
            if let Err(e) = fs::write(run.join(format!("worker-{pass}-{worker}")), &remote.host) {
                remote.stop()?;
                return Err(e.into());
            }
        }
        Ok(remote)
    }

    fn ssh(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command.args([
            "-oBatchMode=yes",
            "-oConnectTimeout=15",
            "-oServerAliveInterval=15",
            "-oServerAliveCountMax=3",
        ]);
        if std::env::var_os("BURST_NO_MUX").is_none() {
            // Relative to a private slot directory so even a long BURST_HOME fits Unix socket limits.
            command.current_dir(&self.socket_dir).args([
                "-oControlMaster=auto",
                "-oControlPersist=60s",
                "-oControlPath=./burst-%C",
            ]);
        }
        command
    }

    fn disconnect(&self) {
        if std::env::var_os("BURST_NO_MUX").is_none() {
            let _ = checked(
                Command::new("ssh").current_dir(&self.socket_dir).args([
                    "-oControlPath=./burst-%C",
                    "-O",
                    "exit",
                    &self.host,
                ]),
                5,
                None,
            );
        }
    }

    fn exec(&self, script: &str, timeout: u64) -> Command {
        if self.boat {
            let mut cmd = boat("exec");
            let script = format!("cd /home/user || exit 1\n{script}");
            cmd.args([
                "--stream",
                "--timeout",
                &timeout.to_string(),
                &self.host,
                &script,
            ]);
            cmd
        } else {
            let mut cmd = self.ssh("ssh");
            cmd.args(["-T", &self.host, script]);
            cmd
        }
    }

    fn scp(&self) -> Command {
        if self.boat {
            boat("scp")
        } else {
            self.ssh("scp")
        }
    }

    fn path(&self, file: &str) -> String {
        let prefix = if self.boat { "/home/user/" } else { "" };
        format!("{}:{prefix}{}/{file}", self.host, self.root)
    }

    pub fn task(&self, task: &crate::task::Task) -> Result<u8> {
        let args = task
            .args
            .iter()
            .map(|a| quote(a))
            .collect::<Vec<_>>()
            .join(" ");
        let index = task.index;
        let attempt = task.attempt;
        let timeout = task.timeout;
        let script = format!(
            "set -eu
cd {root}
{cache}
mkdir work-{index}-{attempt} result-{index}-{attempt}
mkdir result-{index}-{attempt}/out
export BURST_INDEX={index} BURST_ATTEMPT={attempt} BURST_OUT=\"$PWD/result-{index}-{attempt}/out\"
if {cached_source}; then
    cp -a ../source/. work-{index}-{attempt}/
elif test -f source.tar; then
    tar -xf source.tar -C work-{index}-{attempt}
fi
code=0
(cd work-{index}-{attempt} && timeout -k 3 {timeout} {args}) || code=$?
printf '%s' \"$code\" > result-{index}-{attempt}/exit
tar -cf result-{index}-{attempt}.tar -C result-{index}-{attempt} out exit
rm -rf work-{index}-{attempt} result-{index}-{attempt}",
            root = self.root,
            cached_source = self.cached_source,
            cache = if self.pooled {
                r#"export BURST_CACHE="$PWD/../cache""#
            } else {
                "unset BURST_CACHE"
            }
        );
        let mut cmd = self.exec(&script, timeout + 60);
        let code = process::task(
            &mut cmd,
            task.run,
            task.dir,
            Duration::from_secs(timeout + 75),
            task.stream,
        )?;
        if process::cancelled(task.run) {
            return Ok(130);
        }
        let file = format!("result-{index}-{attempt}.tar");
        let archive = task.dir.join(&file);
        let download = || {
            checked(
                self.scp().arg(self.path(&file)).arg(&archive),
                600,
                Some(task.run),
            )
        };
        if let Err(first) = download() {
            if process::cancelled(task.run) {
                return Ok(130);
            }
            std::thread::sleep(Duration::from_millis(100));
            download().with_context(|| {
                format!(
                    "fetching results from {} after exit {code}. First transfer failed: {first:#}",
                    self.host
                )
            })?;
        }
        let staging = tempfile::tempdir_in(task.dir)?;
        workspace::unpack(&archive, staging.path())?;
        let result = fs::read_to_string(staging.path().join("exit"))?
            .parse::<u8>()
            .context("invalid remote exit status")?;
        fs::rename(staging.path().join("out"), task.dir.join("out"))?;
        fs::remove_file(archive)?;
        Ok(result)
    }

    pub fn finish(&self, run: &Path, worker: usize, pass: usize) -> Result<()> {
        if self.boat && !self.pooled {
            let cost = self.stop()?;
            if let Some(cost) = cost {
                fs::write(run.join(format!("cost-{pass}-{worker}")), cost.to_string())?;
            } else {
                eprintln!("worker {worker}: Boat usage unavailable");
            }
        } else {
            let result = if self.prepared {
                checked(
                    &mut self.exec(&format!("rm -rf {}", self.root), 30),
                    45,
                    None,
                )
            } else {
                Ok(String::new())
            };
            if !self.pooled {
                self.disconnect();
            }
            result?;
        }
        Ok(())
    }
}
