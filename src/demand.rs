use super::*;
/// The `jobs.json` key mapping each listed job id to its run's start time, which orders the
/// host's admission queue (`seats`). Pool keys are `desu-ci-*`, so it cannot collide.
pub const ORDER: &str = "_order";
fn pages(path: &str) -> Result<Vec<V>> {
    let o = output(
        Command::new("timeout")
            .args(["60", "gh", "api", "--paginate", "--slurp", path])
            .env("GH_CONFIG_DIR", directory("CREDENTIALS_DIRECTORY")?),
    )?;
    Ok(serde_json::from_str(&o)?)
}
fn repos(pools: &[V]) -> Result<HashSet<String>> {
    let mut all = HashSet::new();
    let mut orgs = HashSet::new();
    for p in pools {
        if let Some(r) = p["repository"].as_str() {
            all.insert(r.to_owned());
        }
        if let Some(org) = p["organization"]
            .as_str()
            .filter(|v| !v.is_empty() && orgs.insert(*v))
        {
            for page in pages(&format!("orgs/{org}/repos?per_page=100"))? {
                for repo in arr(&page) {
                    if repo["private"] == true && repo["archived"] == false {
                        all.insert(s(&repo["full_name"]).to_owned());
                    }
                }
            }
        }
    }
    Ok(all)
}
fn eligible(pool: &V, repo: &str, j: &V) -> bool {
    let r = s(&pool["repository"]);
    let g = s(&pool["runnerGroup"]);
    let group = s(&j["runner_group_name"]);
    let matches = if r.is_empty() {
        s(&pool["organization"]).eq_ignore_ascii_case(repo.split('/').next().unwrap())
    } else {
        r.eq_ignore_ascii_case(repo)
    };
    matches
        && (g.is_empty() || group.is_empty() || g.eq_ignore_ascii_case(group))
        && j["status"] == "queued"
        && !arr(&j["labels"]).is_empty()
        && arr(&j["labels"]).iter().all(|l| {
            arr(&pool["labels"])
                .iter()
                .any(|a| s(l).eq_ignore_ascii_case(s(a)))
        })
}
fn queued(repo: &str) -> Result<Vec<V>> {
    // Run id -> when the run (or its latest re-run attempt) started: every job of one push
    // shares it, so a project's whole fan-out queues as one batch (`seats`).
    let mut runs = HashMap::new();
    let mut jobs = vec![];
    for status in ["queued", "in_progress"] {
        for page in pages(&format!(
            "repos/{repo}/actions/runs?status={status}&per_page=100"
        ))? {
            for run in arr(&page["workflow_runs"]) {
                let started = run["run_started_at"]
                    .as_str()
                    .or(run["created_at"].as_str());
                runs.insert(num(&run["id"]), started.unwrap_or("").to_owned());
            }
        }
    }
    for (id, started) in runs {
        for page in pages(&format!("repos/{repo}/actions/runs/{id}/jobs?per_page=100"))? {
            jobs.extend(
                arr(&page["jobs"])
                    .iter()
                    .filter(|j| j["status"] == "queued")
                    .map(|j| {
                        let mut j = j.clone();
                        j[ORDER] = json!(started);
                        j
                    }),
            )
        }
    }
    Ok(jobs)
}
pub fn run(args: &[String]) -> Result<()> {
    let pools: Vec<V> = serde_json::from_value(read(args.first().context("pools")?)?)?;
    let file = directory("RUNTIME_DIRECTORY")?.join("jobs.json");
    let mut cache: HashMap<String, (f64, Vec<V>)> = HashMap::new();
    let mut pending = HashSet::new();
    let mut inventory = HashSet::new();
    let mut next = 0.;
    let mut seen = HashMap::new();
    let mut active = HashSet::new();
    let mut last = HashMap::new();
    let (tx, rx) = std::sync::mpsc::channel::<(String, Result<Vec<V>>)>();
    let mut report = false;
    loop {
        if now() >= next {
            inventory = repos(&pools)?;
            pending.clone_from(&inventory);
            cache.retain(|r, _| inventory.contains(r));
            next = now() + 60.;
            report = true;
        }
        let mut changed = false;
        for (repo, res) in rx.try_iter() {
            active.remove(&repo);
            changed = true;
            match res {
                Ok(jobs) if inventory.contains(&repo) => {
                    cache.insert(repo, (now(), jobs));
                }
                _ => {
                    eprintln!("Cannot read Actions queue for {repo}");
                    cache.remove(&repo);
                }
            }
        }
        let mut todo = vec![];
        for repo in &inventory {
            let rev = stamp(format!("/run/ci-webhook/{}", hash(repo.to_lowercase())));
            let urgent = rev != *seen.get(repo).unwrap_or(&0.);
            if (urgent || pending.contains(repo))
                && !active.contains(repo)
                && now() - last.get(repo).unwrap_or(&0.) >= 2.
            {
                todo.push((!urgent, repo.clone(), rev))
            }
        }
        todo.sort_by_key(|t| t.0);
        for (_, repo, rev) in todo.into_iter().take(3 - active.len()) {
            pending.remove(&repo);
            seen.insert(repo.clone(), rev);
            last.insert(repo.clone(), now());
            active.insert(repo.clone());
            let sender = tx.clone();
            std::thread::spawn(move || {
                let jobs = queued(&repo);
                let _ = sender.send((repo, jobs));
            });
        }
        let done = pending.is_empty() && active.is_empty();
        if changed || (report && done) {
            let mut out = json!({});
            let mut ids = HashSet::new();
            let mut order = json!({});
            for pool in &pools {
                let mut list = vec![];
                for (repo, (t, jobs)) in &cache {
                    if now() - t <= 120. {
                        for j in jobs {
                            if eligible(pool, repo, j) {
                                let id = num(&j["id"]);
                                ids.insert(id);
                                list.push(id);
                                order[id.to_string()] = j[ORDER].clone();
                            }
                        }
                    }
                }
                out[s(&pool["name"])] = json!(list);
            }
            out[ORDER] = order;
            save(&file, &out)?;
            if done {
                println!(
                    "Scanned {} repositories, {} eligible jobs",
                    inventory.len(),
                    ids.len()
                );
                report = false;
                if args.iter().any(|x| x == "--once") {
                    return Ok(());
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
#[test]
fn scope() {
    let p = json!({"organization":"foo","runnerGroup":"safe","labels":["linux"]});
    let j = json!({"status":"queued","labels":["Linux"]});
    assert!(eligible(&p, "Foo/code", &j));
    assert!(!eligible(&p, "other/code", &j));
    assert!(!eligible(
        &p,
        "foo/code",
        &json!({"status":"queued","labels":[]})
    ));
}
