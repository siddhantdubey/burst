use super::Remote;
use crate::{
    process::checked,
    store,
    workspace::{self, Manifest, Snapshot},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Write},
    path::{Component, Path},
};

#[derive(Serialize, Deserialize)]
pub struct Transfer {
    pub kind: String,
    pub bytes: u64,
    pub files: usize,
    pub removed: usize,
}

// Build the update from the sealed snapshot. The caller may already be editing the checkout.
fn delta(input: &Snapshot, old: &Manifest, dest: &Path) -> Result<Transfer> {
    let mut builder = tar::Builder::new(BufWriter::new(File::create(dest)?));
    let mut remove = Vec::new();
    let mut removed = 0;
    for (name, previous) in &old.files {
        if input.manifest.files.get(name) != Some(previous) {
            ensure!(
                Path::new(name)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_))),
                "invalid cached path"
            );
            remove.extend_from_slice(b"./");
            remove.extend_from_slice(name.as_bytes());
            remove.push(0);
            removed += usize::from(!input.manifest.files.contains_key(name));
        }
    }
    let mut header = tar::Header::new_gnu();
    header.set_size(remove.len() as u64);
    header.set_mode(0o600);
    builder.append_data(&mut header, "remove", &remove[..])?;
    let mut source = tar::Archive::new(BufReader::new(File::open(&input.archive)?));
    let mut files = 0;
    for entry in source.entries_with_seek()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let name = path.to_str().context("invalid snapshot path")?;
        if old.files.get(name) != input.manifest.files.get(name) {
            let mut header = entry.header().clone();
            builder.append_data(&mut header, Path::new("add").join(path), &mut entry)?;
            files += 1;
        }
    }
    let mut file = builder.into_inner()?;
    file.flush()?;
    Ok(Transfer {
        kind: "delta".into(),
        bytes: file.get_ref().metadata()?.len(),
        files,
        removed,
    })
}

const APPLY: &str = r#"tar -xf update.tar
if test -s remove; then
    (cd ../source && xargs -0 rm -f --) < remove
    find ../source -mindepth 1 -type d -empty -delete
fi
if test -d add; then cp -a add/. ../source/; fi"#;

const REPLACE: &str = r#"rm -rf ../source
mkdir -m 700 ../source
tar -xf update.tar -C ../source"#;

impl Remote {
    pub fn prepare(
        &mut self,
        input: Option<&Snapshot>,
        slot: Option<&Path>,
        run: &Path,
    ) -> Result<Option<Transfer>> {
        let mut init = format!("set -eu; mkdir -m 700 {0}; cd {0}", self.root);
        if self.pooled && input.is_some() {
            init.push_str("; if test -d ../source && test -f ../digest; then cat ../digest; fi");
        }
        let marker = checked(&mut self.exec(&init, 30), 45, Some(run))?;
        self.prepared = true;
        let Some(input) = input else { return Ok(None) };
        let full = Transfer {
            kind: "full".into(),
            bytes: input.archive.metadata()?.len(),
            files: input.manifest.files.len(),
            removed: 0,
        };
        let Some(dir) = slot else {
            self.upload(&input.archive, "source.tar", run)?;
            return Ok(Some(full));
        };
        self.cached_source = true;
        let manifest = dir.join("manifest.json");
        let digest = &input.manifest.digest;
        ensure!(
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid input fingerprint"
        );
        if marker.trim() == digest {
            return Ok(Some(Transfer {
                kind: "hit".into(),
                bytes: 0,
                files: 0,
                removed: 0,
            }));
        }
        let temp = store::private_temp()?;
        let patch = temp.path().join("update.tar");
        let mut transfer = full;
        if !marker.is_empty()
            && let Ok(old) = store::read::<Manifest>(&manifest)
            && marker.trim() == old.digest
            && old.digest == workspace::hash(&serde_json::to_vec(&old.files)?)
        {
            let update = delta(input, &old, &patch)?;
            if update.bytes < transfer.bytes {
                transfer = update
            }
        }
        let (file, apply) = if transfer.kind == "delta" {
            (&patch, APPLY)
        } else {
            (&input.archive, REPLACE)
        };
        self.upload(file, "update.tar", run)?;
        // Clear the marker first. A failed apply always forces a complete refresh.
        let script = format!(
            "set -eu\ncd {}\nrm -f ../digest\n{apply}\nprintf '%s' {digest} > digest\nmv digest ../digest",
            self.root
        );
        checked(&mut self.exec(&script, 300), 315, Some(run))
            .context("updating worker snapshot")?;
        store::save(&manifest, &input.manifest)?;
        Ok(Some(transfer))
    }

    fn upload(&self, path: &Path, name: &str, run: &Path) -> Result<()> {
        checked(self.scp().arg(path).arg(self.path(name)), 600, Some(run))
            .context("uploading workspace")?;
        Ok(())
    }
}
