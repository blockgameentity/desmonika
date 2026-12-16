use super::*;
use hmac::{Hmac, Mac};
use std::{collections::VecDeque, io::Read};
use tiny_http::{Method, Response, Server};
fn valid(secret: &[u8], body: &[u8], signature: &str) -> bool {
    let Some(bytes) = signature
        .strip_prefix("sha256=")
        .and_then(|x| hex::decode(x).ok())
    else {
        return false;
    };
    let mut h = Hmac::<Sha256>::new_from_slice(secret).unwrap();
    h.update(body);
    h.verify_slice(&bytes).is_ok()
}
fn receive(
    r: &mut tiny_http::Request,
    secret: &[u8],
    dir: &Path,
    seen: &mut VecDeque<(String, f64)>,
) -> Result<u16> {
    if r.method() != &Method::Post || r.url() != "/webhook" {
        return Ok(404);
    }
    let size = r.body_length().unwrap_or(0);
    if !(1..=2097152).contains(&size) {
        return Ok(413);
    }
    let header = |k: &'static str| {
        r.headers()
            .iter()
            .find(|h| h.field.equiv(k))
            .map(|h| h.value.to_string())
            .unwrap_or_default()
    };
    let sig = header("X-Hub-Signature-256");
    let event = header("X-GitHub-Event");
    let mut body = vec![];
    r.as_reader().take(size as u64).read_to_end(&mut body)?;
    if size != body.len() || !valid(secret, &body, &sig) {
        return Ok(401);
    }
    if event != "push" && event != "workflow_job" {
        return Ok(204);
    }
    let v: V = serde_json::from_slice(&body)?;
    let repo = v["repository"]["full_name"]
        .as_str()
        .filter(|x| !x.is_empty())
        .context("repo")?;
    if event == "push" {
        if v["ref"]
            != format!(
                "refs/heads/{}",
                v["repository"]["default_branch"]
                    .as_str()
                    .context("branch")?
            )
        {
            return Ok(204);
        }
    } else if !matches!(s(&v["action"]), "queued" | "in_progress" | "completed") {
        return Ok(204);
    }
    let id = hash(&body);
    let t = now();
    while seen.front().is_some_and(|(_, ts)| t - ts > 3600.) {
        seen.pop_front();
    }
    if seen.iter().any(|(x, _)| x == &id) {
        return Ok(204);
    }
    let key = hash(repo.to_lowercase());
    if event == "push" {
        fs::write(dir.join(format!("push-{key}")), [])?;
        fs::write(dir.join("push"), [])?
    } else {
        fs::write(dir.join(key), [])?
    }
    if seen.len() >= 4096 {
        seen.pop_front();
    }
    seen.push_back((id, t));
    println!("Verified {event}");
    Ok(202)
}
pub fn run() -> Result<()> {
    let secret = cred("secret")?;
    ensure!(secret.len() >= 32, "short webhook key");
    let dir = directory("RUNTIME_DIRECTORY")?;
    let server = Server::http("127.0.0.1:9276").map_err(|e| anyhow!("{e}"))?;
    let mut seen = VecDeque::new();
    for mut req in server.incoming_requests() {
        let status = receive(&mut req, secret.as_bytes(), &dir, &mut seen).unwrap_or(400);
        let _ = req.respond(Response::empty(status));
    }
    Ok(())
}
#[test]
fn signatures() {
    let mut mac = Hmac::<Sha256>::new_from_slice(b"key").unwrap();
    mac.update(b"body");
    let sig = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
    assert!(valid(b"key", b"body", &sig));
    assert!(!valid(b"key", b"other", &sig));
}
