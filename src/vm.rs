//! Single-use GitHub runners. Admission precedes every registration.
use super::*;
use app::Api;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    process::{Child, Stdio},
    thread::sleep,
    time::Instant,
};
fn target(kind: &str, name: &str) -> Result<String> {
    let valid = |p: &str| {
        p.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && p.bytes()
                .all(|x| x.is_ascii_alphanumeric() || b"-_.".contains(&x))
    };
    match kind {
        "repository" if name.split('/').count() == 2 && name.split('/').all(valid) => {
            Ok(format!("/repos/{name}"))
        }
        "organization" if valid(name) && !name.contains(['.', '_']) => Ok(format!("/orgs/{name}")),
        _ => bail!("invalid runner target"),
    }
}
fn admit(cfg: &V, mut get: impl FnMut(&str) -> Result<V>) -> Result<i64> {
    let org = !s(&cfg["organization"]).is_empty();
    ensure!(org == s(&cfg["repository"]).is_empty(), "choose one target");
    let private = cfg["trust"] == "private" || cfg["trust"].is_null();
    if org {
        ensure!(
            private && !s(&cfg["runnerGroup"]).is_empty(),
            "expected private named group"
        );
        let groups = get("/actions/runner-groups?per_page=100")?;
        let matches = arr(&groups["runner_groups"])
            .iter()
            .filter(|g| g["name"] == cfg["runnerGroup"])
            .collect::<Vec<_>>();
        ensure!(
            matches.len() == 1
                && matches[0]["allows_public_repositories"] == false
                && num(&matches[0]["id"]) > 0,
            "group missing, ambiguous or public"
        );
        return Ok(num(&matches[0]["id"]));
    }
    let repo = get("")?;
    if private {
        ensure!(repo["private"] == true, "expected private repository")
    } else {
        ensure!(cfg["trust"] == "public", "unknown policy");
        ensure!(
            get("/actions/permissions/fork-pr-contributor-approval")?["approval_policy"]
                == "all_external_contributors",
            "fork approval required"
        );
        let w = get("/actions/permissions/workflow")?;
        ensure!(
            w["default_workflow_permissions"] == "read"
                && w["can_approve_pull_request_reviews"] == false,
            "unsafe workflow defaults"
        );
    }
    Ok(1)
}
pub struct Guest(pub Child);
impl Guest {
    pub fn spawn(cmd: &mut Command) -> Result<Self> {
        Ok(Self(
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()?,
        ))
    }
    fn wait(&mut self, limit: Duration) -> Result<bool> {
        let t = Instant::now();
        loop {
            if self.0.try_wait()?.is_some() {
                return Ok(true);
            }
            if t.elapsed() >= limit {
                return Ok(false);
            }
            sleep(Duration::from_millis(250))
        }
    }
}
impl Drop for Guest {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            // SAFETY: this is our unreaped child.
            unsafe {
                libc::kill(self.0.id() as i32, libc::SIGTERM);
            }
            if self.wait(Duration::from_secs(10)).ok() != Some(true) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }
}
pub fn space(path: &Path, gib: i64) -> Result<()> {
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: valid NUL-terminated path and output initialized on success.
    let stat = unsafe {
        ensure!(
            libc::statvfs(name.as_ptr(), stat.as_mut_ptr()) == 0,
            "statvfs"
        );
        stat.assume_init()
    };
    ensure!(
        stat.f_bavail as u128 * stat.f_frsize as u128 >= (gib as u128) << 30,
        "insufficient disk space"
    );
    Ok(())
}
/// The guests that take their job on a disk of its own, for want of an `fw_cfg` driver: the
/// `macos` or `windows` part of the configuration, null for Linux.
fn attached(c: &V) -> &V {
    if c["windows"].is_null() {
        &c["macos"]
    } else {
        &c["windows"]
    }
}
pub fn overlay(c: &V, dir: &Path, base: &Path) -> Result<()> {
    let mut cmd = Command::new(s(&c["qemuImg"]));
    cmd.args(["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b"])
        .arg(base)
        .arg(dir.join("disk.qcow2"));
    if attached(c).is_null() {
        cmd.arg(format!("{}G", c["diskGiB"]));
    }
    ensure!(cmd.status()?.success(), "overlay creation failed");
    Ok(())
}
pub fn entry<W: Write>(tar: &mut tar::Builder<W>, name: &str, data: &[u8]) -> Result<()> {
    let mut h = tar::Header::new_ustar();
    h.set_mode(0o600);
    h.set_size(data.len() as u64);
    tar.append_data(&mut h, name, data)?;
    Ok(())
}
pub fn disk(c: &V, d: &Path, jit: &str, boot: bool) -> Result<()> {
    let guest = attached(c);
    let mut tar = tar::Builder::new(File::create(d.join("job.tar"))?);
    let mut h = tar::Header::new_ustar();
    h.set_entry_type(tar::EntryType::Directory);
    h.set_size(0);
    h.set_mode(0o700);
    h.as_mut_bytes()[..12].copy_from_slice(b"desu-ci-job/");
    h.set_cksum();
    tar.append(&h, std::io::empty())?;
    entry(
        &mut tar,
        "desu-ci-job/address",
        if boot {
            b"unset"
        } else {
            s(&c["address"]).as_bytes()
        },
    )?;
    entry(&mut tar, "desu-ci-job/jit", jit.as_bytes())?;
    for (name, path) in [
        ("runner.tar.gz", s(&guest["runner"])),
        (
            if c["windows"].is_null() {
                "run.sh"
            } else {
                "run.ps1"
            },
            s(&guest[if boot { "resumeScript" } else { "jobScript" }]),
        ),
    ] {
        let mut file = File::open(path)?;
        let mut h = tar::Header::new_ustar();
        h.set_size(file.metadata()?.len());
        h.set_mode(0o700);
        tar.append_data(&mut h, format!("desu-ci-job/{name}"), &mut file)?;
    }
    let f = tar.into_inner()?;
    f.set_len(f.metadata()?.len().next_multiple_of(1 << 20))?;
    Ok(())
}
pub fn command(c: &V, dir: &Path, snapshot: bool, offline: bool) -> Result<Command> {
    let mut cmd = Command::new(s(&c["qemu"]));
    cmd.current_dir(dir);
    let mac = &c["macos"];
    let mut args: Vec<String> = serde_json::from_value(c["qemuArgs"].clone())?;
    for arg in &mut args {
        *arg = arg
            .replace("@CPU@", &c["cpus"].to_string())
            .replace("@RAM@", &c["memoryMiB"].to_string())
            .replace("@WORK@", &dir.to_string_lossy())
            .replace("@TAP@", s(&c["tap"]))
            .replace(
                "@ADDRESS@",
                if snapshot {
                    "snapshot"
                } else {
                    s(&c["address"])
                },
            )
            .replace("@OVMF@", s(&mac["ovmfCode"]))
            .replace("@OPENCORE@", s(&mac["opencore"]));
    }
    if snapshot {
        let replace = |args: &mut Vec<String>, flag: &str, value: &str| -> Result<()> {
            let i = args
                .iter()
                .position(|a| a == flag)
                .context("missing device")?;
            *args.get_mut(i + 1).context("device option")? = value.into();
            Ok(())
        };
        if mac.is_null() {
            if offline {
                replace(&mut args, "-nic", "hubport,hubid=7,model=virtio-net-pci")?
            }
            args.extend(["-drive".into(), "file=payload,format=raw,if=virtio".into()]);
        } else {
            for a in &mut args {
                *a = a.replace("+invtsc,", "").replace(
                    "nvme,drive=disk,serial=desu-ci,addr=0xa",
                    "ide-hd,bus=sata.0,drive=disk",
                );
            }
            if offline {
                replace(&mut args, "-netdev", "hubport,id=net0,hubid=7")?
            }
            args.extend(
                [
                    "-drive",
                    "file=payload,format=raw,if=none,id=payload",
                    "-device",
                    "ide-hd,bus=sata.1,drive=payload",
                ]
                .map(String::from),
            );
        }
        args.extend([
            "-device".into(),
            format!("vmgenid,guid={}", uuid::Uuid::new_v4()),
        ]);
    }
    cmd.args(args);
    Ok(cmd)
}
fn cold(c: &V, dir: &Path, jit: &str) -> Result<Guest> {
    overlay(c, dir, Path::new(s(&c["image"])))?;
    if attached(c).is_null() {
        fs::write(dir.join("jit"), jit)?
    } else {
        if let Some(vars) = c["macos"]["ovmfVars"].as_str() {
            fs::write(dir.join("vars.fd"), fs::read(vars)?)?;
        }
        disk(c, dir, jit, false)?
    }
    Guest::spawn(&mut command(c, dir, false, false)?)
}
/// A claimed job: while held, no other runner of the pool boots a VM for it. Dropping it
/// marks the job served (a VM booted for it); `release` hands it back unserved.
struct Claim {
    file: Option<File>,
    id: u64,
    order: String,
}
impl Claim {
    fn release(mut self) {
        self.file = None;
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(f) = &mut self.file {
            let _ = f.set_len(0);
            let _ = write!(f, "{}", now());
        }
    }
}
fn claim(pool: &str, priority: u64, queue: &Path, claims: &Path) -> Result<Option<Claim>> {
    let Ok(f) = File::open(queue) else {
        return Ok(None);
    };
    let t = f
        .metadata()?
        .modified()?
        .duration_since(UNIX_EPOCH)?
        .as_secs_f64();
    if now() - t > 150. {
        return Ok(None);
    }
    let v: V = serde_json::from_reader(f)?;
    let mut jobs = vec![];
    for id in arr(&v[pool]) {
        let n = id.as_u64().filter(|x| *x > 0).context("job id")?;
        let started = v[demand::ORDER][n.to_string()].as_str().unwrap_or("");
        jobs.push((seats::key(priority, started, n), n));
    }
    // Oldest run first, the same order the host's seats are granted in.
    jobs.sort();
    for (order, n) in jobs {
        let mut handle = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(claims.join(n.to_string()))?;
        if handle.try_lock().is_err() {
            continue;
        }
        let mut last = String::new();
        handle.read_to_string(&mut last)?;
        if last.is_empty() || last.trim().parse::<f64>()? < t {
            return Ok(Some(Claim {
                file: Some(handle),
                id: n,
                order,
            }));
        }
    }
    Ok(None)
}
/// Waits for a job this pool can serve and, when the host sets a `cpuBudget`, for the seats
/// its guest needs; both stay held for the VM's life.
fn admitted(c: &V) -> Result<(Claim, Option<seats::Seats>)> {
    let (pool, root) = (s(&c["name"]), Path::new("/run/ci-claims"));
    let queue = Path::new("/run/ci-demand/jobs.json");
    let priority = c["priority"].as_u64().unwrap_or(seats::DEFAULT_PRIORITY);
    loop {
        match claim(pool, priority, queue, root)? {
            None => seats::leave(root, pool),
            Some(job) => {
                let Some(budget) = c["cpuBudget"].as_u64() else {
                    println!("Claimed {} for {pool}", job.id);
                    return Ok((job, None));
                };
                let cpus = c["cpus"].as_u64().context("cpus")?;
                let memory = c["memoryBudgetMiB"]
                    .as_u64()
                    .map(|limit| {
                        c["reservationMiB"]
                            .as_u64()
                            .context("reservationMiB")
                            .map(|size| (size, limit))
                    })
                    .transpose()?;
                match seats::take(root, pool, &job.order, cpus, budget, memory)? {
                    Some(held) => {
                        println!("Claimed {} for {pool} ({cpus} of {budget} seats)", job.id);
                        return Ok((job, Some(held)));
                    }
                    None => job.release(),
                }
            }
        }
        sleep(Duration::from_secs(3))
    }
}
/// Deregisters the runner recorded in `path`, and any left in its `stale` directory. GitHub
/// refuses (422) while it still thinks a runner is running a job, which a runner whose VM was
/// killed mid-job stays until GitHub gives up on the job; such a record is kept in `stale` and
/// retried on the next call instead of stopping the pool.
fn clean(api: &Api, path: &Path) -> Result<()> {
    let stale = path.with_extension("stale");
    if path.exists() {
        let id = read(path)?["id"].as_u64().context("runner id")?;
        fs::create_dir_all(&stale)?;
        fs::rename(path, stale.join(format!("{id}.json")))?;
    }
    if !stale.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(&stale)? {
        let file = entry?.path();
        let v = read(&file)?;
        let base = if v["target"].is_array() {
            target(s(&v["target"][0]), s(&v["target"][1]))?
        } else {
            target("repository", s(&v["repo"]))?
        };
        let id = v["id"].as_u64().context("runner id")?;
        if api.try_delete(&format!("{base}/actions/runners/{id}"))? {
            fs::remove_file(&file)?;
        } else {
            println!("Runner {id} is still busy on GitHub; deregistering it later");
        }
    }
    Ok(())
}
fn tart_delete(c: &V, name: &str) -> Result<()> {
    let tart = s(&c["tart"]);
    let _ = output(Command::new(tart).args(["stop", name]));
    output(Command::new(tart).args(["delete", name]))?;
    Ok(())
}
fn tart(c: &V, name: &str, jit: &str, ttl: Duration) -> Result<()> {
    let bin = s(&c["tart"]);
    let mut blocked = arr(&c["blockedIPv4"])
        .iter()
        .map(|x| s(x).to_string())
        .collect::<Vec<_>>();
    if let Some(path) = c["blockedIPv4File"].as_str() {
        blocked.extend(
            fs::read_to_string(path)?
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(String::from),
        );
        ensure!(!blocked.is_empty(), "empty block list")
    }
    output(Command::new(bin).args(["clone", s(&c["image"]), name]))?;
    let result = (|| -> Result<()> {
        output(Command::new(bin).args([
            "set",
            name,
            "--cpu",
            &c["cpus"].to_string(),
            "--memory",
            &c["memoryMiB"].to_string(),
        ]))?;
        let mut cmd = Command::new(bin);
        cmd.args(["run", "--no-graphics", "--net-softnet"])
            .arg(format!("--dir=runner:{}:ro", s(&c["runnerDir"])));
        if !blocked.is_empty() {
            cmd.arg(format!("--net-softnet-block={}", blocked.join(",")));
        }
        let _vm = Guest::spawn(cmd.arg(name))?;
        let start = Instant::now();
        while output(Command::new(bin).args(["exec", name, "true"])).is_err() {
            ensure!(start.elapsed().as_secs() < 300, "guest agent timeout");
            sleep(Duration::from_secs(5))
        }
        let mut exec = Guest(
            Command::new(bin)
                .args([
                    "exec",
                    "-i",
                    name,
                    "/bin/bash",
                    "-c",
                    include_str!("tart.sh"),
                ])
                .stdin(Stdio::piped())
                .spawn()?,
        );
        writeln!(exec.0.stdin.take().context("guest input")?, "{jit}")?;
        exec.wait(ttl)?;
        Ok(())
    })();
    tart_delete(c, name)?;
    result
}
pub fn run(args: &[String], apple: bool) -> Result<()> {
    // SAFETY: called at process startup before starting any threads.
    unsafe {
        libc::umask(0o077);
    }
    let c = read(args.first().context("runner config")?)?;
    let (state, token) = if apple {
        ensure!(c["trust"] == "private", "Tart requires private pool");
        (
            PathBuf::from(s(&c["stateDir"])),
            fs::read_to_string(s(&c["tokenFile"]))?.trim().to_owned(),
        )
    } else {
        (directory("STATE_DIRECTORY")?, cred("github-token")?)
    };
    fs::create_dir_all(&state)?;
    let api = Api::new(token);
    let journal = state.join("registration.json");
    clean(&api, &journal)?;
    if apple {
        let list: V = serde_json::from_str(&output(
            Command::new(s(&c["tart"])).args(["list", "--format", "json"]),
        )?)?;
        for v in arr(&list) {
            let name = s(&v["Name"]);
            if v["Source"] == "local" && name.starts_with("desu-ci-") {
                tart_delete(&c, name)?
            }
        }
    } else {
        for e in fs::read_dir(&state)? {
            let e = e?;
            if e.file_name().to_string_lossy().starts_with("job-") && e.file_type()?.is_dir() {
                fs::remove_dir_all(e.path())?
            }
        }
    }
    let _claim = if c["onDemand"] == true {
        Some(admitted(&c)?)
    } else {
        None
    };
    if !apple {
        space(&state, num(&c["minimumFreeGiB"]))?
    }
    let (kind, target_name) = if s(&c["organization"]).is_empty() {
        ("repository", s(&c["repository"]))
    } else {
        ("organization", s(&c["organization"]))
    };
    let base = target(kind, target_name)?;
    let group = admit(&c, |path| api.get(&format!("{base}{path}")))?;
    let name = format!(
        "{}-{}",
        if apple { "desu-ci" } else { s(&c["name"]) },
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    );
    let reg = api.post(
        &format!("{base}/actions/runners/generate-jitconfig"),
        json!({"name":name,"runner_group_id":group,"labels":c["labels"],"work_folder":"_work"}),
    )?;
    let id = reg["runner"]["id"].as_u64().context("registration id")?;
    save(&journal, &json!({"target":[kind,target_name],"id":id}))?;
    File::open(&journal)?.sync_all()?;
    let result = (|| -> Result<()> {
        let jit = reg["encoded_jit_config"].as_str().context("missing JIT")?;
        let ttl = Duration::from_secs(c["ttlSeconds"].as_u64().context("ttl")?);
        if apple {
            return tart(&c, &name, jit, ttl);
        }
        let work = tempfile::Builder::new().prefix("job-").tempdir_in(&state)?;
        let mut vm = if c["snapshots"] == true {
            match snapshot::resume(&c, work.path(), jit) {
                Ok(vm) => vm,
                Err(e) => {
                    eprintln!("Cold boot after restore error: {e}");
                    cold(&c, work.path(), jit)?
                }
            }
        } else {
            cold(&c, work.path(), jit)?
        };
        let start = Instant::now();
        if c["onDemand"] == true && ttl.as_secs() > 300 {
            if vm.wait(Duration::from_secs(300))? {
                report(&mut vm, work.path());
                return Ok(());
            }
            if api
                .get(&format!("{base}/actions/runners/{id}"))
                .is_ok_and(|v| v["status"] == "online" && v["busy"] == false)
            {
                println!("Retiring idle runner");
                return Ok(());
            }
        }
        vm.wait(ttl.saturating_sub(start.elapsed()))?;
        report(&mut vm, work.path());
        Ok(())
    })();
    clean(&api, &journal)?;
    result
}
/// Where a guest's job script keeps its heartbeats: `HEARTBEATS` 4 KiB slots, eight a
/// ring and the ninth one last beat when the runner exits. They sit past the payload's
/// tar on a restored guest (it ends by 66 KiB), and over the runner archive a
/// cold-booted guest has already unpacked on its job disk. The guest side is the
/// job script in the host configuration (ci/macos/run.sh); a guest that writes none
/// leaves the slots zero and nothing is printed.
const HEARTBEAT_OFFSET: u64 = 512 << 10;
const HEARTBEATS: u64 = 9;
/// Says how a guest ended: QEMU's exit status and the guest's last heartbeats. Both go
/// with the work directory otherwise, which left a guest that died mid-job unexplained.
fn report(vm: &mut Guest, work: &Path) {
    match vm.0.try_wait() {
        Ok(Some(status)) => println!("Guest exited: {status}"),
        _ => println!("Guest still running at its deadline"),
    }
    // A restored guest writes them on its payload disk, a cold-booted one on its job disk.
    let Some(disk) = [work.join("resume").join("payload"), work.join("job.tar")]
        .iter()
        .find_map(|path| File::open(path).ok())
    else {
        return;
    };
    for text in heartbeats(&disk, 4) {
        for line in text.lines() {
            println!("Guest heartbeat: {line}");
        }
    }
}
/// The newest `keep` heartbeats on a job disk, oldest first.
fn heartbeats(payload: &File, keep: usize) -> Vec<String> {
    let mut beats = Vec::new();
    for slot in 0..HEARTBEATS {
        let mut buf = vec![0u8; 4096];
        if std::os::unix::fs::FileExt::read_exact_at(
            payload,
            &mut buf,
            HEARTBEAT_OFFSET + slot * 4096,
        )
        .is_err()
        {
            continue;
        }
        let text = String::from_utf8_lossy(&buf)
            .trim_end_matches('\0')
            .trim()
            .to_owned();
        let seq = text
            .strip_prefix("seq=")
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|n| n.parse::<u64>().ok());
        if let Some(seq) = seq {
            beats.push((seq, text));
        }
    }
    beats.sort();
    let skip = beats.len().saturating_sub(keep);
    beats.into_iter().skip(skip).map(|(_, text)| text).collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn heartbeats_are_read_newest_last_from_the_ring() -> Result<()> {
        use std::os::unix::fs::FileExt;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("payload");
        let f = File::create(&path)?;
        f.set_len(1 << 20)?;
        // Ten beats into eight slots: the ring wrapped, so slots 0 and 1 hold 8 and 9.
        for seq in 0..10u64 {
            let slot = seq % 8;
            // As `dd conv=sync` writes them: one block, padded with NULs.
            let mut block = format!("seq={seq} t\nline\n").into_bytes();
            block.resize(4096, 0);
            f.write_all_at(&block, HEARTBEAT_OFFSET + slot * 4096)?;
        }
        // The runner exited: its beat sorts after the ring whichever slot is newest.
        let mut block = b"seq=999999 t\nrunner exited 1\n".to_vec();
        block.resize(4096, 0);
        f.write_all_at(&block, HEARTBEAT_OFFSET + 8 * 4096)?;
        let beats = heartbeats(&File::open(&path)?, 3);
        assert_eq!(
            beats,
            [
                "seq=8 t\nline",
                "seq=9 t\nline",
                "seq=999999 t\nrunner exited 1"
            ]
        );
        // A disk no guest wrote to has none.
        let empty = dir.path().join("empty");
        File::create(&empty)?.set_len(1 << 20)?;
        assert!(heartbeats(&File::open(&empty)?, 3).is_empty());
        Ok(())
    }
    #[test]
    fn policies() {
        let c = json!({"organization":"o","runnerGroup":"g"});
        assert!(
            admit(&c, |_| Ok(
                json!({"runner_groups":[{"id":2,"name":"g","allows_public_repositories":true}]})
            ))
            .is_err()
        );
        assert!(target("repository", "../x").is_err());
        assert!(
            admit(&json!({"repository":"o/r"}), |_| Ok(
                json!({"private":false})
            ))
            .is_err()
        );
        assert!(admit(&json!({"repository":"o/r","trust":"public"}),|_|Ok(json!({"approval_policy":"all_external_contributors","default_workflow_permissions":"read","can_approve_pull_request_reviews":false}))).is_ok())
    }
    #[test]
    fn windows_job_disk() -> Result<()> {
        let d = tempfile::tempdir()?;
        let (runner, script) = (d.path().join("runner.zip"), d.path().join("job.ps1"));
        fs::write(&runner, "zip")?;
        fs::write(&script, "ps1")?;
        let c = json!({"address":"10.203.9","windows":{"runner":runner,"jobScript":script}});
        disk(&c, d.path(), "secret", false)?;
        let mut names = Vec::new();
        for e in tar::Archive::new(File::open(d.path().join("job.tar"))?).entries()? {
            names.push(e?.path()?.to_string_lossy().into_owned());
        }
        assert_eq!(
            names,
            ["", "address", "jit", "runner.tar.gz", "run.ps1"].map(|n| format!("desu-ci-job/{n}"))
        );
        Ok(())
    }
    #[test]
    fn exclusive() -> Result<()> {
        let d = tempfile::tempdir()?;
        let q = d.path().join("jobs");
        save(&q, &json!({"pool":[123]}))?;
        let lock = claim("pool", 5, &q, d.path())?.unwrap();
        assert!(claim("pool", 5, &q, d.path())?.is_none());
        drop(lock);
        assert!(claim("pool", 5, &q, d.path())?.is_none());
        Ok(())
    }
}
