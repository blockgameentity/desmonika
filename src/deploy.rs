//! Deployment gate and Nix fetch tokens.
//!
//! `deploy OWNER/REPO` moves the deploy branch (default `deploy`) to the head
//! of the source branch (default `main`) once every required workflow
//! (default `.github/workflows/check.yml`) has passed on that commit. Machines
//! that pull the deploy branch (comin) therefore only ever see commits that
//! passed CI. Only the current head is considered: a newer push supersedes a
//! pending or failed one, and the ref is moved without force, so a rewritten
//! source branch is refused rather than deployed.
//!
//! `nix-tokens FILE` writes a nix.conf fragment with one read-only
//! installation token per installed owner, for evaluating flakes with private
//! inputs. The tokens expire after an hour; refresh the file more often.
use super::*;
use app::Api;

const STATE: &str = "/var/lib/desmonika/deploy.json";

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Pass,
    /// A required workflow finished without succeeding: (path, conclusion).
    Fail(String, String),
    /// Not every required workflow has finished (or started) yet.
    Wait,
}

/// The verdict for one commit from its workflow runs (`/actions/runs` entries).
/// Of several runs of one workflow, the newest (highest id) counts.
pub fn verdict(runs: &[V], required: &[String]) -> Verdict {
    let mut waiting = false;
    for path in required {
        let Some(run) = runs
            .iter()
            .filter(|r| s(&r["path"]) == path)
            .max_by_key(|r| num(&r["id"]))
        else {
            waiting = true;
            continue;
        };
        if s(&run["status"]) != "completed" {
            waiting = true;
        } else if s(&run["conclusion"]) != "success" {
            return Verdict::Fail(path.clone(), s(&run["conclusion"]).into());
        }
    }
    if waiting {
        Verdict::Wait
    } else {
        Verdict::Pass
    }
}

struct Args {
    repo: String,
    from: String,
    to: String,
    workflows: Vec<String>,
}

fn parse(args: &[String]) -> Result<Args> {
    let mut a = args.iter();
    let (mut repo, mut from, mut to, mut workflows) =
        (None, "main".to_string(), "deploy".to_string(), vec![]);
    while let Some(v) = a.next() {
        match v.as_str() {
            "--from" => from = a.next().context("missing --from")?.clone(),
            "--to" => to = a.next().context("missing --to")?.clone(),
            "--workflow" => workflows.push(a.next().context("missing --workflow")?.clone()),
            _ => {
                ensure!(
                    !v.starts_with('-') && repo.is_none(),
                    "unexpected argument {v}"
                );
                repo = Some(v.clone())
            }
        }
    }
    let repo = repo
        .filter(|r| r.split_once('/').is_some())
        .context("usage: deploy OWNER/REPO [--from main] [--to deploy] [--workflow PATH]...")?;
    ensure!(from != to, "--from and --to must differ");
    if workflows.is_empty() {
        workflows.push(".github/workflows/check.yml".into())
    }
    Ok(Args {
        repo,
        from,
        to,
        workflows,
    })
}

/// Print only when the outcome for this repository changed, so a timer that
/// runs every few minutes does not repeat itself in the journal.
fn report(repo: &str, sha: &str, message: &str) -> Result<()> {
    let mut state = read(STATE).unwrap_or_else(|_| json!({}));
    let line = format!("{sha} {message}");
    if s(&state[repo]) != line {
        println!("{repo}: {message} ({})", &sha[..sha.len().min(12)]);
        state[repo] = json!(line);
        save(STATE, &state)?
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    let a = parse(args)?;
    let gh = Api::new(Api::scoped(
        &a.repo,
        json!({"actions":"read","contents":"write"}),
    )?);
    let r = &a.repo;
    let head =
        s(&gh.get(&format!("/repos/{r}/git/ref/heads/{}", a.from))?["object"]["sha"]).to_string();
    ensure!(head.len() == 40, "no head for {r} {}", a.from);
    let current = match gh.get(&format!("/repos/{r}/git/ref/heads/{}", a.to)) {
        Ok(v) => Some(s(&v["object"]["sha"]).to_string()),
        Err(e)
            if matches!(
                e.downcast_ref::<ureq::Error>(),
                Some(ureq::Error::Status(404, _))
            ) =>
        {
            None
        }
        Err(e) => return Err(e),
    };
    if current.as_deref() == Some(head.as_str()) {
        return report(r, &head, &format!("{} is deployed", a.from));
    }
    let runs = gh.get(&format!(
        "/repos/{r}/actions/runs?head_sha={head}&branch={}&event=push&per_page=100",
        urlencoding::encode(&a.from)
    ))?;
    match verdict(arr(&runs["workflow_runs"]), &a.workflows) {
        Verdict::Wait => report(r, &head, "waiting for CI"),
        Verdict::Fail(path, conclusion) => {
            report(r, &head, &format!("not deployed: {path} {conclusion}"))
        }
        Verdict::Pass => {
            let to = &a.to;
            let moved = match &current {
                None => gh.post(
                    &format!("/repos/{r}/git/refs"),
                    json!({"ref": format!("refs/heads/{to}"), "sha": head}),
                ),
                Some(_) => gh.patch(
                    &format!("/repos/{r}/git/refs/heads/{to}"),
                    json!({"sha": head, "force": false}),
                ),
            };
            match moved {
                Ok(_) => report(r, &head, &format!("{to} moved to {}", a.from)),
                // Not a fast-forward: the source branch was rewritten.
                Err(e)
                    if matches!(
                        e.downcast_ref::<ureq::Error>(),
                        Some(ureq::Error::Status(422, _))
                    ) =>
                {
                    report(
                        r,
                        &head,
                        &format!("refused: {} is not a fast-forward of {to}", a.from),
                    )?;
                    bail!(
                        "{r}: {} is not a fast-forward of {to}; move it by hand if intended",
                        a.from
                    )
                }
                Err(e) => Err(e),
            }
        }
    }
}

pub fn tokens(args: &[String]) -> Result<()> {
    let [out] = args else {
        bail!("usage: nix-tokens FILE")
    };
    let app = Api::app()?;
    let mut entries = vec![];
    for i in app.pages("/app/installations", usize::MAX)? {
        if !i["suspended_at"].is_null() || i["permissions"]["contents"].is_null() {
            continue;
        }
        let login = s(&i["account"]["login"]);
        ensure!(
            !login.is_empty() && login.chars().all(|c| c.is_alphanumeric() || c == '-'),
            "unexpected account name"
        );
        let token = app.install(num(&i["id"]), json!({"permissions":{"contents":"read"}}))?;
        entries.push(format!("github.com/{login}={token}"));
    }
    ensure!(!entries.is_empty(), "no installation with contents access");
    let out = Path::new(out);
    let tmp = out.with_extension("tmp");
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        writeln!(f, "access-tokens = {}", entries.join(" "))?;
    }
    fs::rename(tmp, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wr(id: i64, path: &str, status: &str, conclusion: Option<&str>) -> V {
        json!({"id": id, "path": path, "status": status, "conclusion": conclusion})
    }
    fn req() -> Vec<String> {
        vec![".github/workflows/check.yml".into()]
    }
    const CHECK: &str = ".github/workflows/check.yml";

    #[test]
    fn passes_when_required_workflow_succeeded() {
        let runs = [
            wr(1, CHECK, "completed", Some("success")),
            wr(
                2,
                ".github/workflows/update.yml",
                "completed",
                Some("failure"),
            ),
        ];
        assert_eq!(verdict(&runs, &req()), Verdict::Pass);
    }
    #[test]
    fn waits_until_a_run_exists_and_finishes() {
        assert_eq!(verdict(&[], &req()), Verdict::Wait);
        assert_eq!(
            verdict(&[wr(1, CHECK, "in_progress", None)], &req()),
            Verdict::Wait
        );
        assert_eq!(
            verdict(&[wr(1, CHECK, "queued", None)], &req()),
            Verdict::Wait
        );
    }
    #[test]
    fn fails_on_any_other_conclusion() {
        for c in [
            "failure",
            "cancelled",
            "timed_out",
            "startup_failure",
            "skipped",
        ] {
            assert_eq!(
                verdict(&[wr(1, CHECK, "completed", Some(c))], &req()),
                Verdict::Fail(CHECK.into(), c.into())
            );
        }
    }
    #[test]
    fn newest_run_counts() {
        let rerun = [
            wr(1, CHECK, "completed", Some("failure")),
            wr(2, CHECK, "completed", Some("success")),
        ];
        assert_eq!(verdict(&rerun, &req()), Verdict::Pass);
        let pending = [
            wr(1, CHECK, "completed", Some("success")),
            wr(2, CHECK, "in_progress", None),
        ];
        assert_eq!(verdict(&pending, &req()), Verdict::Wait);
    }
    #[test]
    fn every_required_workflow_must_pass() {
        let both = vec![CHECK.to_string(), ".github/workflows/vm.yml".into()];
        let runs = [wr(1, CHECK, "completed", Some("success"))];
        assert_eq!(verdict(&runs, &both), Verdict::Wait);
    }
    #[test]
    fn arguments() {
        let a = parse(&["o/r".into()]).unwrap();
        assert_eq!((a.from.as_str(), a.to.as_str()), ("main", "deploy"));
        assert_eq!(a.workflows, req());
        assert!(parse(&[]).is_err());
        assert!(parse(&["norepo".into()]).is_err());
        assert!(parse(&["o/r".into(), "--to".into(), "main".into()]).is_err());
    }
}
