use crate::{Job, artifact, process, recovery, remote::Remote, store, workspace};
use anyhow::Result;
use std::{
    fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

pub struct Task<'a> {
    pub index: usize,
    pub attempt: u32,
    pub args: Vec<String>,
    pub run: &'a Path,
    pub dir: &'a Path,
    pub timeout: u64,
    pub stream: bool,
    pub cache: Option<&'a Path>,
}

impl Task<'_> {
    fn local(&self, isolated: bool, archive: Option<&Path>) -> Result<u8> {
        let mut cmd = Command::new(&self.args[0]);
        cmd.args(&self.args[1..])
            .env("BURST_INDEX", self.index.to_string())
            .env("BURST_ATTEMPT", self.attempt.to_string())
            .env("BURST_OUT", self.dir.join("out"));
        if let Some(slot) = self.cache {
            cmd.env("BURST_CACHE", slot.join("cache"));
        } else {
            cmd.env_remove("BURST_CACHE");
        }
        let work = isolated.then(store::private_temp).transpose()?;
        if let Some(work) = &work {
            if let Some(file) = archive {
                workspace::unpack(file, work.path())?;
            }
            cmd.current_dir(work.path());
        }
        process::task(
            &mut cmd,
            self.run,
            self.dir,
            Duration::from_secs(self.timeout),
            self.stream,
        )
    }

    pub fn execute(
        &mut self,
        job: &Job,
        isolated: bool,
        archive: Option<&Path>,
        remote: Option<&Remote>,
    ) -> Result<u8> {
        let start = Instant::now();
        let first = self.attempt;
        let last = first + u32::from(job.retries);
        loop {
            fs::create_dir_all(self.dir.join("out"))?;
            let mut result = match remote {
                Some(host) => host.task(self),
                None => self.local(isolated, archive),
            };
            if let Err(e) = artifact::record(self.dir, &job.expect, self.index)
                && matches!(result, Ok(0))
            {
                fs::write(self.dir.join("error"), format!("{e:#}"))?;
                eprintln!("task {}: {e:#}", self.index);
                result = Ok(65);
            }
            if let Err(e) = &result {
                fs::write(self.dir.join("error"), format!("{e:#}"))?;
            }
            let code = result.as_ref().copied().unwrap_or(1);
            let retry = match &result {
                Ok(0) => false,
                Ok(code) => job.retry_on.contains(code),
                Err(_) => job.retry_transport && remote.is_some(),
            };
            let meta = serde_json::json!({"attempt":self.attempt,"elapsed_ms":start.elapsed().as_millis(),"exit":code});
            store::save(&self.dir.join("result.json"), &meta)?;
            if !retry || self.attempt >= last || process::cancelled(self.run) {
                store::write(&self.dir.join("exit"), code.to_string())?;
                return result;
            }
            eprintln!(
                "task {}: retrying after attempt {}",
                self.index, self.attempt
            );
            let backoff = Duration::from_millis(100 << (self.attempt - first).min(5));
            let wait = Instant::now();
            while wait.elapsed() < backoff {
                if process::cancelled(self.run) {
                    return Ok(130);
                }
                thread::sleep(Duration::from_millis(20));
            }
            self.attempt = recovery::next_attempt(self.run, self.index, self.dir)?;
        }
    }
}
