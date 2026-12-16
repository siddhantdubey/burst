use crate::store;
use anyhow::{Context, Result, ensure};
use clap::{Subcommand, ValueEnum};
use std::{env, fs, io::Write, path::PathBuf};

const SKILL: &str = include_str!("../skills/burst/SKILL.md");

#[derive(Subcommand)]
pub enum Action {
    /// Print the embedded instructions
    Show,
    /// Install the skill without overwriting an existing customization
    Install {
        agent: Agent,
        /// Install under the current directory instead of the home directory
        #[arg(long)]
        project: bool,
        /// Only check whether the installed file matches this binary
        #[arg(long)]
        check: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Agent {
    Codex,
    Claude,
}

pub fn dispatch(action: Action, json: bool) -> Result<u8> {
    let Action::Install {
        agent,
        project,
        check,
    } = action
    else {
        if json {
            println!("{}", serde_json::json!({"content":SKILL}));
        } else {
            print!("{SKILL}")
        }
        return Ok(0);
    };
    let root = if project {
        env::current_dir()?
    } else {
        PathBuf::from(env::var_os("HOME").context("set HOME")?)
    };
    let mut dir = root.canonicalize()?;
    let folder = match agent {
        Agent::Codex => ".agents",
        Agent::Claude => ".claude",
    };
    for component in [folder, "skills", "burst"] {
        dir.push(component);
        ensure!(!dir.is_symlink(), "refusing symlink {}", dir.display());
    }
    let path = dir.join("SKILL.md");
    ensure!(!path.is_symlink(), "refusing symlink {}", path.display());
    let exists = path.try_exists()?;
    let mut state = if !exists {
        "missing"
    } else if fs::read(&path)? == SKILL.as_bytes() {
        "current"
    } else {
        "modified"
    };
    if !check {
        ensure!(
            state != "modified",
            "{} already exists and differs. Compare it with burst skill show",
            path.display()
        );
        if !exists {
            store::private_dir(&dir)?;
            let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
            temp.write_all(SKILL.as_bytes())?;
            temp.persist_noclobber(&path)?;
            state = "installed";
        }
    }
    if json {
        println!("{}", serde_json::json!({"path":path,"state":state}));
    } else {
        println!("{state}  {}", path.display())
    }
    Ok(u8::from(check && state != "current"))
}
