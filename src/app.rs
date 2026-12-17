use super::*;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
const HOST: &str = "https://api.github.com";
pub struct Api {
    token: String,
    agent: ureq::Agent,
}
pub fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(120))
        .redirects(0)
        .user_agent("desmonika")
        .build()
}
impl Api {
    pub fn new(token: String) -> Self {
        Self {
            token,
            agent: agent(),
        }
    }
    pub fn app() -> Result<Self> {
        let t = now() as u64;
        Ok(Self::new(encode(
            &Header::new(Algorithm::RS256),
            &json!({"iat":t-60,"exp":t+540,"iss":cred("app-id")?}),
            &EncodingKey::from_rsa_pem(cred("app-key")?.as_bytes())?,
        )?))
    }
    fn request(&self, method: &str, path: &str) -> ureq::Request {
        self.agent
            .request(method, &format!("{HOST}{path}"))
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Accept", "application/vnd.github+json")
            .set("X-GitHub-Api-Version", "2022-11-28")
    }
    /// `delete`, except that GitHub refusing with 422 (a runner it still considers busy with
    /// a job) is `Ok(false)` rather than an error.
    pub fn try_delete(&self, path: &str) -> Result<bool> {
        match self.request("DELETE", path).call() {
            Ok(_) | Err(ureq::Error::Status(404, _)) => Ok(true),
            Err(ureq::Error::Status(422, _)) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
    pub fn get(&self, path: &str) -> Result<V> {
        Ok(self.request("GET", path).call()?.into_json()?)
    }
    pub fn post(&self, path: &str, body: V) -> Result<V> {
        Ok(self.request("POST", path).send_json(body)?.into_json()?)
    }
    pub fn pages(&self, path: &str, limit: usize) -> Result<Vec<V>> {
        let mut results = vec![];
        let sep = if path.contains('?') { '&' } else { '?' };
        for i in 1.. {
            if results.len() >= limit {
                break;
            }
            let res = self
                .request("GET", &format!("{path}{sep}per_page=100&page={i}"))
                .call()?;
            let next = res
                .header("Link")
                .is_some_and(|h| h.contains("rel=\"next\""));
            let mut data: V = res.into_json()?;
            if data.is_object() {
                data = data["repositories"].take();
            }
            results.extend(
                data.as_array()
                    .context("missing list")?
                    .iter()
                    .take(limit - results.len())
                    .cloned(),
            );
            if !next {
                break;
            }
        }
        Ok(results)
    }
    pub fn install(&self, id: i64, body: V) -> Result<String> {
        let v = self.post(&format!("/app/installations/{id}/access_tokens"), body)?;
        Ok(v["token"].as_str().context("no installation token")?.into())
    }
    pub fn patch(&self, path: &str, body: V) -> Result<V> {
        Ok(self.request("PATCH", path).send_json(body)?.into_json()?)
    }
    pub fn repo(repo: &str, write: bool) -> Result<String> {
        let permissions = if write {
            json!({"contents":"write","pull_requests":"write"})
        } else {
            json!({"contents":"read"})
        };
        Self::scoped(repo, permissions)
    }
    /// An installation token limited to one repository and the given permissions.
    pub fn scoped(repo: &str, permissions: V) -> Result<String> {
        let app = Self::app()?;
        let id = num(&app.get(&format!("/repos/{repo}/installation"))?["id"]);
        app.install(id,json!({"repositories":[repo.split_once('/').context("repository")?.1],"permissions":permissions}))
    }
    pub fn each(
        owners: &[String],
        mutation: bool,
        mut f: impl FnMut(&Api, &V) -> Result<()>,
    ) -> Result<()> {
        let app = Self::app()?;
        for i in app.pages("/app/installations", usize::MAX)? {
            if !owners
                .iter()
                .any(|o| o.eq_ignore_ascii_case(s(&i["account"]["login"])))
                || !i["suspended_at"].is_null()
                || mutation && i["permissions"]["contents"].is_null()
            {
                continue;
            }
            let perms = if mutation {
                json!({"contents":"read"})
            } else {
                json!({"issues":"write","pull_requests":"write"})
            };
            let gh = Self::new(app.install(num(&i["id"]), json!({"permissions":perms}))?);
            for repo in gh.pages("/installation/repositories", usize::MAX)? {
                f(&gh, &repo)?
            }
        }
        Ok(())
    }
}
