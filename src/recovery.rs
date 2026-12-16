use crate::{
    Job, store,
    workspace::{Manifest, Snapshot},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

#[derive(Serialize, Deserialize)]
pub struct Recipe {
    pub job: Job,
    pub map: bool,
    archive_hash: Option<String>,
}

fn checksum(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

impl Recipe {
    pub fn save(dir: &Path, job: Job, map: bool, snapshot: Option<&Snapshot>) -> Result<Self> {
        let mut recipe = Recipe {
            job,
            map,
            archive_hash: None,
        };
        if recipe.job.resumable {
            if let Some(input) = snapshot {
                recipe.archive_hash = Some(checksum(&input.archive)?);
            }
            store::save(&dir.join("recipe.json"), &recipe)?;
        }
        Ok(recipe)
    }

    pub fn load(dir: &Path) -> Result<(Self, Option<Snapshot>)> {
        let recipe: Self = store::read(&dir.join("recipe.json"))
            .context("run was not started with --resumable")?;
        ensure!(
            recipe.job.resumable && !recipe.job.command.is_empty(),
            "invalid saved command"
        );
        let snapshot = if !recipe.job.empty {
            let archive = dir.join("source.tar");
            let manifest: Manifest = store::read(&dir.join("input.json"))?;
            let digest = checksum(&archive)?;
            ensure!(
                recipe.archive_hash.as_ref() == Some(&digest),
                "saved snapshot is damaged"
            );
            Some(Snapshot { archive, manifest })
        } else {
            None
        };
        Ok((recipe, snapshot))
    }
}

fn output_digest(dir: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(path) = stack.pop() {
        let meta = path.symlink_metadata()?;
        let name = path.strip_prefix(dir)?.as_os_str().as_encoded_bytes();
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name);
        hash.update(meta.mode().to_le_bytes());
        if meta.is_dir() {
            let mut entries = fs::read_dir(path)?
                .map(|e| e.map(|e| e.path()))
                .collect::<io::Result<Vec<_>>>()?;
            entries.sort_unstable();
            stack.extend(entries);
        } else {
            ensure!(meta.is_file(), "resumable tasks must produce regular files");
            hash.update(checksum(&path)?);
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub fn reusable(dir: &Path) -> bool {
    fs::read_to_string(dir.join("exit")).is_ok_and(|s| s == "0")
        && if dir.join("artifacts.json").exists() {
            crate::artifact::intact(dir)
        } else {
            fs::read_to_string(dir.join("output.sha256")).is_ok_and(|expected| {
                output_digest(&dir.join("out")).is_ok_and(|digest| digest == expected)
            })
        }
}

pub fn next_attempt(run: &Path, index: usize, dir: &Path) -> Result<u32> {
    let root = run.join("attempts").join(index.to_string());
    let mut next = 1;
    if root.try_exists()? {
        for entry in fs::read_dir(&root)? {
            let number = entry?.file_name().to_string_lossy().parse::<u32>()?;
            next = next.max(number + 1);
        }
    }
    if dir.try_exists()? {
        fs::create_dir_all(&root)?;
        fs::rename(dir, root.join(next.to_string()))?;
        next += 1;
    }
    Ok(next)
}
