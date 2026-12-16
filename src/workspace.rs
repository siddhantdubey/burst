use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{BufReader, BufWriter, ErrorKind, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};

pub fn snapshot(temp: &Path, untracked: bool) -> Result<PathBuf> {
    let root = std::env::current_dir()?;
    let mut git = Command::new("git");
    git.args(["ls-files", "--cached", "--deduplicate", "-z"]);
    if untracked {
        git.args(["--others", "--exclude-standard"]);
    }
    let files = git.output().context("listing Git workspace")?;
    ensure!(
        files.status.success(),
        "run from a Git working tree or pass --empty"
    );

    let archive = temp.join("source.tar");
    let mut builder = tar::Builder::new(BufWriter::new(File::create(&archive)?));
    for bytes in files.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let file = Path::new(OsStr::from_bytes(bytes));
        let metadata = match fs::symlink_metadata(file) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        ensure!(
            metadata.is_file() && file.canonicalize()? == root.join(file),
            "unsupported symlink or submodule: {}",
            file.display()
        );
        builder.append_file(file, &mut File::open(file)?)?;
    }
    builder.into_inner()?.flush()?;
    Ok(archive)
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
        ensure!(entry.unpack_in(dir)?, "invalid archive path");
    }
    Ok(())
}
