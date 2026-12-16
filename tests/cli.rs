use serde_json::Value;
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

fn burst(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_burst"));
    cmd.current_dir(root)
        .env("BURST_HOME", root.join(".state"))
        .arg("--json");
    cmd
}

fn report(output: Output, code: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn repo() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    let p = root.path();
    fs::write(p.join("input file"), "original").unwrap();
    fs::write(p.join(".gitignore"), ".state/\nignored\n").unwrap();
    for args in [vec!["init", "-q"], vec!["add", "."]] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(p)
                .status()
                .unwrap()
                .success()
        );
    }
    fs::write(p.join("input file"), "modified").unwrap();
    fs::write(p.join("extra"), "extra").unwrap();
    fs::write(p.join("ignored"), "ignored").unwrap();
    root
}

#[test]
fn run_preserves_argv_logs_and_exit() {
    let dir = tempfile::tempdir().unwrap();
    let literal = "space ' \" $(echo x) {i}";
    let run = report(
        burst(dir.path())
            .args([
                "run",
                "--",
                "sh",
                "-c",
                "echo \"$1\"; echo trouble >&2; exit 7",
                "sh",
                literal,
            ])
            .output()
            .unwrap(),
        7,
    );
    let path = PathBuf::from(run["path"].as_str().unwrap()).join("0");
    assert_eq!(
        fs::read_to_string(path.join("stdout")).unwrap(),
        format!("{literal}\n")
    );
    assert_eq!(
        fs::read_to_string(path.join("stderr")).unwrap(),
        "trouble\n"
    );
}

#[test]
fn map_isolates_dirty_files_and_collects_even_on_failure() {
    let root = repo();
    let run = report(
        burst(root.path())
            .args([
                "map",
                "-j",
                "5",
                "-w",
                "2",
                "--",
                "sh",
                "-ec",
                r#"test ! -e extra && test ! -e ignored || exit 10
           test "$BURST_INDEX" = "{i}"
           mv "input file" "$BURST_OUT/result"
           if test {i} = 1; then exit 9; fi"#,
            ])
            .output()
            .unwrap(),
        9,
    );
    assert_eq!(run["completed"], 5);
    assert_eq!(run["failed"], 1);
    let id = run["id"].as_str().unwrap();
    let outputs = report(
        burst(root.path()).args(["collect", id]).output().unwrap(),
        0,
    );
    assert_eq!(outputs["path"], run["path"]);
    for i in 0..5 {
        let file = Path::new(run["path"].as_str().unwrap()).join(format!("{i}/out/result"));
        assert_eq!(fs::read_to_string(file).unwrap(), "modified");
    }
    assert!(root.path().join("input file").exists());
    report(
        burst(root.path())
            .args([
                "map",
                "--untracked",
                "--",
                "sh",
                "-c",
                "test -f extra && test ! -e ignored",
            ])
            .output()
            .unwrap(),
        0,
    );
}

#[test]
fn symlinks_are_never_uploaded() {
    let root = repo();
    symlink("extra", root.path().join("link")).unwrap();
    let result = burst(root.path())
        .args(["map", "--untracked", "--", "true"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&result.stderr).contains("symlink"));
}

#[test]
fn timeout_terminates_the_process_group() {
    let root = tempfile::tempdir().unwrap();
    report(
        burst(root.path())
            .args(["run", "--timeout", "1", "--", "sh", "-c", "sleep 30 & wait"])
            .output()
            .unwrap(),
        124,
    );
}

#[test]
fn stop_prevents_pending_tasks_from_starting() {
    let root = tempfile::tempdir().unwrap();
    let child = burst(root.path())
        .args(["map", "--empty", "-w", "1", "-j", "3", "--", "sleep", "20"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let id = loop {
        let status = burst(root.path()).arg("status").output().unwrap();
        if !status.stdout.is_empty() {
            let run = report(status, 0);
            if Path::new(run["path"].as_str().unwrap())
                .join("0/stdout")
                .exists()
            {
                break run["id"].as_str().unwrap().to_owned();
            }
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    };
    report(burst(root.path()).args(["stop", &id]).output().unwrap(), 0);
    let run = report(child.wait_with_output().unwrap(), 130);
    assert_eq!(run["completed"], 1);
}

#[test]
#[cfg(target_os = "linux")]
fn boat_reuses_workers_and_stops_after_failure() {
    use std::os::unix::fs::PermissionsExt;
    let root = repo();
    let bin = root.path().join("boat");
    fs::write(&bin, include_str!("fake-boat.sh")).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        root.path().display(),
        std::env::var("PATH").unwrap()
    );
    let run = report(
        burst(root.path())
            .env("PATH", &path)
            .args([
                "map",
                "--boat",
                "--from",
                "warm",
                "-w",
                "1",
                "-j",
                "2",
                "--",
                "sh",
                "-c",
                r#"echo "$1" > "$BURST_OUT/value"; cat "input file"; exit 4"#,
                "sh",
                "a'b {i}",
            ])
            .output()
            .unwrap(),
        4,
    );
    let tasks = Path::new(run["path"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(tasks.join("1/out/value")).unwrap(),
        "a'b 1\n"
    );
    assert_eq!(
        fs::read_to_string(tasks.join("0/stdout")).unwrap(),
        "modified"
    );
    assert_eq!(
        fs::read_to_string(root.path().join("calls")).unwrap(),
        "new\nstop\n"
    );
    let costs = report(
        burst(root.path())
            .args(["costs", run["id"].as_str().unwrap()])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(costs["dollars"], 0.002);
}

#[test]
fn logs_are_bounded_and_status_identifies_failed_tasks() {
    let root = tempfile::tempdir().unwrap();
    let run = report(
        burst(root.path())
            .args([
                "map",
                "--empty",
                "-j",
                "4",
                "--",
                "sh",
                "-c",
                "echo task-{i}; echo test >&2; test {i} -lt 2",
            ])
            .output()
            .unwrap(),
        1,
    );
    assert_eq!(run["failed_indices"], serde_json::json!([2, 3]));
    let id = run["id"].as_str().unwrap();
    let logs = report(
        burst(root.path())
            .args(["logs", id, "3", "--bytes", "3"])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(logs["stdout"], "-3\n");
    assert_eq!(logs["stderr"], "st\n");
    assert_eq!(logs["exit"], 1);
    assert!(
        !burst(root.path())
            .args(["logs", "../outside"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn canary_blocks_the_rest_after_failure() {
    let root = tempfile::tempdir().unwrap();
    let run = report(
        burst(root.path())
            .args([
                "map",
                "--empty",
                "-w",
                "4",
                "-j",
                "25",
                "--canary",
                "--retries",
                "2",
                "--",
                "sh",
                "-c",
                "exit 9",
            ])
            .output()
            .unwrap(),
        9,
    );
    assert_eq!(run["completed"], 1);
    assert_eq!(run["failed_indices"], serde_json::json!([0]));
    assert!(
        !Path::new(run["path"].as_str().unwrap())
            .parent()
            .unwrap()
            .join("attempts")
            .exists()
    );
}

#[test]
fn retries_keep_evidence_in_fresh_workspaces() {
    let root = tempfile::tempdir().unwrap();
    let run = report(
        burst(root.path())
            .args([
                "map",
                "--empty",
                "-w",
                "2",
                "-j",
                "3",
                "--canary",
                "--retries",
                "1",
                "--",
                "sh",
                "-ec",
                r#"test ! -e dirty; touch dirty; echo "$BURST_ATTEMPT" > "$BURST_OUT/value"
    if test "$BURST_ATTEMPT" = 1; then exit 75; fi"#,
            ])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(run["completed"], 3);
    let tasks = Path::new(run["path"].as_str().unwrap());
    for i in 0..3 {
        assert_eq!(
            fs::read_to_string(tasks.join(format!("{i}/out/value"))).unwrap(),
            "2\n"
        );
        assert_eq!(
            fs::read_to_string(
                tasks
                    .parent()
                    .unwrap()
                    .join(format!("attempts/{i}/1/out/value"))
            )
            .unwrap(),
            "1\n"
        );
    }
}

#[test]
fn fail_fast_leaves_pending_tasks_unstarted() {
    let root = tempfile::tempdir().unwrap();
    let run = report(
        burst(root.path())
            .args([
                "map",
                "--empty",
                "-w",
                "1",
                "-j",
                "8",
                "--fail-fast",
                "--",
                "sh",
                "-c",
                "test {i} -lt 2",
            ])
            .output()
            .unwrap(),
        1,
    );
    assert_eq!(run["completed"], 3);
}

#[test]
fn verify_tracks_contents_modes_deletions_and_exclusions() {
    use std::os::unix::fs::PermissionsExt;
    let root = repo();
    let p = root.path();
    fs::write(p.join(".burstignore"), "extra\n.secret\n").unwrap();
    fs::write(p.join(".secret"), "private").unwrap();
    let files = report(burst(p).args(["files", "--untracked"]).output().unwrap(), 0);
    assert_eq!(files["files"].as_object().unwrap().len(), 3);
    assert!(files["files"].get(".secret").is_none());
    let run = report(
        burst(p)
            .args([
                "map",
                "--untracked",
                "--",
                "sh",
                "-c",
                "test ! -e extra && test ! -e .secret",
            ])
            .output()
            .unwrap(),
        0,
    );
    let id = run["id"].as_str().unwrap();
    assert_eq!(files["digest"], run["input"]);
    let check = |code| report(burst(p).args(["verify", id]).output().unwrap(), code);
    fs::write(p.join("extra"), "ignored change").unwrap();
    assert_eq!(check(0)["matches"], true);
    fs::set_permissions(p.join("input file"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(check(1)["changed"], serde_json::json!(["input file"]));
    fs::remove_file(p.join("input file")).unwrap();
    fs::write(p.join("new"), "added").unwrap();
    assert_eq!(
        check(1)["changed"],
        serde_json::json!(["input file", "new"])
    );
}

#[test]
fn burst_state_is_excluded_from_project_snapshots() {
    let root = repo();
    let p = root.path();
    fs::write(p.join(".gitignore"), "").unwrap();
    let files = || report(burst(p).args(["files", "--untracked"]).output().unwrap(), 0);
    let before = files();
    report(burst(p).args(["run", "--", "true"]).output().unwrap(), 0);
    assert_eq!(before, files());
}

#[test]
fn resume_reuses_intact_outputs_and_original_snapshot() {
    let root = repo();
    let p = root.path();
    let run = report(
        burst(p)
            .args([
                "map",
                "--resumable",
                "-j",
                "4",
                "--",
                "sh",
                "-ec",
                r#"cat "input file" > "$BURST_OUT/value"
            echo "$BURST_ATTEMPT"
            if test {i} = 1 && test "$BURST_ATTEMPT" = 1; then exit 6; fi"#,
            ])
            .output()
            .unwrap(),
        6,
    );
    let id = run["id"].as_str().unwrap();
    let tasks = Path::new(run["path"].as_str().unwrap());
    fs::write(p.join("input file"), "later").unwrap();
    fs::write(tasks.join("2/out/value"), "edited").unwrap();
    fs::remove_file(tasks.join("3/out/value")).unwrap();
    let resume = || report(burst(p).args(["resume", id]).output().unwrap(), 0);
    let second = resume();
    assert_eq!(second["pass"], 2);
    assert_eq!(second["reused"], 1);
    assert_eq!(second["completed"], 4);
    assert_eq!(second["input"], run["input"]);
    for i in 0..4 {
        assert_eq!(
            fs::read_to_string(tasks.join(format!("{i}/out/value"))).unwrap(),
            "modified"
        );
        assert_eq!(
            fs::read_to_string(tasks.join(format!("{i}/stdout"))).unwrap(),
            if i == 0 { "1\n" } else { "2\n" }
        );
    }
    assert_eq!(
        fs::read_to_string(tasks.parent().unwrap().join("attempts/1/1/exit")).unwrap(),
        "6"
    );
    assert_eq!(resume()["pass"], 2);
    fs::write(tasks.parent().unwrap().join("source.tar"), "broken").unwrap();
    let bad = burst(p).args(["resume", id]).output().unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("damaged"));
}

#[test]
fn replay_is_explicit_and_resumes_never_run_tasks() {
    let root = tempfile::tempdir().unwrap();
    let p = root.path();
    let run = report(
        burst(p)
            .args(["run", "--empty", "--", "true"])
            .output()
            .unwrap(),
        0,
    );
    let dir = Path::new(run["path"].as_str().unwrap()).parent().unwrap();
    assert!(!dir.join("recipe.json").exists());
    assert!(
        !burst(p)
            .args(["resume", run["id"].as_str().unwrap()])
            .output()
            .unwrap()
            .status
            .success()
    );

    let failed = report(
        burst(p)
            .args([
                "map",
                "--resumable",
                "--empty",
                "--canary",
                "-j",
                "3",
                "--",
                "sh",
                "-ec",
                r#"test {i} != 0 || test "$BURST_ATTEMPT" -gt 1"#,
            ])
            .output()
            .unwrap(),
        1,
    );
    assert_eq!(failed["completed"], 1);
    let resumed = report(
        burst(p)
            .args(["resume", failed["id"].as_str().unwrap()])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(resumed["completed"], 3);
    assert_eq!(resumed["reused"], 0);
}

#[test]
fn detached_runs_have_a_single_owner_and_can_be_stopped() {
    let root = tempfile::tempdir().unwrap();
    let p = root.path();
    let run = report(
        burst(p)
            .args([
                "map",
                "--detach",
                "--empty",
                "--resumable",
                "--",
                "sleep",
                "20",
            ])
            .output()
            .unwrap(),
        0,
    );
    let id = run["id"].as_str().unwrap();
    assert_eq!(run["state"], "running");
    let resume = burst(p).args(["resume", id]).output().unwrap();
    assert!(!resume.status.success());
    assert!(String::from_utf8_lossy(&resume.stderr).contains("already active"));
    let waiting = report(
        burst(p)
            .args(["wait", id, "--timeout", "0"])
            .output()
            .unwrap(),
        124,
    );
    assert_eq!(waiting["state"], "running");
    report(burst(p).args(["stop", id]).output().unwrap(), 0);
    let stopped = report(
        burst(p)
            .args(["wait", id, "--timeout", "5"])
            .output()
            .unwrap(),
        130,
    );
    assert_eq!(stopped["state"], "cancelled");
}

#[test]
fn detached_runs_return_errors_and_never_require_command_storage() {
    let root = tempfile::tempdir().unwrap();
    let p = root.path();
    let bad = burst(p)
        .args(["map", "--detach", "--", "true"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("Git working tree"));
    let run = report(
        burst(p)
            .args([
                "run",
                "--detach",
                "--",
                "sh",
                "-c",
                "echo finished; exit 17",
            ])
            .output()
            .unwrap(),
        0,
    );
    let id = run["id"].as_str().unwrap();
    let failed = report(burst(p).args(["wait", id]).output().unwrap(), 17);
    let tasks = Path::new(failed["path"].as_str().unwrap());
    assert!(!tasks.parent().unwrap().join("recipe.json").exists());
    assert_eq!(
        fs::read_to_string(tasks.join("0/stdout")).unwrap(),
        "finished\n"
    );
}

fn call(p: &Path, args: &[&str], code: i32) -> Value {
    report(burst(p).args(args).output().unwrap(), code)
}

fn rejected(p: &Path, args: &[&str], detail: &str) {
    let out = burst(p).args(args).output().unwrap();
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && text.contains(detail), "{text}");
}

#[test]
fn pool_persists_only_the_explicit_cache_and_holds_exclusive_slots() {
    let root = repo();
    let p = root.path();
    let pool = call(p, &["pool", "create", "build", "--local"], 0);
    assert_eq!(pool["workers"], 1);
    rejected(p, &["pool", "create", "build", "--local"], "already exists");
    rejected(p, &["pool", "create", "../build", "--local"], "pool names");
    let result = call(
        p,
        &[
            "run",
            "--pool",
            "build",
            "--",
            "sh",
            "-ec",
            r#"mv "input file" "$BURST_CACHE/data"; touch scratch"#,
        ],
        0,
    );
    assert!(p.join("input file").exists());
    assert!(!p.join("scratch").exists());
    assert_eq!(result["pool_id"], pool["id"]);
    let map = call(
        p,
        &[
            "map",
            "--pool",
            "build",
            "-w",
            "4",
            "--",
            "sh",
            "-ec",
            r#"test ! -f scratch; cmp "input file" "$BURST_CACHE/data"; touch scratch"#,
        ],
        0,
    );
    assert_eq!(map["workers"], 1);
    assert_eq!(map["completed"], 4);
    let active = call(
        p,
        &["run", "--detach", "--pool", "build", "--", "sleep", "20"],
        0,
    );
    let id = active["id"].as_str().unwrap();
    assert_eq!(call(p, &["pool", "list"], 0)["busy"], 1);
    rejected(p, &["pool", "close", "build"], "busy");
    rejected(p, &["run", "--pool", "build", "--", "true"], "busy");
    call(p, &["stop", id], 0);
    call(p, &["wait", id], 130);
    call(p, &["pool", "close", "build"], 0);
    assert!(!p.join(".state/pools/build").exists());
}

#[test]
fn resumed_jobs_do_not_follow_replaced_pool_names() {
    let root = tempfile::tempdir().unwrap();
    let p = root.path();
    let create = ["pool", "create", "dev", "--local"];
    call(p, &create, 0);
    let job = call(
        p,
        &[
            "run",
            "--resumable",
            "--pool",
            "dev",
            "--empty",
            "--",
            "false",
        ],
        1,
    );
    call(p, &["pool", "close", "dev"], 0);
    call(p, &create, 0);
    rejected(p, &["resume", job["id"].as_str().unwrap()], "replaced");
}

#[cfg(target_os = "linux")]
fn fake_boat(p: &Path) -> Command {
    use std::os::unix::fs::PermissionsExt;
    let bin = p.join("boat");
    if !bin.exists() {
        fs::write(&bin, include_str!("fake-boat.sh")).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut cmd = burst(p);
    cmd.env("PATH", format!("{}:/bin:/usr/bin", p.display()));
    cmd
}

#[test]
#[cfg(target_os = "linux")]
fn boat_pool_reuses_the_same_worker_until_closed() {
    let root = repo();
    let p = root.path();
    let invoke = |args: &[&str]| report(fake_boat(p).args(args).output().unwrap(), 0);
    let no_ttl = fake_boat(p)
        .args(["pool", "create", "dev", "--boat"])
        .output()
        .unwrap();
    assert!(!no_ttl.status.success());
    assert!(!p.join("calls").exists());
    invoke(&["pool", "create", "dev", "--boat", "--ttl", "300"]);
    invoke(&[
        "run",
        "--pool",
        "dev",
        "--",
        "sh",
        "-ec",
        r#"cp "input file" "$BURST_CACHE/input""#,
    ]);
    invoke(&[
        "run",
        "--pool",
        "dev",
        "--empty",
        "--",
        "sh",
        "-ec",
        r#"test ! -e "input file"; cat "$BURST_CACHE/input""#,
    ]);
    assert_eq!(fs::read_to_string(p.join("calls")).unwrap(), "new\n");
    invoke(&["pool", "close", "dev"]);
    assert_eq!(fs::read_to_string(p.join("calls")).unwrap(), "new\nstop\n");
}

#[test]
#[cfg(target_os = "linux")]
fn warm_sync_handles_path_conflicts_and_does_not_reuse_task_edits() {
    use std::os::unix::fs::PermissionsExt;
    let root = repo();
    let p = root.path();
    let invoke = |args: &[&str]| report(fake_boat(p).args(args).output().unwrap(), 0);
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(p)
                .args(args)
                .status()
                .unwrap()
                .success()
        )
    };
    fs::write(p.join("large"), vec![0; 1024 * 1024]).unwrap();
    fs::write(p.join("a"), "before").unwrap();
    fs::write(p.join("-weird'\npath"), "odd").unwrap();
    fs::create_dir(p.join("b")).unwrap();
    fs::write(p.join("b/sub"), "old").unwrap();
    git(&["add", "--", "large", "a", "b", "-weird'\npath"]);
    let pool = invoke(&["pool", "create", "sync", "--boat", "--ttl", "300"]);
    let task = |script: &str| invoke(&["run", "--pool", "sync", "--", "sh", "-ec", script]);
    let cold = task("test -e large; test -f b/sub; echo changed > a");
    assert_eq!(cold["sync"][0]["kind"], "full");
    let hot = task("grep before a");
    assert_eq!(hot["uploaded_bytes"], 0);
    fs::remove_file(p.join("a")).unwrap();
    fs::create_dir(p.join("a")).unwrap();
    fs::write(p.join("a/sub"), "nested").unwrap();
    fs::remove_dir_all(p.join("b")).unwrap();
    fs::write(p.join("b"), "flat").unwrap();
    fs::remove_file(p.join("-weird'\npath")).unwrap();
    fs::set_permissions(p.join("input file"), fs::Permissions::from_mode(0o755)).unwrap();
    git(&["add", "-A", "--", "a", "b"]);
    let patch = task(
        r#"test -x "input file"; grep nested a/sub; grep flat b; test "$(find . -type f | wc -l)" = 5"#,
    );
    assert_eq!(patch["sync"][0]["kind"], "delta");
    assert!(patch["uploaded_bytes"].as_u64().unwrap() < 8192);
    assert_eq!(patch["sync"][0]["files"], 3);
    let remote = p.join(format!(".burst-pool-{}-0", pool["id"].as_str().unwrap()));
    fs::remove_file(remote.join("digest")).unwrap();
    fs::remove_file(remote.join("source/large")).unwrap();
    assert_eq!(task("test -e large")["sync"][0]["kind"], "full");
    invoke(&["pool", "close", "sync"]);
}

#[test]
#[cfg(target_os = "linux")]
fn the_budget_is_atomic_across_processes_and_rejects_partial_batches() {
    use std::process::Stdio;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    call(p, &["budget", "set", "--starts", "1"], 0);
    let rejected = fake_boat(p)
        .args(["map", "--boat", "--empty", "-w", "2", "--", "true"])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(!p.join("calls").exists());
    let mut children = Vec::new();
    for _ in 0..12 {
        children.push(
            fake_boat(p)
                .args(["run", "--boat", "--empty", "--", "true"])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    let mut starts = 0;
    for child in children {
        let out = child.wait_with_output().unwrap();
        if out.status.success() {
            starts += 1;
        } else {
            assert!(String::from_utf8_lossy(&out.stderr).contains("exceed 1 starts"));
        }
    }
    assert_eq!(starts, 1);
    assert_eq!(fs::read_to_string(p.join("calls")).unwrap(), "new\nstop\n");
    let budget = call(p, &["budget", "status"], 0);
    assert_eq!(budget["starts"], 1);
    assert_eq!(budget["workers"], 0);
    assert_eq!(budget["used"]["reported_micros"], 2000);
}

#[test]
#[cfg(target_os = "linux")]
fn shared_budget_reserves_the_ttl_and_charges_for_idle_pools() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let invoke = |args: &[&str]| report(fake_boat(p).args(args).output().unwrap(), 0);
    let create = ["pool", "create", "p", "--boat", "--ttl", "3600"];
    invoke(&[
        "budget",
        "set",
        "--usd",
        "0.039999",
        "--hourly",
        "0.03",
        "--per-start",
        "0.01",
    ]);
    assert!(!fake_boat(p).args(create).output().unwrap().status.success());
    assert!(!p.join("calls").exists());
    invoke(&[
        "budget",
        "set",
        "--usd",
        "0.04",
        "--hourly",
        "0.03",
        "--per-start",
        "0.01",
        "--workers",
        "1",
        "--seconds",
        "3600",
    ]);
    invoke(&create);
    let status = invoke(&["budget", "status"]);
    assert_eq!(status["estimated_usd"], "0.040000");
    assert_eq!(status["seconds"], 3600);
    assert_eq!(status["workers"], 1);
    rejected(p, &["budget", "reset"], "reconcile");
    assert!(
        !fake_boat(p)
            .args(["run", "--boat", "--empty", "--", "true"])
            .output()
            .unwrap()
            .status
            .success()
    );
    invoke(&["run", "--pool", "p", "--empty", "--", "true"]);
    invoke(&["pool", "close", "p"]);
    let status = invoke(&["budget", "status"]);
    assert_eq!(status["workers"], 0);
    assert_eq!(status["estimated_usd"], "0.012000");
    assert_eq!(invoke(&["budget", "reset"])["starts"], 0);
    let too_long = fake_boat(p)
        .args(["run", "--boat", "--ttl", "3601", "--empty", "--", "true"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&too_long.stderr).contains("worker-seconds"));
    assert_eq!(fs::read_to_string(p.join("calls")).unwrap(), "new\nstop\n");
}

#[test]
#[cfg(target_os = "linux")]
fn canary_and_unknown_exits_cannot_leak_budget_capacity() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let status = || call(p, &["budget", "status"], 0);
    call(p, &["budget", "set", "--workers", "4"], 0);
    report(
        fake_boat(p)
            .args([
                "map", "--boat", "--empty", "--canary", "-w", "4", "--", "false",
            ])
            .output()
            .unwrap(),
        1,
    );
    assert_eq!(status()["starts"], 1);
    assert_eq!(status()["workers"], 0);
    let output = fake_boat(p)
        .env("FAKE_BOAT_UNKNOWN", "1")
        .args(["run", "--boat", "--ttl", "60", "--empty", "--", "true"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let held = status();
    assert_eq!(held["workers"], 1);
    let key = held["reservations"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap();
    call(p, &["budget", "reconcile", key, "--confirm-stopped"], 0);
    assert_eq!(status()["workers"], 0);
    assert!(status()["seconds"].as_u64().unwrap() >= 61);
}

#[test]
#[cfg(target_os = "linux")]
fn a_pool_cannot_be_reconciled_out_from_under_a_worker() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let invoke = |args: &[&str]| report(fake_boat(p).args(args).output().unwrap(), 0);
    invoke(&["pool", "create", "vm", "--boat", "--ttl", "600"]);
    let status = invoke(&["budget", "status"]);
    let key = status["reservations"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap();
    rejected(
        p,
        &["budget", "reconcile", key, "--confirm-stopped"],
        "close the pool",
    );
    invoke(&["pool", "close", "vm", "--confirm-stopped"]);
    let status = invoke(&["budget", "status"]);
    assert_eq!(status["seconds"], 600);
    assert_eq!(status["workers"], 0);
}

#[test]
fn budget_rejects_invalid_precisions_and_preserves_existing_limits() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    call(p, &["budget", "set", "--starts", "12"], 0);
    for money in ["NaN", "1e2", "1.0000001", "-5"] {
        assert!(
            !burst(p)
                .args([
                    "budget",
                    "set",
                    "--usd",
                    money,
                    "--hourly",
                    "1",
                    "--per-start",
                    "0"
                ])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    let settings = call(p, &["budget", "set", "--seconds", "60"], 0);
    assert_eq!(settings["limits"]["starts"], 12);
    assert_eq!(settings["limits"]["seconds"], 60);
}

fn add(p: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        let path = p.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    assert!(
        Command::new("git")
            .args(["add", "--"])
            .args(files.iter().map(|x| x.0))
            .current_dir(p)
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn planning_is_offline_and_conservative_about_test_selectors() {
    let root = repo();
    let p = root.path();
    add(
        p,
        &[
            ("test_x.py", ""),
            ("tests/y_test.py", ""),
            ("tests/z.py", ""),
        ],
    );
    let py = call(p, &["plan"], 0);
    assert_eq!(
        py["files"],
        serde_json::json!(["test_x.py", "tests/y_test.py"])
    );
    let sub = call(
        p,
        &["plan", "--", "python3", "-m", "pytest", "-q", "tests"],
        0,
    );
    assert_eq!(sub["files"], serde_json::json!(["tests/y_test.py"]));
    assert_eq!(
        sub["command"],
        serde_json::json!(["python3", "-m", "pytest", "-q", "{file}"])
    );
    assert_eq!(
        call(p, &["plan", "--", "pytest", "-k", "hello"], 0)["kind"],
        "single"
    );
    add(
        p,
        &[
            ("test/core.js", ""),
            ("node_modules/fake.test.js", ""),
            ("a.test.mjs", ""),
            ("test-b.ts", ""),
        ],
    );
    rejected(p, &["plan"], "found Node and pytest");
    let js = call(p, &["plan", "--", "node", "--test"], 0);
    assert_eq!(
        js["files"],
        serde_json::json!(["a.test.mjs", "test-b.ts", "test/core.js"])
    );
    add(p, &[("pytest.ini", "[pytest]\ntestpaths = tests")]);
    assert_eq!(call(p, &["plan", "--", "pytest"], 0)["kind"], "single");
    assert_eq!(
        call(p, &["plan", "--boat", "--", "this-must-never-run"], 0)["kind"],
        "single"
    );
    assert!(burst(p).arg("status").output().unwrap().stdout.is_empty());
}

#[test]
fn custom_patterns_preserve_filename_arguments_and_label_failed_tests() {
    let root = repo();
    let p = root.path();
    add(
        p,
        &[
            ("x/input ' $1.data", "a"),
            ("x/fail.data", "b"),
            ("x/skip.csv", "c"),
        ],
    );
    let run = call(
        p,
        &[
            "auto",
            "--each",
            "x/*.data",
            "--",
            "sh",
            "-c",
            r#"cat "$1"; test "$1" != ./x/fail.data"#,
            "sh",
            "{file}",
        ],
        1,
    );
    assert_eq!(run["jobs"], 2);
    assert_eq!(run["failed_files"], serde_json::json!(["x/fail.data"]));
    let id = run["id"].as_str().unwrap();
    let ok = call(p, &["logs", id, "1"], 0);
    assert_eq!(ok["file"], "x/input ' $1.data");
    assert_eq!(ok["stdout"], "a");
    rejected(
        p,
        &["auto", "--each", "*.abc", "--", "cat", "{file}"],
        "no snapshot files",
    );
    rejected(
        p,
        &["auto", "--each", "*", "--", "echo", "input={file}"],
        "separate argument",
    );
}

#[test]
fn the_planner_requires_evidence_from_both_targets_and_a_free_matching_pool() {
    let root = repo();
    let p = root.path();
    let pool = ["pool", "create", "cached", "--local"];
    call(p, &pool, 0);
    let choose = |action: &str, flag: &str| {
        call(
            p,
            &[
                action,
                flag,
                "cached",
                "--",
                "sh",
                "-ec",
                r#"if test -z "$BURST_CACHE"; then sleep 0.4; else echo seen >> "$BURST_CACHE/events"; fi"#,
            ],
            0,
        )
    };
    let plan = || choose("plan", "--compare");
    assert!(plan()["pool"].is_null());
    assert!(choose("auto", "--compare")["pool"].is_null());
    assert_eq!(plan()["estimates"][0]["samples"], 1);
    assert_eq!(choose("auto", "--pool")["pool"], "cached");
    assert_eq!(plan()["pool"], "cached");
    assert_eq!(choose("auto", "--compare")["pool"], "cached");
    assert_eq!(
        fs::read_to_string(p.join(".state/pools/cached/0/cache/events")).unwrap(),
        "seen\nseen\n"
    );
    let other = call(
        p,
        &[
            "run", "--detach", "--empty", "--pool", "cached", "--", "sleep", "20",
        ],
        0,
    );
    let id = other["id"].as_str().unwrap();
    assert!(plan()["pool"].is_null());
    call(p, &["stop", id], 0);
    call(p, &["wait", id], 130);
    call(p, &["pool", "close", "cached"], 0);
    call(p, &pool, 0);
    assert!(plan()["pool"].is_null());
}

#[test]
fn warm_scheduling_runs_long_files_first_without_changing_indices() {
    let root = repo();
    let p = root.path();
    add(p, &[("a.task", "a"), ("b.task", "b"), ("c.task", "c")]);
    let invoke = |action: &str| {
        call(
            p,
            &[
                action,
                "--each",
                "*.task",
                "-w",
                "1",
                "--",
                "sh",
                "-ec",
                r#"if test "$1" = ./c.task; then sleep 0.2; fi; echo "$BURST_INDEX $1""#,
                "sh",
                "{file}",
            ],
            0,
        )
    };
    assert_eq!(
        invoke("plan")["dispatch_order"],
        serde_json::json!([0, 1, 2])
    );
    invoke("auto");
    assert_eq!(invoke("plan")["dispatch_order"][0], 2);
    let warm = invoke("auto");
    let tasks = Path::new(warm["path"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(tasks.join("2/stdout")).unwrap(),
        "2 ./c.task\n"
    );
    add(p, &[("d.task", "d")]);
    assert_eq!(invoke("plan")["estimates"][0]["samples"], 0);
}

#[test]
fn failed_attempts_do_not_train_or_reveal_the_command_in_history() {
    let root = repo();
    let p = root.path();
    let command = ["--", "sh", "-c", "echo marker-token; exit 8"];
    report(burst(p).arg("auto").args(command).output().unwrap(), 8);
    let plan = report(burst(p).arg("plan").args(command).output().unwrap(), 0);
    assert_eq!(plan["estimates"][0]["samples"], 0);
    let status = burst(p).arg("status").output().unwrap();
    assert!(!String::from_utf8_lossy(&status.stdout).contains("marker-token"));
}

#[test]
fn skill_installation_is_scoped_idempotent_and_preserves_customizations() {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let invoke = |args: &[&str]| {
        burst(root.path())
            .env("HOME", home.path())
            .arg("skill")
            .args(args)
            .output()
            .unwrap()
    };
    let expected = report(invoke(&["show"]), 0);
    let text = expected["content"].as_str().unwrap();
    assert_eq!(text, include_str!("../skills/burst/SKILL.md"));
    for (agent, folder) in [("codex", ".agents"), ("claude", ".claude")] {
        let path = home.path().join(folder).join("skills/burst/SKILL.md");
        assert_eq!(
            report(invoke(&["install", agent, "--check"]), 1)["state"],
            "missing"
        );
        assert!(!path.exists());
        assert_eq!(report(invoke(&["install", agent]), 0)["state"], "installed");
        assert_eq!(
            report(invoke(&["install", agent, "--check"]), 0)["state"],
            "current"
        );
        assert_eq!(report(invoke(&["install", agent]), 0)["state"], "current");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        fs::write(&path, "local edits").unwrap();
        assert!(!invoke(&["install", agent]).status.success());
        assert_eq!(
            report(invoke(&["install", agent, "--check"]), 1)["state"],
            "modified"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "local edits");
        report(invoke(&["install", agent, "--project"]), 0);
        assert_eq!(
            fs::read_to_string(root.path().join(folder).join("skills/burst/SKILL.md")).unwrap(),
            text
        );
    }
    assert!(!root.path().join(".state").exists());
}

#[test]
fn skill_install_does_not_write_through_a_project_symlink() {
    let root = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    symlink(target.path(), root.path().join(".agents")).unwrap();
    rejected(
        root.path(),
        &["skill", "install", "codex", "--project"],
        "symlink",
    );
    assert!(!target.path().join("skills").exists());
}

#[test]
fn changed_file_hashes_still_verify_legacy_snapshots() {
    use sha2::{Digest, Sha256};
    let root = repo();
    let p = root.path();
    let run = call(p, &["map", "-j", "1", "--", "true"], 0);
    let id = run["id"].as_str().unwrap();
    let file = p.join(".state").join(id).join("input.json");
    let mut previous: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let mut entries = Vec::new();
    for (name, frag) in previous["files"].as_object_mut().unwrap() {
        assert!(frag.as_object_mut().unwrap().remove("blake3").is_some());
        let hash = format!("{:x}", Sha256::digest(fs::read(p.join(name)).unwrap()));
        frag["sha256"] = hash.clone().into();
        entries.push(format!(
            r#""{name}":{{"size":{},"mode":{},"sha256":"{hash}"}}"#,
            frag["size"], frag["mode"]
        ));
    }
    let legacy = format!("{{{}}}", entries.join(","));
    let digest = format!("{:x}", Sha256::digest(legacy.as_bytes()));
    previous["digest"] = digest.clone().into();
    fs::write(file, serde_json::to_vec(&previous).unwrap()).unwrap();
    let result = call(p, &["verify", id], 0);
    assert_eq!(result["current"], digest);
    fs::write(p.join("input file"), "Modified").unwrap();
    assert_eq!(call(p, &["verify", id], 1)["matches"], false);
}

#[test]
#[cfg(target_os = "linux")]
fn transport_loss_recovers_remote_exit_and_artifacts_without_reexecuting() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let counter = p.join("counter");
    let result = report(
        fake_boat(p)
            .env("FAKE_DROP_AFTER_TASK", "1")
            .env("FAKE_FETCH_FAILURE", "1")
            .args([
                "run",
                "--boat",
                "--empty",
                "--",
                "sh",
                "-ec",
                r#"echo done >> "$1"; echo report > "$BURST_OUT/data"; exit 42"#,
                "sh",
            ])
            .arg(&counter)
            .output()
            .unwrap(),
        42,
    );
    let dir = Path::new(result["path"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(dir.join("0/out/data")).unwrap(),
        "report\n"
    );
    assert!(p.join("failed").exists());
    assert_eq!(fs::read_to_string(counter).unwrap(), "done\n");
    assert_eq!(fs::read_to_string(p.join("calls")).unwrap(), "new\nstop\n");
}

#[test]
#[cfg(target_os = "linux")]
fn cancellation_interrupts_a_hung_transfer_and_still_stops_the_sandbox() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let run = report(
        fake_boat(p)
            .env("FAKE_FETCH_STALL", "1")
            .args(["run", "--detach", "--boat", "--empty", "--", "true"])
            .output()
            .unwrap(),
        0,
    );
    let id = run["id"].as_str().unwrap();
    let start = Instant::now();
    while !p.join("stalled").exists() {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }
    call(p, &["stop", id], 0);
    call(p, &["wait", id, "--timeout", "5"], 130);
    assert_eq!(fs::read_to_string(p.join("calls")).unwrap(), "new\nstop\n");
    assert_eq!(call(p, &["budget", "status"], 0)["workers"], 0);
}

#[test]
fn missing_expected_outputs_fail_the_canary_and_do_not_mask_failure_codes() {
    let root = tempfile::tempdir().unwrap();
    let p = root.path();
    let failed = call(
        p,
        &[
            "map",
            "--empty",
            "--canary",
            "-j",
            "8",
            "--expect",
            "frame-{i}.png",
            "--",
            "true",
        ],
        65,
    );
    assert_eq!(failed["completed"], 1);
    let logs = call(p, &["logs", failed["id"].as_str().unwrap()], 0);
    assert!(logs["error"].as_str().unwrap().contains("frame-0.png"));
    call(
        p,
        &["run", "--expect", "out", "--", "sh", "-c", "exit 33"],
        33,
    );
    rejected(
        p,
        &["run", "--expect", "../a", "--", "true"],
        "relative output",
    );
    rejected(
        p,
        &["run", "--expect", "/tmp/a", "--", "true"],
        "relative output",
    );
}

#[test]
fn manifests_detect_same_size_edits_extra_files_and_links() {
    let root = tempfile::tempdir().unwrap();
    let p = root.path();
    let run = call(
        p,
        &[
            "map",
            "--empty",
            "--expect",
            "a/file {i}",
            "--",
            "sh",
            "-ec",
            r#"mkdir "$BURST_OUT/a"; printf value > "$BURST_OUT/a/file {i}""#,
        ],
        0,
    );
    let id = run["id"].as_str().unwrap();
    let verify = |code| call(p, &["artifacts", id, "--verify"], code);
    let summary = verify(0);
    assert_eq!(summary["verified"], true);
    assert_eq!(summary["count"], 2);
    assert_eq!(summary["bytes"], 10);
    let dir = Path::new(run["path"].as_str().unwrap()).join("0/out");
    fs::write(dir.join("a/file 0"), "other").unwrap();
    let corrupt = verify(1);
    assert_eq!(corrupt["verified"], false);
    assert_eq!(corrupt["errors"][0]["index"], 0);
    assert_eq!(
        call(p, &["artifacts", id, "1", "--verify"], 0)["verified"],
        true
    );
    fs::write(dir.join("a/file 0"), "value").unwrap();
    fs::write(dir.join("new"), "").unwrap();
    verify(1);
    fs::remove_file(dir.join("new")).unwrap();
    symlink("a", dir.join("linked")).unwrap();
    verify(1);
    call(
        p,
        &["run", "--", "sh", "-ec", r#"ln -s / "$BURST_OUT/root""#],
        65,
    );
}

#[test]
#[cfg(target_os = "linux")]
fn an_empty_remote_result_can_fail_an_output_contract() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let result = report(
        fake_boat(p)
            .args(["run", "--empty", "--boat", "--expect", "data", "--", "true"])
            .output()
            .unwrap(),
        65,
    );
    assert_eq!(result["failed"], 1);
    assert_eq!(fs::read_to_string(p.join("calls")).unwrap(), "new\nstop\n");
}
