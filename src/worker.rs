//! Single-use checkout. Publication belongs exclusively to the scheduler.
use super::*;
use cache::Selection;
use profile::Profile;
use runner::{Paths, Runner};
use scheduler::{CACHE, JOB, Job, REFRESH, RESULT, WINDOWS_ONLY};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;
include!("failures.rs");

struct Pass<'a> {
    job: &'a Job,
    runner: &'a Runner,
    dir: &'a Path,
    db: &'a Db,
    extra: Vec<String>,
    nextest: bool,
    reports: PathBuf,
}
struct Counts {
    caught: usize,
    missed: usize,
    timeout: usize,
}
impl Pass<'_> {
    fn cargo(&self, args: &[&str]) -> Command {
        self.runner.cargo(self.dir, args)
    }
    fn measure(
        &self,
        previous: Option<&Selection>,
        skip: &mut Vec<String>,
    ) -> Result<(Selection, Counts)> {
        let before = previous.is_none();
        let label = if before { "before" } else { "after" };
        let out = format!(".desmonika/{label}");
        let reports = self.dir.join(&out).join("mutants.out");
        let items: Vec<V> = serde_json::from_str(&output(
            self.cargo(&["mutants", "--list", "--json", "--workspace"])
                .args(&self.extra),
        )?)?;
        let jobs = env::var("DESMONIKA_JOBS").unwrap_or_else(|_| "2".into());
        let mut args = vec![
            "mutants".to_string(),
            "--workspace".into(),
            "--jobs".into(),
            jobs,
            "--output".into(),
            out,
            "--colors".into(),
            "never".into(),
        ];
        args.extend(self.extra.clone());
        // Keep the original argument fingerprint for existing SQLite cache entries.
        let mut signature = args.clone();
        signature[5] = format!(".mutq/{label}");
        let settings = json!([
            output(&mut self.cargo(&["mutants", "--version"]))?,
            output(Command::new("rustc").arg("-Vv"))?,
            signature
        ]);
        let select = |refresh| {
            Selection::before(
                self.db,
                &self.job.repo,
                &items,
                self.dir,
                settings.clone(),
                refresh,
            )
        };
        let mut chosen = match previous {
            Some(plan) => plan.after(&items)?,
            None => select(self.job.files.is_none())?,
        };
        let flags = match chosen.filters(&items) {
            Ok(f) => f,
            Err(_) if before => {
                chosen = select(true)?;
                vec![]
            }
            Err(e) => return Err(e),
        };
        println!(
            "{label}: {} reused, {} selected",
            chosen.hits,
            chosen.names.len()
        );
        let mut retried = false;
        loop {
            let mut cmd = self.cargo(&["mutants"]);
            cmd.args(&flags)
                .args(&args[1..])
                .args(test_args(self.nextest, skip));
            match cmd.status()?.code() {
                Some(0 | 2 | 3) => break,
                Some(4)
                    if before
                        && fs::read_to_string(reports.join("log/baseline.log"))
                            .is_ok_and(|l| windows_only(&l)) =>
                {
                    bail!(WINDOWS_ONLY)
                }
                Some(4) if !retried => retried = true,
                Some(4) if before => {
                    let failures =
                        failing_tests(&fs::read_to_string(reports.join("log/baseline.log"))?);
                    let prev = skip.len();
                    for test in failures {
                        if !skip.contains(&test) {
                            skip.push(test)
                        }
                    }
                    ensure!(
                        skip.len() > prev && skip.len() <= 5,
                        "unmutated baseline did not pass"
                    );
                    println!("Excluding failing tests {skip:?}")
                }
                _ => bail!("cargo mutants {label} failed"),
            }
        }
        let results = if chosen.names.is_empty() {
            json!({"outcomes":[]})
        } else {
            read(reports.join("outcomes.json"))?
        };
        chosen.complete(
            self.db,
            &self.job.repo,
            &self.job.sha,
            arr(&results["outcomes"]),
            before && skip.is_empty(),
        )?;
        let dest = self.reports.join(label);
        fs::create_dir_all(&dest)?;
        for file in [
            "outcomes.json",
            "caught.txt",
            "missed.txt",
            "timeout.txt",
            "unviable.txt",
        ] {
            if reports.join(file).exists() {
                fs::copy(reports.join(file), dest.join(file))?;
            }
        }
        let count = |name: &str| {
            fs::read_to_string(dest.join(name))
                .unwrap_or_default()
                .lines()
                .filter(|l| !l.is_empty())
                .count()
        };
        Ok((
            chosen,
            Counts {
                caught: count("caught.txt"),
                missed: count("missed.txt"),
                timeout: count("timeout.txt"),
            },
        ))
    }
    fn improve(&self, work: &Path, home: &Path, skip: &[String]) -> Result<()> {
        let config = home.join(".claude");
        fs::create_dir_all(&config)?;
        let dest = config.join(".credentials.json");
        fs::copy(directory("CREDENTIALS_DIRECTORY")?.join("claude"), &dest)?;
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o600))?;
        let prompt = format!(
            "Improve Rust tests for {} at {}. Read .desmonika/before/mutants.out/missed.txt and diff/. Strengthen tests for genuine behavioral gaps. Keep production code, dependencies and existing tests intact. Do not edit CI, git state or reports. Only edit regular Rust files. Do not commit, push or open PRs. Verify with cargo test. The worker reruns the same mutations. Tests already failing: {skip:?}. Container mode: {}. Write a brief explanation in .desmonika/summary.md.",
            self.job.repo,
            self.job.sha,
            self.runner.in_container()
        );
        let mut cmd = self.runner.host(
            self.dir,
            &[
                "claude",
                "-p",
                "--permission-mode",
                "acceptEdits",
                "--max-budget-usd",
                "5",
                "--output-format",
                "text",
                "--allowedTools",
                "Read",
                "Glob",
                "Grep",
                "Edit",
                "MultiEdit",
                "Write",
                "TodoWrite",
                "Bash(cargo *)",
            ],
        );
        if self.dir != work {
            cmd.arg("--add-dir").arg(work);
        }
        let mut child = cmd
            .env("CLAUDE_CONFIG_DIR", &config)
            .env_remove("GH_TOKEN")
            .env_remove("NIX_CONFIG")
            .stdin(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("Claude stdin")?
            .write_all(prompt.as_bytes())?;
        let status = child.wait()?;
        fs::remove_file(dest)?;
        ensure!(status.success(), "Claude exited with {status}");
        let summary = self.dir.join(".desmonika/summary.md");
        if summary.is_file() {
            fs::copy(summary, self.reports.join("summary.md"))?;
        }
        Ok(())
    }
}
fn test(j: &Job, home: &Path, root: &Path) -> Result<V> {
    let work = home.join("checkout");
    let mut cloned = false;
    for i in 0..3 {
        if i > 0 {
            std::thread::sleep(Duration::from_secs(60));
            if work.exists() {
                fs::remove_dir_all(&work)?
            }
        }
        if Command::new("gh")
            .args(["repo", "clone", &j.repo])
            .arg(&work)
            .args(["--", "--quiet"])
            .status()?
            .success()
        {
            cloned = true;
            break;
        }
    }
    ensure!(cloned, "clone failed");
    let git = |args: &[&str]| output(Command::new("git").current_dir(&work).args(args));
    git(&["checkout", "--quiet", "--detach", &j.sha])?;
    git(&["submodule", "update", "--init", "--recursive", "--quiet"])?;
    let profile = Profile::find(&j.repo)?;
    let dir = work
        .join(profile.dir.as_deref().unwrap_or(&j.directory))
        .canonicalize()?;
    ensure!(
        dir.starts_with(&work) && dir.join("Cargo.toml").is_file(),
        "invalid workspace"
    );
    ensure!(
        !dir.join(".desmonika").exists(),
        "reserved report directory"
    );
    fs::create_dir(dir.join(".desmonika"))?;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(work.join(".git/info/exclude"))?,
        "\n.desmonika/"
    )?;
    let mut shell = vec![];
    if work.join("flake.nix").is_file() && profile.container.is_none() {
        let attr = format!(".#devShells.{}-{}", env::consts::ARCH, env::consts::OS);
        if output(Command::new("nix").current_dir(&work).args([
            "eval",
            "--json",
            &attr,
            "--apply",
            "s: s ? default",
        ]))
        .is_ok_and(|s| s.trim() == "true")
        {
            shell = vec![
                "nix".into(),
                "develop".into(),
                work.display().to_string(),
                "--command".into(),
            ]
        }
    }
    let runner = Runner::start(
        &profile,
        &Paths {
            job: &j.id,
            work: &work,
            krate: &dir,
            root,
        },
        &j.token,
        shell,
        vec![],
    )?;
    let meta: V = serde_json::from_str(&output(
        &mut runner.cargo(&dir, &["metadata", "--no-deps", "--format-version=1"]),
    )?)?;
    let workspace = Path::new(s(&meta["workspace_root"]));
    let packages = arr(&meta["packages"])
        .iter()
        .filter(|p| arr(&meta["workspace_members"]).contains(&p["id"]))
        .map(|p| {
            Path::new(s(&p["manifest_path"]))
                .strip_prefix(workspace)
                .unwrap_or(workspace)
                .display()
                .to_string()
        })
        .collect::<Vec<_>>();
    let mut extra = profile.args;
    let cfg = dir.join(".cargo/mutants.toml");
    if dir.join(".config/nextest.toml").exists() && !cfg.exists() {
        extra.extend(["--test-tool".into(), "nextest".into()]);
    }
    let nextest = extra.iter().any(|a| a.contains("nextest"))
        || fs::read_to_string(cfg).is_ok_and(|s| s.contains("nextest"));
    let db = cache::open(Path::new(CACHE))?;
    let pass = Pass {
        job: j,
        runner: &runner,
        dir: &dir,
        db: &db,
        extra,
        nextest,
        reports: root.join("reports").join(&j.id),
    };
    let mut skip = vec![];
    let (plan, before) = pass.measure(None, &mut skip)?;
    let mut res = json!({"examined":plan.names.len(),"reused":plan.hits,"before":before.missed,"caught_before":before.caught,"timeouts":before.timeout,"packages":packages});
    if before.missed > 0 {
        pass.improve(&work, home, &skip)?;
        ensure!(git(&["rev-parse", "HEAD"])?.trim() == j.sha, "HEAD changed");
        if !git(&["status", "--porcelain"])?.trim().is_empty() {
            let (_, after) = pass.measure(Some(&plan), &mut skip)?;
            git(&["add", "--all"])?;
            let mut files = json!({});
            for name in git(&["diff", "--cached", "--name-only", "-z"])?.split_terminator('\0') {
                ensure!(
                    name.ends_with(".rs")
                        && git(&["ls-files", "-s", "--", name])?.starts_with("100644 "),
                    "unsupported file change"
                );
                files[name] = json!(git(&["show", &format!(":{name}")])?);
            }
            res["files"] = files;
            res["after"] = json!(after.missed);
            res["caught_after"] = json!(after.caught);
        }
    }
    Ok(res)
}
pub fn run() -> Result<()> {
    if !Path::new(JOB).exists() {
        return Ok(());
    }
    let j: Job = serde_json::from_value(read(JOB)?)?;
    if read(RESULT).is_ok_and(|v| v["id"] == j.id) {
        return Ok(());
    }
    let root = Path::new(RESULT).parent().unwrap();
    let home = tempfile::tempdir_in(root)?;
    let mut res = if env::var_os("DESMONIKA_CHILD").is_some() {
        match test(&j, Path::new(&env::var("HOME")?), root) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{}: {e:#}", j.repo);
                json!({"error":e.to_string().chars().take(180).collect::<String>()})
            }
        }
    } else {
        let status = Command::new(env::current_exe()?)
            .arg("worker")
            .env("DESMONIKA_CHILD", "1")
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("CARGO_HOME", root.join("cargo"))
            .env("CARGO_BUILD_JOBS", "2")
            .env("GH_TOKEN", &j.token)
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "credential.https://github.com.helper")
            .env("GIT_CONFIG_VALUE_0", "!gh auth git-credential")
            .status()?;
        ensure!(status.success(), "worker subprocess failed");
        return Ok(());
    };
    res["id"] = json!(j.id);
    if serde_json::to_vec(&res)?.len() >= 2_000_000 {
        res = json!({"id":j.id,"error":"result too large"})
    }
    save(RESULT, &res)?;
    if let Ok(reports) = fs::read_dir(root.join("reports")) {
        for entry in reports.flatten() {
            if entry.path().is_dir() && stamp(entry.path()) < now() - REFRESH {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires installed git, cargo-mutants and Rust"]
    fn real_incremental_passes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        fs::create_dir(dir.join("src"))?;
        fs::create_dir(dir.join(".desmonika"))?;
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname='probe'\nversion='0.1.0'\nedition='2021'\n",
        )?;
        let git = |args: &[&str]| output(Command::new("git").current_dir(dir).args(args));
        git(&["init", "-q"])?;
        let job = Job {
            id: "fixture".into(),
            repo: "owner/repo".into(),
            branch: "main".into(),
            sha: "fixture".into(),
            tree: "fixture".into(),
            token: String::new(),
            start: now(),
            directory: ".".into(),
            files: Some(vec!["src/lib.rs".into()]),
            prior: None,
        };
        let runner = Runner::start(
            &Profile::default(),
            &Paths {
                job: &job.id,
                work: dir,
                krate: dir,
                root: dir,
            },
            "",
            vec![],
            vec![],
        )?;
        let db = cache::open(Path::new(":memory:"))?;
        let pass = Pass {
            job: &job,
            runner: &runner,
            dir,
            db: &db,
            extra: vec![],
            nextest: false,
            reports: dir.join("reports"),
        };
        let run = |code: &str, previous: Option<&Selection>| -> Result<Selection> {
            fs::write(dir.join("src/lib.rs"), code)?;
            git(&["add", "src", "Cargo.toml"])?;
            Ok(pass.measure(previous, &mut vec![])?.0)
        };
        let src = "pub fn changed(a:i32)->i32 {a+2}\npub fn caller(a:i32)->i32 {changed(a)+4}\npub fn other(a:i32)->i32 {a+3}\n";
        let initial = run(src, None)?;
        assert!(initial.names.len() > 10);
        let moved = run(&format!("\n\n{src}"), None)?;
        assert_eq!(moved.hits, initial.names.len());
        let changed = src.replace("a+2", "a+8");
        let delta = run(&changed, None)?;
        assert_eq!(delta.hits, 5);
        let tested = format!("\n{changed}#[test] fn check() {{assert_eq!(changed(0),8);}}\n");
        assert_eq!(run(&tested, Some(&delta))?.names.len(), delta.names.len());
        assert_eq!(run(&tested, None)?.hits, 0);
        fs::OpenOptions::new()
            .append(true)
            .open(dir.join("Cargo.toml"))?
            .write_all(b"\n[features]\nextra=[]\n")?;
        assert_eq!(run(&tested, None)?.hits, 0);
        Ok(())
    }
}
