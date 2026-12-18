use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::{Connection as Db, OptionalExtension, params};
use serde_json::{Value as V, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
mod app;
mod cache;
mod demand;
mod deploy;
mod profile;
mod runner;
mod scheduler;
mod seats;
mod snapshot;
mod triage;
mod vm;
mod webhook;
mod worker;

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}
fn hash(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn read(p: impl AsRef<Path>) -> Result<V> {
    Ok(serde_json::from_slice(&fs::read(p)?)?)
}
fn save(p: impl AsRef<Path>, v: &V) -> Result<()> {
    let p = p.as_ref();
    let tmp = p.with_extension("tmp");
    fs::write(&tmp, serde_json::to_vec(v)?)?;
    fs::rename(tmp, p)?;
    Ok(())
}
fn s(v: &V) -> &str {
    v.as_str().unwrap_or("")
}
fn num(v: &V) -> i64 {
    v.as_i64().unwrap_or_default()
}
fn arr(v: &V) -> &[V] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn directory(key: &str) -> Result<PathBuf> {
    Ok(env::var(key)?.into())
}
fn cred(name: &str) -> Result<String> {
    Ok(
        fs::read_to_string(directory("CREDENTIALS_DIRECTORY")?.join(name))?
            .trim()
            .to_owned(),
    )
}
fn stamp(p: impl AsRef<Path>) -> f64 {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0., |d| d.as_secs_f64())
}
fn output(cmd: &mut Command) -> Result<String> {
    let o = cmd.output()?;
    ensure!(
        o.status.success(),
        "{:?} failed: {}",
        cmd.get_program(),
        o.status
    );
    Ok(String::from_utf8(o.stdout)?)
}
fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    let a = args.collect::<Vec<_>>();
    match mode.as_str() {
        "runner" => vm::run(&a, false),
        "tart" => vm::run(&a, true),
        "snapshots" => snapshot::build(&a),
        "triage" => triage::run(&a),
        "webhook" => webhook::run(),
        "schedule" => scheduler::run(&a),
        "history" => scheduler::history(&a),
        "worker" => worker::run(),
        "demand" => demand::run(&a),
        "deploy" => deploy::run(&a),
        "nix-tokens" => deploy::tokens(&a),
        _ => bail!(
            "usage: desmonika <triage|webhook|schedule|history|worker|demand|deploy|nix-tokens|runner|snapshots|tart>"
        ),
    }
}
