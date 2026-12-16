use crate::{
    history::Summary,
    store,
    workspace::{self, Fingerprint},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path},
};

type Files = BTreeMap<String, Fingerprint>;

pub fn validate(name: &str) -> Result<String, String> {
    let path = Path::new(name);
    if name.is_empty()
        || name.ends_with('/')
        || !path.components().all(|p| matches!(p, Component::Normal(_)))
    {
        return Err("expected a relative output path without . or ..".into());
    }
    Ok(path
        .components()
        .collect::<std::path::PathBuf>()
        .to_string_lossy()
        .into_owned())
}

fn capture(dir: &Path) -> Result<Files> {
    let root = dir.join("out");
    let mut pending = vec![root.clone()];
    let mut files = Files::new();
    while let Some(path) = pending.pop() {
        let meta = path.symlink_metadata()?;
        if meta.is_dir() {
            for entry in fs::read_dir(path)? {
                pending.push(entry?.path());
            }
        } else {
            let name = path
                .strip_prefix(&root)?
                .to_str()
                .context("output paths must be UTF-8")?;
            ensure!(
                meta.is_file() && !name.is_empty(),
                "only regular output files are supported: {}",
                path.display()
            );
            files.insert(name.into(), workspace::fingerprint(&path, None, None)?);
        }
    }
    Ok(files)
}

pub fn record(dir: &Path, expect: &[String], index: usize) -> Result<()> {
    let files = capture(dir)?;
    store::save(&dir.join("artifacts.json"), &files)?;
    for pattern in expect {
        let path = pattern.replace("{i}", &index.to_string());
        ensure!(files.contains_key(&path), "missing required output: {path}");
    }
    Ok(())
}

fn check(dir: &Path, expected: &Files) -> Result<()> {
    let now = capture(dir)?;
    for (name, file) in expected {
        ensure!(
            now.get(name) == Some(file),
            "missing or changed output: {name}"
        );
    }
    ensure!(
        now.len() == expected.len(),
        "output directory contains extra files"
    );
    Ok(())
}

pub fn intact(dir: &Path) -> bool {
    store::read(&dir.join("artifacts.json"))
        .and_then(|files| check(dir, &files))
        .is_ok()
}

pub fn show(home: &Path, id: &str, index: Option<usize>, verify: bool, json: bool) -> Result<u8> {
    let dir = store::run_dir(home, id)?;
    let summary: Summary = store::read(&dir.join("run.json"))?;
    let indices = if let Some(i) = index {
        ensure!(i < summary.jobs, "index {i} outside run");
        i..i + 1
    } else {
        0..summary.jobs
    };
    let mut results = Vec::new();
    let mut errors = Vec::new();
    let mut bytes = 0;
    let mut count = 0;
    for i in indices {
        let path = dir.join("tasks").join(i.to_string());
        let result = (|| -> Result<()> {
            ensure!(path.join("exit").is_file(), "task incomplete");
            let files: Files =
                store::read(&path.join("artifacts.json")).context("no artifact manifest")?;
            if verify {
                check(&path, &files)?
            }
            for (name, file) in &files {
                bytes += file.size;
                count += 1;
                if !json {
                    println!("{i}/out/{name}  {} bytes", file.size)
                }
            }
            if json && !files.is_empty() {
                results.push(serde_json::json!({"index":i,"path":path.join("out"),"files":files}));
            }
            Ok(())
        })();
        if let Err(e) = result {
            if !json {
                eprintln!("task {i}: {e}")
            }
            errors.push(serde_json::json!({"index":i,"error":e.to_string()}));
        }
    }
    let ok = errors.is_empty();
    if json {
        println!(
            "{}",
            serde_json::json!({"id":id,"verified":verify.then_some(ok),"count":count,"bytes":bytes,"tasks":results,"errors":errors})
        )
    } else if ok {
        eprintln!(
            "{count} file(s) · {bytes} bytes{}",
            if verify { " · verified" } else { "" }
        );
    }
    Ok(u8::from(!ok))
}
