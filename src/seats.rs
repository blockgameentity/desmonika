//! Host-wide admission for on-demand VMs. Every pool is one VM, so a host with many pools
//! would boot all of them when several projects queue at once and oversubscribe its CPUs.
//! A runner that holds a job claim therefore also needs one seat per vCPU of its guest, out
//! of a fixed budget, before it boots. The pool with the lowest `priority` goes first and the
//! oldest waiting run within it, so two projects' fan-outs take turns at full width instead of
//! sharing the host at half speed. A running VM is never stopped for a more urgent job.
//!
//! Seats are `flock`s on `seats/<n>`: the kernel drops them when a runner dies, so a crash
//! can never leak capacity. Waiters announce themselves in `waiting/<pool>` (refreshed every
//! poll, ignored once stale); the decision itself is taken under one `admission` lock so two
//! runners never split the free seats between them and both stay short.
use super::*;
use std::fs::{File, OpenOptions};
/// A waiter that has not refreshed its ticket for this long is gone.
const FRESH: f64 = 15.;
/// The seats a running VM holds; dropping them frees the capacity.
pub struct Seats(#[allow(dead_code)] Vec<File>);
fn open(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?)
}
/// The priority of a pool that sets none: 0 is the most urgent, 9 the least.
pub const DEFAULT_PRIORITY: u64 = 5;
/// Orders waiters: the pool's priority, then the run that started first, then the lower job id.
/// The priority is one digit and GitHub's timestamps are fixed-width UTC, so the string order
/// is that order.
pub fn key(priority: u64, started: &str, job: u64) -> String {
    format!("{} {started} {job:020}", priority.min(9))
}
fn older_waiter(dir: &Path, me: &str, mine: &str) -> Result<bool> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        if e.file_name().to_string_lossy() == me {
            continue;
        }
        let age = now()
            - e.metadata()?
                .modified()?
                .duration_since(UNIX_EPOCH)?
                .as_secs_f64();
        if age <= FRESH && fs::read_to_string(e.path())?.trim() < mine {
            return Ok(true);
        }
    }
    Ok(false)
}
/// Takes `cpus` of the `budget` seats under `root` for the waiter `me` whose job orders at
/// `mine`, or returns `None` (with its ticket refreshed) when they do not fit yet or an older
/// waiter is ahead of it.
pub fn take(
    root: &Path,
    me: &str,
    mine: &str,
    cpus: u64,
    budget: u64,
    memory: Option<(u64, u64)>,
) -> Result<Option<Seats>> {
    ensure!(
        cpus <= budget,
        "a {cpus}-vCPU guest can never fit a {budget}-vCPU budget"
    );
    let (waiting, seats) = (root.join("waiting"), root.join("seats"));
    fs::create_dir_all(&waiting)?;
    fs::create_dir_all(&seats)?;
    let ticket = waiting.join(me);

    let gate = open(&root.join("admission"))?;
    gate.lock()?;
    fs::write(&ticket, mine)?;
    if older_waiter(&waiting, me, mine)? {
        return Ok(None);
    }
    // Acquire both resources under the same lock. Any partial allocation
    // drops on return, including when memory is the limiting resource.
    let mut held = vec![];
    let mut resources = vec![(seats, cpus, budget)];
    if let Some((required, limit)) = memory {
        // Round reservations up and the host limit down, in 256 MiB units.
        resources.push((root.join("memory"), required.div_ceil(256), limit / 256));
    }
    for (dir, need, capacity) in resources {
        ensure!(
            need > 0 && need <= capacity,
            "invalid admission request {need}/{capacity} for {}",
            dir.display()
        );
        fs::create_dir_all(&dir)?;
        let end = held.len() + need as usize;
        for n in 0..capacity {
            let seat = open(&dir.join(n.to_string()))?;
            if seat.try_lock().is_ok() {
                held.push(seat);
                if held.len() == end {
                    break;
                }
            }
        }
        if held.len() < end {
            return Ok(None);
        }
    }
    // A held seat is rewritten so its mtime stays recent: the directory's tmpfiles age rule
    // must never delete a locked seat and let a second runner lock a fresh file of that name.
    for seat in &held {
        seat.set_len(0)?;
    }
    let _ = fs::remove_file(&ticket);
    Ok(Some(Seats(held)))
}
/// Withdraws `me` from the queue, so a runner that stops waiting does not hold others back.
pub fn leave(root: &Path, me: &str) {
    let _ = fs::remove_file(root.join("waiting").join(me));
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn budget() -> Result<()> {
        let d = tempfile::tempdir()?;
        let a = take(
            d.path(),
            "a",
            &key(5, "2026-01-01T00:00:00Z", 1),
            4,
            6,
            None,
        )?
        .unwrap();
        assert!(
            take(
                d.path(),
                "b",
                &key(5, "2026-01-01T00:00:00Z", 2),
                4,
                6,
                None
            )?
            .is_none()
        );
        drop(a);
        assert!(
            take(
                d.path(),
                "b",
                &key(5, "2026-01-01T00:00:00Z", 2),
                4,
                6,
                None
            )?
            .is_some()
        );
        assert!(take(d.path(), "c", "x", 7, 6, None).is_err());
        Ok(())
    }
    #[test]
    fn memory_is_atomic_and_released() -> Result<()> {
        let d = tempfile::tempdir()?;
        let take_vm = |name, size| take(d.path(), name, "same", 4, 8, Some((size, 18500)));
        let a = take_vm("a", 9216)?.unwrap();
        assert!(take_vm("b", 9217)?.is_none());
        let b = take_vm("b", 9216)?.unwrap();
        drop((a, b));
        assert!(take_vm("c", 18432)?.is_some());
        assert!(take_vm("d", 18433).is_err());
        Ok(())
    }
    #[test]
    fn priority_before_age() -> Result<()> {
        let d = tempfile::tempdir()?;
        let (old, new) = (
            key(5, "2026-01-01T00:00:00Z", 1),
            key(0, "2026-01-02T00:00:00Z", 2),
        );
        let busy = take(d.path(), "busy", "0", 4, 4, None)?.unwrap();
        assert!(take(d.path(), "old", &old, 4, 4, None)?.is_none());
        assert!(take(d.path(), "urgent", &new, 4, 4, None)?.is_none());
        drop(busy);
        // The urgent pool passes the older run, which gets the seats after it.
        assert!(take(d.path(), "old", &old, 4, 4, None)?.is_none());
        let urgent = take(d.path(), "urgent", &new, 4, 4, None)?.unwrap();
        assert!(take(d.path(), "old", &old, 4, 4, None)?.is_none());
        drop(urgent);
        assert!(take(d.path(), "old", &old, 4, 4, None)?.is_some());
        Ok(())
    }
    #[test]
    fn oldest_first() -> Result<()> {
        let d = tempfile::tempdir()?;
        let busy = take(
            d.path(),
            "busy",
            &key(5, "2026-01-01T00:00:00Z", 1),
            4,
            8,
            None,
        )?
        .unwrap();
        // The older run cannot fit yet, so it waits with a ticket...
        assert!(
            take(
                d.path(),
                "old",
                &key(5, "2026-01-01T00:00:00Z", 2),
                6,
                8,
                None
            )?
            .is_none()
        );
        // ...and a newer run that would fit still queues behind it.
        assert!(
            take(
                d.path(),
                "new",
                &key(5, "2026-01-02T00:00:00Z", 3),
                4,
                8,
                None
            )?
            .is_none()
        );
        drop(busy);
        assert!(
            take(
                d.path(),
                "old",
                &key(5, "2026-01-01T00:00:00Z", 2),
                6,
                8,
                None
            )?
            .is_some()
        );
        // A waiter that left no longer blocks anyone.
        leave(d.path(), "new");
        assert!(
            take(
                d.path(),
                "late",
                &key(5, "2026-01-03T00:00:00Z", 4),
                2,
                8,
                None
            )?
            .is_some()
        );
        Ok(())
    }
}
