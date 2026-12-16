use crate::store;
use anyhow::{Context, Result, ensure};
use ignore::gitignore::GitignoreBuilder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufReader, BufWriter, ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub struct Fingerprint {
    pub size: u64,
    mode: u32,
    #[serde(flatten)]
    digest: FileDigest,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum FileDigest {
    Blake3(String),
    Sha256(String),
}

#[derive(Serialize, Deserialize)]
pub struct Manifest {
    pub digest: String,
    pub files: BTreeMap<String, Fingerprint>,
}

pub struct Snapshot {
    pub archive: PathBuf,
    pub manifest: Manifest,
}

struct Input {
    file: File,
    hash: blake3::Hasher,
    legacy: Option<Sha256>,
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(buf)?;
        if let Some(sha) = &mut self.legacy {
            sha.update(&buf[..n]);
        } else {
            self.hash.update(&buf[..n]);
        }
        Ok(n)
    }
}

pub fn paths(home: &Path, untracked: bool) -> Result<Vec<String>> {
    let root = std::env::current_dir()?;
    ensure!(
        !root.starts_with(home),
        "keep your project outside BURST_HOME"
    );
    let mut ignored = GitignoreBuilder::new(&root);
    if Path::new(".burstignore").try_exists()?
        && let Some(e) = ignored.add(".burstignore")
    {
        return Err(e.into());
    }
    let ignored = ignored.build()?;
    let mut git = Command::new("git");
    git.args(["ls-files", "--cached", "--deduplicate", "-z"]);
    if untracked {
        git.args(["--others", "--exclude-standard"]);
    }
    let output = git.output().context("listing Git workspace")?;
    ensure!(
        output.status.success(),
        "run from a Git working tree or pass --empty"
    );

    let mut paths = Vec::new();
    for name in std::str::from_utf8(&output.stdout)
        .context("snapshot paths must be UTF-8")?
        .split_terminator('\0')
    {
        let path = Path::new(name);
        if root.join(path).starts_with(home)
            || ignored.matched_path_or_any_parents(path, false).is_ignore()
        {
            continue;
        }
        let metadata = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        ensure!(
            metadata.is_file() && path.canonicalize()? == root.join(path),
            "unsupported symlink or submodule: {name}"
        );
        paths.push(name.to_owned());
    }
    paths.sort_unstable();
    paths.dedup();
    Ok(paths)
}

fn capture(
    home: &Path,
    untracked: bool,
    mut archive: Option<&mut tar::Builder<BufWriter<File>>>,
    previous: Option<&Manifest>,
) -> Result<Manifest> {
    let mut files = BTreeMap::new();
    for name in paths(home, untracked)? {
        let fingerprint = fingerprint(
            Path::new(&name),
            archive.as_deref_mut(),
            previous.and_then(|m| m.files.get(&name)),
        )?;
        files.insert(name, fingerprint);
    }
    let digest = hash(&serde_json::to_vec(&files)?);
    Ok(Manifest { digest, files })
}

pub fn fingerprint(
    path: &Path,
    archive: Option<&mut tar::Builder<BufWriter<File>>>,
    previous: Option<&Fingerprint>,
) -> Result<Fingerprint> {
    let file = File::options()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let before = file.metadata()?;
    ensure!(
        before.is_file(),
        "expected a regular file: {}",
        path.display()
    );
    let size = before.len();
    let mode = before.mode() & 0o777;
    let mut input = Input {
        file,
        hash: blake3::Hasher::new(),
        legacy: previous
            .filter(|f| matches!(f.digest, FileDigest::Sha256(_)))
            .map(|_| Sha256::new()),
    };
    if let Some(builder) = archive {
        let mut header = tar::Header::new_gnu();
        header.set_size(size);
        header.set_mode(mode);
        header.set_mtime(before.mtime().max(0) as u64);
        builder.append_data(&mut header, path, &mut input)?;
    } else {
        io::copy(&mut input, &mut io::sink())?;
    }
    let after = input.file.metadata()?;
    ensure!(
        (before.ctime(), before.ctime_nsec(), size)
            == (after.ctime(), after.ctime_nsec(), after.len()),
        "{} changed while reading it, try again",
        path.display()
    );
    let digest = match input.legacy {
        Some(sha) => FileDigest::Sha256(format!("{:x}", sha.finalize())),
        None => FileDigest::Blake3(input.hash.finalize().to_string()),
    };
    Ok(Fingerprint { size, mode, digest })
}

pub fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn snapshot(home: &Path, temp: &Path, untracked: bool) -> Result<Snapshot> {
    let archive = temp.join("source.tar");
    let mut builder = tar::Builder::new(BufWriter::new(File::create(&archive)?));
    let manifest = capture(home, untracked, Some(&mut builder), None)?;
    builder.into_inner()?.flush()?;
    Ok(Snapshot { archive, manifest })
}

pub fn list(home: &Path, untracked: bool, json: bool) -> Result<()> {
    let manifest = capture(home, untracked, None, None)?;
    if json {
        println!("{}", serde_json::to_string(&manifest)?);
    } else {
        for name in manifest.files.keys() {
            println!("{name}")
        }
        eprintln!("{} files · {}", manifest.files.len(), manifest.digest);
    }
    Ok(())
}

pub fn verify(home: &Path, id: &str, json: bool) -> Result<u8> {
    let dir = store::run_dir(home, id)?;
    let expected: Manifest =
        store::read(&dir.join("input.json")).context("run has no workspace snapshot")?;
    let current = capture(home, dir.join("untracked").exists(), None, Some(&expected))?;
    let mut changed = Vec::new();
    for (name, f) in &expected.files {
        if current.files.get(name) != Some(f) {
            changed.push(name)
        }
    }
    changed.extend(
        current
            .files
            .keys()
            .filter(|name| !expected.files.contains_key(*name)),
    );
    let matches = changed.is_empty();
    if json {
        println!(
            "{}",
            serde_json::json!({"matches":matches,"expected":expected.digest,"current":current.digest,"changed":changed})
        );
    } else if matches {
        println!("workspace matches {id}");
    } else {
        eprintln!("workspace differs from {id}");
        for name in changed {
            println!("{name}")
        }
    }
    Ok(u8::from(!matches))
}

pub fn unpack(archive: &Path, dir: &Path) -> Result<()> {
    let mut tar = tar::Archive::new(BufReader::new(File::open(archive)?));
    for entry in tar.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        ensure!(
            kind.is_file() || kind.is_dir(),
            "only regular files and directories are supported"
        );
        ensure!(
            entry.path()?.components().all(|c| matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )),
            "invalid archive path"
        );
        ensure!(entry.unpack_in(dir)?, "invalid archive path");
    }
    Ok(())
}
