use super::*;
use app::Api;
pub const DAY: f64 = 86400.;
pub const REFRESH: f64 = 30. * DAY;
/// The worker's error for a baseline that only builds for Windows.
pub const WINDOWS_ONLY: &str = "windows-only";
pub const JOB: &str = "/var/lib/desmonika/job.json";
pub const RESULT: &str = "/var/lib/desmonika-worker/result.json";
pub const CACHE: &str = "/var/lib/desmonika-worker/mutants.sqlite";
const DB: &str = "/var/lib/desmonika/history.sqlite";
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Job {
    pub id: String,
    pub repo: String,
    pub sha: String,
    pub branch: String,
    pub tree: String,
    pub start: f64,
    pub directory: String,
    pub token: String,
    pub files: Option<Vec<String>>,
    pub prior: Option<String>,
}
pub fn history(args: &[String]) -> Result<()> {
    let (mut table, mut column, mut fields, mut path) = ("queue", "queued", "repo,sha,status", DB);
    let mut limit = 30i64;
    let mut repo = None;
    let mut a = args.iter();
    while let Some(v) = a.next() {
        match v.as_str() {
            "--runs" => {
                table = "runs";
                column = "started";
                fields = "repo,sha,status,examined,reused,missed,remaining,error,id"
            }
            "--mutants" => {
                path = CACHE;
                table = "mutants";
                column = "tested";
                fields = "repo,sha,outcome,name"
            }
            "--limit" => limit = a.next().context("missing limit")?.parse()?,
            "--help" => {
                println!("history [--runs|--mutants] [--limit N] [OWNER/REPO]");
                return Ok(());
            }
            _ => {
                ensure!(!v.starts_with('-') && repo.is_none(), "unexpected argument");
                repo = Some(v)
            }
        }
    }
    if !Path::new(path).exists() {
        println!("No results yet.");
        return Ok(());
    }
    let db = Db::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt=db.prepare(&format!("SELECT datetime({column},'unixepoch'),{fields} FROM {table} WHERE (? IS NULL OR repo=? COLLATE NOCASE) ORDER BY {column} DESC LIMIT ?"))?;
    println!("UTC\t{}", fields.replace(',', "\t"));
    let count = stmt.column_count();
    let mut rows = stmt.query(params![repo, repo, limit])?;
    while let Some(row) = rows.next()? {
        let mut vals = vec![];
        for i in 0..count {
            use rusqlite::types::Value::*;
            vals.push(match row.get(i)? {
                Integer(n) => n.to_string(),
                Text(t) => t,
                Real(n) => n.to_string(),
                _ => "-".into(),
            })
        }
        println!("{}", vals.join("\t"))
    }
    Ok(())
}
fn init(db: &Db) -> Result<()> {
    db.execute_batch(include_str!("history.sql"))?;
    for column in ["examined", "reused"] {
        if !db.table_exists(None, "runs")? {
            bail!("missing runs")
        }
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('runs') WHERE name=?)",
            [column],
            |r| r.get::<_, bool>(0),
        )? {
            db.execute_batch(&format!("ALTER TABLE runs ADD COLUMN {column} INTEGER"))?
        }
    }
    Ok(())
}
fn idle() -> bool {
    let d = "/run/ci-demand/jobs.json";
    let c = "/run/hub-capacity/capacity.json";
    [d, c].iter().all(|p| now() - stamp(p) < 150.)
        && read(d).ok().is_some_and(|v| {
            v.as_object()
                .is_some_and(|q| q.values().all(|a| a.as_array().is_some_and(Vec::is_empty)))
        })
        && read(c)
            .ok()
            .and_then(|v| v["sccache_free"].as_f64())
            .unwrap_or_default()
            >= 3.
        && glob::glob("/sys/fs/cgroup/system.slice/ci-runner-*.service/cgroup.procs")
            .unwrap()
            .flatten()
            .all(|p| fs::read_to_string(p).is_ok_and(|v| v.lines().count() <= 1))
}
fn scope(files: &[V]) -> Option<Vec<String>> {
    if files.is_empty() || files.len() >= 300 {
        return None;
    }
    let mut list = vec![];
    for f in files {
        let name = s(&f["filename"]);
        if name.ends_with(".md") || name.ends_with(".rst") {
            continue;
        }
        if !matches!(s(&f["status"]), "added" | "modified")
            || !name.ends_with(".rs")
            || name.split('/').any(|p| p == "tests")
            || name.ends_with("/tests.rs")
            || name.ends_with("build.rs")
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || "_./-".contains(c))
        {
            return None;
        }
        list.push(name.to_string())
    }
    if list.len() > 64 { None } else { Some(list) }
}
fn record(
    db: &Db,
    repo: &str,
    branch: &str,
    sha: &str,
    pushed: &str,
    commits: &[String],
) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    for c in commits {
        tx.execute(
            "INSERT OR IGNORE INTO queue(repo,sha,branch,queued) VALUES(?,?,?,?)",
            params![repo, c, branch, now()],
        )?;
    }
    if !commits.is_empty() {
        tx.execute("UPDATE queue SET status='superseded' WHERE repo=? AND sha!=? AND status IN ('queued','refresh','weekly')",params![repo,sha])?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO heads VALUES(?,?,?,?,?)",
        params![repo, branch, sha, pushed, now()],
    )?;
    tx.commit()?;
    Ok(())
}
fn ingest(db: &Db, gh: &Api, meta: &V) -> Result<()> {
    let repo = s(&meta["full_name"]);
    let branch = s(&meta["default_branch"]);
    let pushed = s(&meta["pushed_at"]);
    let old = db
        .query_row(
            "SELECT sha,branch,pushed,checked FROM heads WHERE repo=?",
            [repo],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, f64>(3)?,
                ))
            },
        )
        .optional()?;
    let rev = stamp(format!(
        "/run/ci-webhook/push-{}",
        hash(repo.to_lowercase())
    ));
    if old
        .as_ref()
        .is_some_and(|(_, b, p, t)| b == branch && p == pushed && *t >= rev && now() - t < DAY)
    {
        return Ok(());
    }
    let head = gh.get(&format!(
        "/repos/{repo}/commits/{}",
        urlencoding::encode(branch)
    ))?;
    let sha = head["sha"].as_str().context("missing SHA")?;
    let mut list = vec![];
    match old {
        Some((last, _, _, _)) if last != sha => {
            for i in 1.. {
                let data = match gh.get(&format!(
                    "/repos/{repo}/compare/{last}...{sha}?per_page=100&page={i}"
                )) {
                    Ok(d) => d,
                    Err(e)
                        if matches!(
                            e.downcast_ref::<ureq::Error>(),
                            Some(ureq::Error::Status(404 | 409, _))
                        ) =>
                    {
                        break;
                    }
                    Err(e) => return Err(e),
                };
                let commits = arr(&data["commits"]);
                list.extend(commits.iter().map(|c| s(&c["sha"]).to_string()));
                if commits.len() < 100 {
                    break;
                }
            }
            if !list.iter().any(|c| c == sha) {
                list.push(sha.into())
            }
        }
        None if meta["fork"] != true => list.push(sha.into()),
        _ => {}
    }
    record(db, repo, branch, sha, pushed, &list)
}
fn refresh(db: &Db, t: f64) -> Result<()> {
    db.execute("UPDATE queue SET queued=?,status='refresh' WHERE status IN ('tested','cached','documentation')
AND EXISTS (SELECT 1 FROM heads h WHERE h.repo=queue.repo AND h.sha=queue.sha)
AND NOT EXISTS (SELECT 1 FROM runs r WHERE r.repo=queue.repo AND r.scope='null' AND r.started>?)",params![t,t-REFRESH])?;
    db.execute("UPDATE queue SET queued=?,status='queued' WHERE status='failed' AND EXISTS (SELECT 1 FROM heads h WHERE h.repo=queue.repo AND h.sha=queue.sha)
AND NOT EXISTS (SELECT 1 FROM runs r WHERE r.repo=queue.repo AND r.sha=queue.sha AND r.started>?)",params![t,t-DAY])?;
    Ok(())
}
fn publish(j: &Job, res: &V) -> Result<()> {
    let gh = Api::new(Api::repo(&j.repo, true)?);
    let base = format!("/repos/{}", j.repo);
    let branch = format!("desmonika/mutations-{}", &j.sha[..12]);
    if gh
        .pages(&format!("{base}/pulls?state=open"), usize::MAX)?
        .iter()
        .any(|p| {
            ["desmonika/mutations-", "mutq/"]
                .iter()
                .any(|x| s(&p["head"]["ref"]).starts_with(x))
        })
    {
        return Ok(());
    }
    if gh.get(&format!(
        "{base}/commits/{}",
        urlencoding::encode(&j.branch)
    ))?["sha"]
        != j.sha
    {
        return Ok(());
    }
    let valid = regex::Regex::new(r"^(?:[\w-]+/)*[\w-]+\.rs$")?;
    let mut entries = vec![];
    for (path, v) in res["files"].as_object().context("files")? {
        ensure!(
            valid.is_match(path)
                && !path.ends_with("build.rs")
                && v.as_str().is_some_and(|c| c.len() <= 250000),
            "unsafe patch"
        );
        entries.push(json!({"path":path,"mode":"100644","type":"blob","content":v}))
    }
    let post = |path: &str, b: V| gh.post(&format!("{base}{path}"), b);
    let tree = post("/git/trees", json!({"base_tree":j.tree,"tree":entries}))?;
    let title = "Strengthen Rust tests against surviving mutants";
    let commit = post(
        "/git/commits",
        json!({"message":title,"tree":tree["sha"],"parents":[j.sha]}),
    )?;
    if let Err(e) = post(
        "/git/refs",
        json!({"ref":format!("refs/heads/{branch}"),"sha":commit["sha"]}),
    ) && gh.get(&format!("{base}/commits/{branch}"))?["commit"]["tree"]["sha"] != tree["sha"]
    {
        return Err(e);
    }
    post(
        "/pulls",
        json!({"head":branch,"base":j.branch,"title":title,"draft":true,"body":format!("cargo-mutants on {}\n\nMissed: {} → {}. Both passes used the same scope. Please review generated changes.",j.sha,num(&res["before"]),num(&res["after"]))}),
    )?;
    Ok(())
}
fn finish(db: &Db, repos: &HashSet<String>) -> Result<()> {
    let j: Job = serde_json::from_value(read(JOB)?)?;
    let mut res = V::Null;
    if fs::symlink_metadata(RESULT).is_ok_and(|m| m.is_file() && m.len() < 2_000_000) {
        res = read(RESULT).unwrap_or_default()
    }
    if res["id"] != j.id {
        if now() - j.start < 14400. {
            return Ok(());
        }
        res = json!({"error":"timeout"})
    }
    let ok = res["error"].is_null() && res["before"].is_number();
    if ok
        && repos.contains(&j.repo)
        && res["files"].as_object().is_some_and(|m| !m.is_empty())
        && res["after"].is_number()
        && num(&res["after"]) < num(&res["before"])
        && num(&res["caught_after"]) > num(&res["caught_before"])
        && let Err(e) = publish(&j, &res)
    {
        eprintln!("Publication failed: {e}");
        res["error"] = json!("publication failed")
    }
    let tx = db.unchecked_transaction()?;
    if ok {
        if num(&res["timeouts"]) == 0 {
            tx.execute(
                "INSERT OR REPLACE INTO cache VALUES(?,?,?,?)",
                params![j.repo, j.tree, j.sha, now()],
            )?;
        }
        for pkg in arr(&res["packages"]) {
            tx.execute(
                "INSERT OR REPLACE INTO packages VALUES(?,?,?,?)",
                params![j.repo, s(pkg), j.sha, now()],
            )?;
        }
    }
    let state = if ok {
        "tested"
    } else if res["error"] == WINDOWS_ONLY {
        // Not retried daily like "failed"; see still_windows_only.
        "unsupported"
    } else {
        "failed"
    };
    tx.execute("UPDATE runs SET finished=?,status=?,missed=?,remaining=?,error=?,reused=?,examined=? WHERE id=?",params![now(),state,res["before"].as_i64(),res["after"].as_i64(),res["error"].as_str(),res["reused"].as_i64(),res["examined"].as_i64(),j.id])?;
    tx.execute(
        "UPDATE queue SET status=? WHERE repo=? AND sha=?",
        params![state, j.repo, j.sha],
    )?;
    tx.commit()?;
    fs::remove_file(JOB)?;
    println!("{} {} {state}", j.repo, j.sha);
    Ok(())
}
/// Files that can change which targets a crate builds for.
fn build_input(name: &str) -> bool {
    matches!(
        name.rsplit('/').next(),
        Some("Cargo.toml" | "Cargo.lock" | "build.rs" | "rust-toolchain" | "rust-toolchain.toml")
    ) || name.starts_with(".cargo/")
        || name.contains("/.cargo/")
}
/// Whether `sha` should be skipped because the repository's last finished run
/// found it Windows-only: for REFRESH after that run, unless the commits since
/// touch a build input. `compare` fetches GitHub's comparison from that run's SHA.
fn still_windows_only(
    db: &Db,
    repo: &str,
    sha: &str,
    compare: impl FnOnce(&str) -> Result<V>,
) -> Result<bool> {
    let last = db
        .query_row(
            "SELECT sha,status,finished FROM runs WHERE repo=? AND finished IS NOT NULL ORDER BY finished DESC LIMIT 1",
            [repo],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)?)),
        )
        .optional()?;
    let Some((last, status, finished)) = last else {
        return Ok(false);
    };
    if status != "unsupported" || finished <= now() - REFRESH {
        return Ok(false);
    }
    if last == sha {
        return Ok(true);
    }
    let data = compare(&last)?;
    let files = arr(&data["files"]);
    Ok(data["status"] == "ahead"
        && files.len() < 300
        && !files.iter().any(|f| build_input(s(&f["filename"]))))
}
fn launch(db: &Db, repo: &str, sha: &str, branch: &str, status: &str) -> Result<bool> {
    let token = Api::repo(repo, false)?;
    let gh = Api::new(token.clone());
    let base = format!("/repos/{repo}");
    let head = gh.get(&format!("{base}/commits/{sha}"))?;
    let tree = head["commit"]["tree"]["sha"].as_str().context("tree")?;
    let skip = |reason: &str| -> Result<bool> {
        db.execute(
            "UPDATE queue SET status=? WHERE repo=? AND sha=?",
            params![reason, repo, sha],
        )?;
        Ok(false)
    };
    if still_windows_only(db, repo, sha, |last| {
        gh.get(&format!("{base}/compare/{last}...{sha}"))
    })? {
        return skip("unsupported");
    }
    let prior = db
        .query_row(
            "SELECT sha FROM runs WHERE repo=? AND status='tested' ORDER BY finished DESC LIMIT 1",
            [repo],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let mut files = None;
    if status != "refresh" {
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cache WHERE repo=? AND tree=? AND tested>?)",
            params![repo, tree, now() - REFRESH],
            |r| r.get::<_, bool>(0),
        )? {
            return skip("cached");
        }
        if let Some(prev) = prior.as_ref().filter(|p| *p != sha) {
            let data = gh.get(&format!("{base}/compare/{prev}...{sha}"))?;
            if data["status"] == "ahead" {
                files = scope(arr(&data["files"]));
                if files.as_ref().is_some_and(Vec::is_empty) {
                    return skip("documentation");
                }
            }
        }
    }
    let listing = gh.get(&format!("{base}/git/trees/{tree}?recursive=1"))?;
    let manifest = arr(&listing["tree"])
        .iter()
        .filter(|v| v["type"] == "blob")
        .map(|v| s(&v["path"]))
        .filter(|p| {
            p.split('/').next_back() == Some("Cargo.toml")
                && !p
                    .split('/')
                    .any(|x| matches!(x, "vendor" | "target" | "node_modules"))
        })
        .min_by_key(|p| (p.matches('/').count(), *p));
    let Some(m) = manifest else {
        return skip("no Cargo.toml");
    };
    let dir = m.rsplit_once('/').map_or(".", |x| x.0);
    if dir != "." {
        files = None
    }
    let j = Job {
        id: uuid::Uuid::new_v4().simple().to_string(),
        repo: repo.into(),
        sha: sha.into(),
        branch: branch.into(),
        tree: tree.into(),
        start: now(),
        token,
        directory: dir.into(),
        prior,
        files,
    };
    let tx = db.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO runs(id,repo,sha,started,scope,status) VALUES(?,?,?,?,?,'running')",
        params![j.id, repo, sha, j.start, serde_json::to_string(&j.files)?],
    )?;
    tx.execute(
        "UPDATE queue SET status='running' WHERE repo=? AND sha=?",
        params![repo, sha],
    )?;
    save(JOB, &json!(j))?;
    tx.commit()?;
    println!("Started {repo} {sha}");
    Ok(true)
}
pub fn run(args: &[String]) -> Result<()> {
    let check = args.iter().any(|x| x == "--check");
    let db = if check {
        Db::open_in_memory()?
    } else {
        Db::open(DB)?
    };
    init(&db)?;
    if !check && !Path::new(JOB).exists() {
        db.execute_batch("UPDATE queue SET status='queued' WHERE status='running';UPDATE runs SET status='interrupted' WHERE status='running';")?;
    }
    let mut repos = HashSet::new();
    Api::each(args, true, |gh, meta| {
        if meta["disabled"] != true && meta["archived"] != true && num(&meta["size"]) > 0 {
            let r = s(&meta["full_name"]);
            repos.insert(r.to_string());
            if !check && let Err(e) = ingest(&db, gh, meta) {
                eprintln!("{r} discovery: {e}")
            }
        }
        Ok(())
    })?;
    println!("Connected repositories {}", repos.len());
    if check {
        return Ok(());
    }
    refresh(&db, now())?;
    if Path::new(JOB).exists() {
        finish(&db, &repos)?
    }
    if !Path::new(JOB).exists() && idle() {
        let mut q = db.prepare(
            "SELECT repo,sha,branch,status FROM queue q WHERE status IN ('queued','refresh')
ORDER BY status, EXISTS(SELECT 1 FROM runs r WHERE r.repo=q.repo AND r.sha=q.sha),
NOT EXISTS(SELECT 1 FROM queue q2 WHERE q2.repo=q.repo AND q2.sha!=q.sha),queued",
        )?;
        let jobs = q
            .query_map([], |r| {
                Ok([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?])
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for [repo, sha, branch, status] in jobs {
            if !idle() {
                break;
            }
            if !repos.contains(&repo) {
                continue;
            }
            match launch(&db, &repo, &sha, &branch, &status) {
                Ok(true) => break,
                Err(e) => eprintln!("{repo} dispatch: {e}"),
                _ => {}
            }
        }
    }
    Ok(())
}
#[test]
fn windows_only_skips() -> Result<()> {
    let db = Db::open_in_memory()?;
    init(&db)?;
    let none = |_: &str| -> Result<V> { panic!("no comparison expected") };
    assert!(!still_windows_only(&db, "x", "a", none)?);
    db.execute(
        "INSERT INTO runs(id,repo,sha,started,finished,scope,status) VALUES('1','x','a',?1,?1,'null','unsupported')",
        [now()],
    )?;
    assert!(still_windows_only(&db, "x", "a", none)?);
    let ahead = |files: &[&str]| {
        let files: Vec<V> = files.iter().map(|f| json!({"filename": f})).collect();
        move |last: &str| -> Result<V> {
            assert_eq!(last, "a");
            Ok(json!({"status": "ahead", "files": files}))
        }
    };
    assert!(still_windows_only(
        &db,
        "x",
        "b",
        ahead(&["src/lib.rs", "README.md"])
    )?);
    for input in [
        "Cargo.toml",
        "crate/Cargo.lock",
        "crate/build.rs",
        ".cargo/config.toml",
        "rust-toolchain.toml",
    ] {
        assert!(
            !still_windows_only(&db, "x", "b", ahead(&[input]))?,
            "{input}"
        );
    }
    assert!(!still_windows_only(&db, "x", "b", |_| Ok(
        json!({"status": "diverged", "files": []})
    ))?);
    // Thirty days on, it gets another try.
    db.execute("UPDATE runs SET finished=?", [now() - REFRESH - 1.])?;
    assert!(!still_windows_only(&db, "x", "a", none)?);
    // A later ordinary failure means the last word is no longer "Windows-only".
    db.execute(
        "INSERT INTO runs(id,repo,sha,started,finished,scope,status) VALUES('2','x','c',?1,?1,'null','failed')",
        [now()],
    )?;
    assert!(!still_windows_only(&db, "x", "c", none)?);
    Ok(())
}
#[test]
fn ledger() -> Result<()> {
    let db = Db::open_in_memory()?;
    init(&db)?;
    init(&db)?;
    record(&db, "x", "main", "b", "", &["a".into(), "b".into()])?;
    db.execute_batch("UPDATE queue SET status='tested' WHERE sha='b'; INSERT INTO runs(id,repo,sha,started,scope,status) VALUES('id','x','b',100,'null','tested')")?;
    let state = |sha: &str| {
        db.query_row("SELECT status FROM queue WHERE sha=?", [sha], |r| {
            r.get::<_, String>(0)
        })
    };
    assert_eq!(state("a")?, "superseded");
    refresh(&db, 100. + REFRESH - 1.)?;
    assert_eq!(state("b")?, "tested");
    refresh(&db, 100. + REFRESH)?;
    assert_eq!(state("b")?, "refresh");
    Ok(())
}
