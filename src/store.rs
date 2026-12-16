use anyhow::{Context, Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    env,
    fs::{self, File},
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

pub fn private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .with_context(|| format!("creating {}", path.display()))
}

pub fn home() -> Result<PathBuf> {
    let path = match env::var_os("BURST_HOME") {
        Some(path) => PathBuf::from(path),
        None => {
            PathBuf::from(env::var_os("HOME").context("set BURST_HOME or HOME")?).join(".burst")
        }
    };
    ensure!(!path.as_os_str().is_empty(), "BURST_HOME cannot be empty");
    private_dir(&path)?;
    Ok(path.canonicalize()?)
}

pub fn run_dir(home: &Path, id: &str) -> Result<PathBuf> {
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()),
        "invalid run ID"
    );
    let path = home.join(id);
    ensure!(path.join("run.json").is_file(), "unknown run {id}");
    Ok(path)
}

pub fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    serde_json::from_reader(std::io::BufReader::new(file))
        .with_context(|| format!("reading {}", path.display()))
}

// Readers in other processes should see either the previous revision or the complete new one.
pub fn write(path: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("missing parent")?)?;
    file.write_all(data.as_ref())?;
    file.persist(path)?;
    Ok(())
}

pub fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    write(path, serde_json::to_vec(value)?)
}

pub fn private_temp() -> Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    Ok(tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?)
}

pub fn lock_file(path: &Path) -> Result<File> {
    Ok(File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?)
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn unique_id() -> Result<String> {
    let temp = tempfile::Builder::new()
        .prefix("")
        .rand_bytes(16)
        .tempdir()?;
    Ok(temp.path().file_name().unwrap().to_str().unwrap().into())
}

pub fn save_durable(path: &Path, data: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("missing parent")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, data)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}
