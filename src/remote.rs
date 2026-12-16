use crate::{
    Job,
    process::{self, checked},
    workspace,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{fs, path::Path, process::Command, time::Duration};

#[derive(Clone)]
pub struct Remote {
    host: String,
    boat: bool,
    root: String,
    prepared: bool,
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

pub fn provision(from: Option<&str>, ttl: u64) -> Result<String> {
    let mut cmd = boat("new");
    cmd.args([
        "--no-env",
        "--no-snapshots",
        "--json",
        "--ttl",
        &ttl.to_string(),
    ]);
    if let Some(name) = from {
        cmd.arg("--from").arg(name);
    }
    let events = checked(&mut cmd)?;
    for line in events.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if event["event"] == "ready"
            && let Some(id) = event["id"].as_str()
        {
            ensure!(valid_host(id), "invalid sandbox ID");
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
    pub fn pool(host: &str, boat: bool, root: String) -> Result<Self> {
        ensure!(
            valid_host(host) && valid_host(&root),
            "invalid pool configuration"
        );
        Ok(Self {
            host: host.into(),
            boat,
            root,
            prepared: false,
            pooled: true,
        })
    }

    pub fn initialize(&self) -> Result<()> {
        checked(&mut self.exec(&format!("set -eu; command -v tar >/dev/null; command -v timeout >/dev/null; mkdir -m 700 {0}; mkdir -m 700 {0}/cache", self.root), 30))?;
        Ok(())
    }

    pub fn destroy(&self) -> Result<()> {
        if self.boat {
            checked(boat("stop").arg(&self.host))
                .with_context(|| format!("stop sandbox {} manually", self.host))?;
        } else {
            checked(&mut self.exec(&format!("rm -rf {}", self.root), 30))?;
        }
        Ok(())
    }

    pub fn for_run(&self, run: &Path, pass: usize) -> Self {
        let mut remote = self.clone();
        let id = run.file_name().unwrap().to_str().unwrap();
        remote.root = format!("{}/run-{id}-{pass}", self.root);
        remote
    }

    pub fn start(job: &Job, worker: usize, pass: usize, run: &Path, ttl: u64) -> Result<Self> {
        let host = if job.boat {
            provision(job.from.as_deref(), ttl)?
        } else {
            job.ssh[worker % job.ssh.len()].clone()
        };
        let id = run.file_name().unwrap().to_str().unwrap();
        let remote = Self {
            host,
            boat: job.boat,
            prepared: false,
            pooled: false,
            root: format!(".burst-{id}-{pass}-{worker}"),
        };
        if remote.boat {
            eprintln!("worker {worker}: {}", remote.host);
            if let Err(e) = fs::write(run.join(format!("worker-{pass}-{worker}")), &remote.host) {
                checked(boat("stop").arg(&remote.host))?;
                return Err(e.into());
            }
        }
        Ok(remote)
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
            let mut cmd = Command::new("ssh");
            cmd.args([
                "-oBatchMode=yes",
                "-oConnectTimeout=15",
                "-T",
                &self.host,
                script,
            ]);
            cmd
        }
    }

    fn scp(&self) -> Command {
        if self.boat {
            boat("scp")
        } else {
            let mut cmd = Command::new("scp");
            cmd.args(["-B", "-oConnectTimeout=15"]);
            cmd
        }
    }

    fn path(&self, file: &str) -> String {
        let prefix = if self.boat { "/home/user/" } else { "" };
        format!("{}:{prefix}{}/{file}", self.host, self.root)
    }

    pub fn prepare(&mut self, archive: Option<&Path>) -> Result<()> {
        checked(&mut self.exec(&format!("mkdir -m 700 {}", self.root), 30))?;
        self.prepared = true;
        if let Some(archive) = archive {
            checked(self.scp().arg(archive).arg(self.path("source.tar")))
                .context("uploading workspace")?;
        }
        Ok(())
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
mkdir work-{index}-{attempt} out-{index}-{attempt}
export BURST_INDEX={index} BURST_ATTEMPT={attempt} BURST_OUT=\"$PWD/out-{index}-{attempt}\"
if test -f source.tar; then tar -xf source.tar -C work-{index}-{attempt}; fi
code=0
(cd work-{index}-{attempt} && timeout -k 3 {timeout} {args}) || code=$?
tar -cf result-{index}-{attempt}.tar -C out-{index}-{attempt} .
rm -rf work-{index}-{attempt} out-{index}-{attempt}
exit \"$code\"",
            root = self.root,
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
        checked(self.scp().arg(self.path(&file)).arg(&archive))
            .with_context(|| format!("fetching results from {} after exit {code}", self.host))?;
        workspace::unpack(&archive, &task.dir.join("out"))?;
        fs::remove_file(archive)?;
        Ok(code)
    }

    pub fn finish(&self, run: &Path, worker: usize, pass: usize) -> Result<()> {
        if self.boat && !self.pooled {
            let usage = checked(boat("usage").args([&self.host, "--json"]));
            checked(boat("stop").arg(&self.host))
                .with_context(|| format!("stop sandbox {} manually", self.host))?;
            let cost = usage
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v["dollars"].as_f64());
            if let Some(cost) = cost {
                fs::write(run.join(format!("cost-{pass}-{worker}")), cost.to_string())?;
            } else {
                eprintln!("worker {worker}: Boat usage unavailable");
            }
        } else if self.prepared {
            checked(&mut self.exec(&format!("rm -rf {}", self.root), 30))?;
        }
        Ok(())
    }
}
