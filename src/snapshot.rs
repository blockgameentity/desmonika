//! Offline migration streams with fresh writable overlays and job disks.
use super::*;
use std::{
    fs::File,
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    os::unix::{
        fs::{FileExt, MetadataExt},
        net::UnixStream,
    },
    thread::sleep,
    time::Instant,
};
use vm::Guest;
const ROOT: &str = "/var/lib/ci-snapshots";
fn template(c: &V) -> Result<PathBuf> {
    let mut digest = Sha256::new();
    digest.update(include_bytes!("vm.rs"));
    digest.update(include_bytes!("snapshot.rs"));
    digest.update(fs::read("/proc/sys/kernel/osrelease")?);
    for k in ["qemu", "qemuArgs", "cpus", "memoryMiB", "diskGiB", "guest"] {
        digest.update(c[k].to_string());
    }
    let mut files = vec![s(&c["image"])];
    if let Some(m) = c["macos"].as_object() {
        files.extend(m.values().map(s))
    }
    for path in files {
        let meta = fs::metadata(path)?;
        digest.update(format!(
            "{path}:{}:{}:{}:{}",
            meta.ino(),
            meta.size(),
            meta.mtime(),
            meta.mtime_nsec()
        ));
    }
    Ok(Path::new(ROOT).join(&hex::encode(digest.finalize())[..24]))
}
fn payload(d: &Path, c: &V, jit: Option<&str>) -> Result<()> {
    fs::write(d.join("jit"), "unused")?;
    let mut f = File::create(d.join("payload"))?;
    f.set_len(1 << 20)?;
    f.write_all(b"DESUWAIT")?;
    if let Some(jit) = jit {
        f.seek(SeekFrom::Start(512))?;
        f.write_all(b"DESUJOB")?;
        f.seek(SeekFrom::Start(1024))?;
        let mut tar = tar::Builder::new(f);
        let mut seed = [0u8; 64];
        std::io::Read::read_exact(&mut File::open("/dev/urandom")?, &mut seed)?;
        let t = chrono::Utc::now();
        for (name, value) in [
            ("jit", jit),
            ("address", s(&c["address"])),
            ("epoch", &t.timestamp().to_string()),
            ("utc", &t.format("%m%d%H%M%Y.%S").to_string()),
        ] {
            vm::entry(&mut tar, &format!("desu-job/{name}"), value.as_bytes())?
        }
        vm::entry(&mut tar, "desu-job/seed", &seed)?;
        if let Some(script) = c["macos"]["jobScript"].as_str() {
            vm::entry(&mut tar, "desu-job/run.sh", &fs::read(script)?)?
        }
        ensure!(
            tar.into_inner()?.stream_position()? <= 1024 + 65536,
            "payload too large"
        );
    }
    Ok(())
}
fn wait(guest: &mut Guest, d: &Path, expected: &[u8], timeout: u64) -> Result<()> {
    let f = File::open(d.join("payload"))?;
    let mut buf = vec![0; expected.len()];
    let start = Instant::now();
    while start.elapsed().as_secs() < timeout && guest.0.try_wait()?.is_none() {
        f.read_exact_at(&mut buf, 0)?;
        if buf == expected {
            return Ok(());
        }
        sleep(Duration::from_millis(100));
    }
    bail!("guest handshake timeout")
}
struct Monitor(BufReader<UnixStream>);
impl Monitor {
    fn connect(d: &Path) -> Result<Self> {
        let path = d.join("monitor");
        let start = Instant::now();
        let sock = loop {
            match UnixStream::connect(&path) {
                Ok(s) => break s,
                Err(e) if start.elapsed().as_secs() >= 25 => return Err(e.into()),
                _ => sleep(Duration::from_millis(25)),
            }
        };
        fs::remove_file(path)?;
        sock.set_read_timeout(Some(Duration::from_secs(60)))?;
        let mut q = Self(BufReader::new(sock));
        q.read()?;
        q.issue("qmp_capabilities", json!({}))?;
        Ok(q)
    }
    fn read(&mut self) -> Result<V> {
        let mut line = String::new();
        self.0.read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    }
    fn issue(&mut self, cmd: &str, args: V) -> Result<V> {
        writeln!(
            self.0.get_mut(),
            "{}",
            json!({"execute":cmd,"arguments":args})
        )?;
        loop {
            let v = self.read()?;
            if let Some(err) = v.get("error") {
                bail!("QMP {cmd}: {err}")
            }
            if let Some(ret) = v.get("return") {
                return Ok(ret.clone());
            }
        }
    }
    /// Logs the guest's lifecycle events until QEMU closes the socket. QEMU says why a
    /// guest stopped (`guest-shutdown`, `guest-reset`, `guest-panic`, a host signal) only
    /// here, so without it a guest that dies mid-job leaves no trace of how.
    fn watch(self) {
        let mut reader = self.0;
        let _ = reader.get_ref().set_read_timeout(None);
        std::thread::spawn(move || {
            let mut line = String::new();
            while matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
                if let Ok(v) = serde_json::from_str::<V>(&line)
                    && let Some(event) = v["event"].as_str()
                    && matches!(
                        event,
                        "SHUTDOWN" | "RESET" | "POWERDOWN" | "GUEST_PANICKED" | "GUEST_CRASHLOADED"
                    )
                {
                    println!("Guest event {event} {}", v["data"]);
                }
                line.clear();
            }
        });
    }
}
fn start(c: &V, d: &Path, offline: bool, incoming: Option<&Path>) -> Result<Guest> {
    let mut cmd = vm::command(c, d, true, offline)?;
    if let Some(t) = incoming {
        cmd.arg("-incoming")
            .arg(format!("file:{}/memory", t.display()));
    }
    Guest::spawn(cmd.args(["-qmp", "unix:monitor,server=on,wait=off"]))
}
fn capture(c: &V, d: &Path) -> Result<()> {
    vm::overlay(c, d, Path::new(s(&c["image"])))?;
    payload(d, c, None)?;
    if !c["macos"].is_null() {
        fs::write(d.join("vars.fd"), fs::read(s(&c["macos"]["ovmfVars"]))?)?;
        vm::disk(c, d, "unset", true)?
    }
    let mut vm = start(c, d, true, None)?;
    wait(&mut vm, d, b"READY", 150)?;
    let mut q = Monitor::connect(d)?;
    q.issue("stop", json!({}))?;
    q.issue(
        "migrate-set-parameters",
        json!({"max-bandwidth":2147483648u64}),
    )?;
    q.issue("migrate", json!({"uri":"file:memory"}))?;
    let t = Instant::now();
    while t.elapsed().as_secs() < 180 {
        let v = q.issue("query-migrate", json!({}))?;
        match s(&v["status"]) {
            "completed" => return Ok(()),
            "failed" | "cancelled" => bail!("migration failed: {v}"),
            _ => sleep(Duration::from_millis(250)),
        }
    }
    bail!("capture timeout")
}
fn restore(c: &V, t: &Path, d: &Path, jit: &str, probe: bool) -> Result<Guest> {
    let start_time = Instant::now();
    vm::overlay(c, d, &t.join("disk.qcow2"))?;
    if !c["macos"].is_null() {
        for name in ["vars.fd", "job.tar"] {
            fs::copy(t.join(name), d.join(name))?;
        }
    }
    payload(d, c, Some(jit))?;
    let mut guest = start(c, d, probe, Some(t))?;
    let mut q = Monitor::connect(d)?;
    loop {
        let status = q.issue("query-status", json!({}))?;
        match s(&status["status"]) {
            "running" => break,
            "paused" | "prelaunch" => {
                q.issue("cont", json!({}))?;
                break;
            }
            _ => {
                ensure!(start_time.elapsed().as_secs() < 40, "resume timeout");
                sleep(Duration::from_millis(100))
            }
        }
    }
    q.watch();
    wait(&mut guest, d, b"ACK", if probe { 100 } else { 35 })?;
    println!(
        "Restored {} in {:.2}s",
        s(&c["guest"]),
        start_time.elapsed().as_secs_f64()
    );
    Ok(guest)
}
pub fn resume(c: &V, parent: &Path, jit: &str) -> Result<Guest> {
    let t = template(c)?;
    ensure!(t.is_dir(), "no validated snapshot");
    let d = parent.join("resume");
    fs::create_dir(&d)?;
    restore(c, &t, &d, jit, false)
}
pub fn build(args: &[String]) -> Result<()> {
    // SAFETY: this command sets the process umask before spawning a guest.
    unsafe {
        libc::umask(0o077);
    }
    ensure!(!args.is_empty(), "need runner configurations");
    let mut wanted = HashSet::new();
    for path in args {
        let c = read(path)?;
        if !Path::new(s(&c["image"])).exists() {
            continue;
        }
        let target = template(&c)?;
        if !wanted.insert(target.clone()) || target.exists() {
            continue;
        }
        vm::space(Path::new(ROOT), num(&c["minimumFreeGiB"]) + 16)?;
        let d = tempfile::tempdir_in(ROOT)?;
        println!("Capturing {} into {}", c["guest"], target.display());
        capture(&c, d.path())?;
        let probe = tempfile::tempdir_in(ROOT)?;
        drop(restore(&c, d.path(), probe.path(), "DESU_PROBE", true)?);
        ensure!(template(&c)? == target, "image changed");
        fs::rename(d.path(), target)?;
    }
    for e in fs::read_dir(ROOT)? {
        let e = e?;
        let name = e.file_name();
        let bytes = name.as_encoded_bytes();
        if bytes.len() == 24
            && bytes.iter().all(u8::is_ascii_hexdigit)
            && e.file_type()?.is_dir()
            && !wanted.contains(&e.path())
            && now() - stamp(e.path()) > scheduler::DAY
        {
            fs::remove_dir_all(e.path())?
        }
    }
    Ok(())
}
#[test]
fn job_payload() -> Result<()> {
    let d = tempfile::tempdir()?;
    payload(d.path(), &json!({"address":"10.0.0"}), Some("probe"))?;
    let bytes = fs::read(d.path().join("payload"))?;
    assert_eq!(&bytes[512..519], b"DESUJOB");
    assert_eq!(&bytes[1024..1036], b"desu-job/jit");
    Ok(())
}
