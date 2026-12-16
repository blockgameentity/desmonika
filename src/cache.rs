//! Stable mutation identities and conservative dependency fingerprints.
use super::*;
use scheduler::REFRESH;
use std::collections::{BTreeMap, BTreeSet};
type Point = (i64, i64);
type Span = (Point, Point);
type Key = (String, String, String);
pub struct Selection {
    pub names: BTreeSet<String>,
    pub hits: usize,
    ids: Vec<String>,
    keys: HashMap<String, Key>,
}
// Match the existing ledger's sorted, ASCII JSON encoding.
fn canonical(v: &V) -> String {
    match v {
        V::Array(a) => format!(
            "[{}]",
            a.iter().map(canonical).collect::<Vec<_>>().join(", ")
        ),
        V::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{}: {}", canonical(&json!(k)), canonical(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => {
            let mut result = String::new();
            for unit in v.to_string().encode_utf16() {
                if unit < 127 {
                    result.push(unit as u8 as char)
                } else {
                    result.push_str(&format!("\\u{unit:04x}"))
                }
            }
            result
        }
    }
}
fn digest(v: V) -> String {
    hash(canonical(&v))
}
fn span(v: &V) -> Span {
    let point = |k: &str| (num(&v["span"][k]["line"]), num(&v["span"][k]["column"]));
    (point("start"), point("end"))
}
fn id(m: &V) -> String {
    let f = &m["function"];
    let ((l, c), _) = span(f);
    let (a, b) = span(m);
    let rel = [a, b].map(|(line, col)| (line - l, if line == l { col - c } else { col }));
    digest(json!([
        m["package"],
        m["file"],
        f["function_name"],
        rel,
        m["genre"],
        m["replacement"]
    ]))
}
fn root(parents: &mut [usize], mut i: usize) -> usize {
    while parents[i] != i {
        parents[i] = parents[parents[i]];
        i = parents[i]
    }
    i
}
fn keys(items: &[V], dir: &Path, settings: V) -> Result<HashMap<String, Key>> {
    let git = |args: &[&str]| output(Command::new("git").current_dir(dir).args(args));
    let prefix = git(&["rev-parse", "--show-prefix"])?;
    let mut inputs: BTreeMap<String, String> = git(&["ls-files", "-s", "-z", "--full-name", ":/"])?
        .split('\0')
        .filter_map(|line| line.split_once('\t'))
        .map(|(v, k)| (k.to_owned(), v.to_owned()))
        .collect();
    let mut grouped = BTreeMap::<&str, BTreeMap<Span, &str>>::new();
    for m in items {
        let f = &m["function"];
        if !f.is_null() {
            grouped
                .entry(s(&m["file"]))
                .or_default()
                .insert(span(f), s(&f["function_name"]));
        }
    }
    let mut bodies = vec![];
    let mut index = HashMap::new();
    let mut symbols = HashMap::new();
    for (path, spans) in grouped {
        let name = format!("{}{path}", prefix.trim_end());
        ensure!(
            inputs.get(&name).is_some_and(|x| x.starts_with("100")),
            "untracked source"
        );
        let src = fs::read_to_string(dir.join(path))?.replace("\r\n", "\n");
        let chars = src.chars().collect::<Vec<_>>();
        let mut offsets = vec![0];
        for (i, c) in chars.iter().enumerate() {
            if *c == '\n' {
                offsets.push(i + 1)
            }
        }
        let offset = |(l, c): Point| -> Result<usize> {
            ensure!(l > 0 && c > 0, "invalid span");
            Ok(offsets.get(l as usize - 1).context("line")? + c as usize - 1)
        };
        let mut pos = 0;
        let mut pieces = vec![];
        for (bounds, symbol) in spans {
            let a = offset(bounds.0)?;
            let b = offset(bounds.1)?;
            ensure!(pos <= a && a < b && b <= chars.len(), "overlapping spans");
            let i = bodies.len();
            index.insert((path, bounds), i);
            symbols
                .entry(symbol.rsplit("::").next().unwrap())
                .or_insert(i);
            bodies.push((path, chars[a..b].iter().collect::<String>()));
            pieces.push(chars[pos..a].iter().collect::<String>().trim().to_owned());
            pieces.push(symbol.to_owned());
            pos = b;
        }
        pieces.push(chars[pos..].iter().collect::<String>().trim().to_owned());
        inputs.insert(name, digest(json!(pieces)));
    }
    let mut parents = (0..bodies.len()).collect::<Vec<_>>();
    let words = regex::Regex::new(r"\w+")?;
    for (i, (_, body)) in bodies.iter().enumerate() {
        for word in words.find_iter(body) {
            if let Some(&j) = symbols.get(word.as_str()) {
                let a = root(&mut parents, i);
                parents[a] = root(&mut parents, j);
            }
        }
    }
    let mut groups: HashMap<usize, Vec<_>> = HashMap::new();
    let sources = bodies
        .iter()
        .map(|(_, b)| digest(json!(b)))
        .collect::<Vec<_>>();
    for (i, (path, _)) in bodies.iter().enumerate() {
        groups
            .entry(root(&mut parents, i))
            .or_default()
            .push((*path, &sources[i]));
    }
    let hashes = groups
        .into_iter()
        .map(|(i, mut vals)| {
            vals.sort();
            (i, digest(json!(vals)))
        })
        .collect::<HashMap<_, _>>();
    let common = digest(json!([settings, inputs]));
    let mut all = hashes.values().collect::<Vec<_>>();
    all.sort();
    let whole = digest(json!([common, all]));
    let mut results = HashMap::new();
    for m in items {
        let (src, deps) = if let Some(&i) = index.get(&(s(&m["file"]), span(&m["function"]))) {
            (
                sources[i].clone(),
                digest(json!([common, hashes[&root(&mut parents, i)]])),
            )
        } else {
            (whole.clone(), whole.clone())
        };
        results.insert(s(&m["name"]).to_owned(), (id(m), src, deps));
    }
    Ok(results)
}
pub fn open(path: &Path) -> Result<Db> {
    let db = Db::open(path)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS mutants(repo TEXT,identity TEXT,source TEXT,dependencies TEXT,name TEXT,outcome TEXT,sha TEXT,tested REAL,PRIMARY KEY(repo,identity,source,dependencies));")?;
    Ok(db)
}
fn counts(items: &[V]) -> HashMap<String, usize> {
    let mut count = HashMap::new();
    for item in items {
        *count.entry(id(item)).or_default() += 1
    }
    count
}
impl Selection {
    pub fn before(
        db: &Db,
        repo: &str,
        items: &[V],
        dir: &Path,
        settings: V,
        refresh: bool,
    ) -> Result<Self> {
        let mut stmt=db.prepare("SELECT identity,source,dependencies FROM mutants WHERE repo=? AND tested>? AND outcome IN ('CaughtMutant','MissedMutant','Unviable')")?;
        let known: HashSet<Key> = stmt
            .query_map(params![repo, now() - REFRESH], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<Result<_, _>>()?;
        let count = counts(items);
        let mut keys = keys(items, dir, settings).unwrap_or_else(|e| {
            eprintln!("Full inventory: {e}");
            HashMap::new()
        });
        keys.retain(|_, k| count.get(&k.0) == Some(&1));
        let mut names = BTreeSet::new();
        let mut ids = vec![];
        for m in items {
            let name = s(&m["name"]);
            if refresh || !keys.get(name).is_some_and(|key| known.contains(key)) {
                names.insert(name.to_owned());
                ids.push(id(m))
            }
        }
        let hits = items.len() - ids.len();
        Ok(Self {
            names,
            hits,
            ids,
            keys,
        })
    }
    pub fn after(&self, items: &[V]) -> Result<Self> {
        let wanted = self.ids.iter().collect::<HashSet<_>>();
        let mut ids = vec![];
        let mut names = BTreeSet::new();
        for m in items {
            let key = id(m);
            if wanted.contains(&key) {
                ids.push(key);
                names.insert(s(&m["name"]).to_string());
            }
        }
        let mut original = self.ids.clone();
        ids.sort();
        original.sort();
        ensure!(original == ids, "edited code changed selected identities");
        Ok(Self {
            names,
            ids,
            hits: self.hits,
            keys: HashMap::new(),
        })
    }
    pub fn filters(&self, items: &[V]) -> Result<Vec<String>> {
        if self.names.is_empty() {
            return Ok(vec!["--re".into(), "^$".into()]);
        }
        if self.names.len() == items.len() {
            return Ok(vec![]);
        }
        let include = self.names.len() <= items.len() / 2;
        let values = items
            .iter()
            .map(|m| s(&m["name"]))
            .filter(|n| self.names.contains(*n) == include)
            .map(regex::escape)
            .collect::<Vec<_>>();
        let pattern = format!("^(?:{})$", values.join("|"));
        ensure!(pattern.len() < 90000, "filter too long");
        Ok(vec![
            if include { "--re" } else { "--exclude-re" }.into(),
            pattern,
        ])
    }
    pub fn complete(
        &self,
        db: &Db,
        repo: &str,
        sha: &str,
        outcomes: &[V],
        store: bool,
    ) -> Result<()> {
        let actual = outcomes
            .iter()
            .filter(|o| o["scenario"] != "Baseline")
            .map(|o| s(&o["scenario"]["Mutant"]["name"]).to_owned())
            .collect::<Vec<_>>();
        ensure!(
            actual.len() == self.names.len()
                && actual.iter().collect::<BTreeSet<_>>() == self.names.iter().collect(),
            "incomplete outcomes"
        );
        if store {
            let tx = db.unchecked_transaction()?;
            tx.execute("DELETE FROM mutants WHERE tested<?", [now() - REFRESH])?;
            for o in outcomes {
                let name = s(&o["scenario"]["Mutant"]["name"]);
                if let Some((id, src, deps)) = self.keys.get(name) {
                    tx.execute(
                        "INSERT OR REPLACE INTO mutants VALUES(?,?,?,?,?,?,?,?)",
                        params![repo, id, src, deps, name, s(&o["summary"]), sha, now()],
                    )?;
                }
            }
            tx.commit()?
        }
        Ok(())
    }
}
#[test]
fn stable_id() {
    let m = |l: i32| json!({"function":{"function_name":"x","span":{"start":{"line":l,"column":1}}},"span":{"start":{"line":l,"column":4},"end":{"line":l,"column":6}}});
    assert_eq!(id(&m(1)), id(&m(22)));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transient_and_stale_results_are_retried() -> Result<()> {
        let db = open(Path::new(":memory:"))?;
        let names = ["CaughtMutant", "MissedMutant", "Unviable", "Timeout"];
        let entries: Vec<_> = names
            .iter()
            .map(|name| json!({"file":"x","name":name,"genre":name}))
            .collect();
        let outcomes =
            names.map(|name| json!({"scenario":{"Mutant":{"name":name}},"summary":name}));
        let plan = Selection {
            names: names.iter().map(|n| n.to_string()).collect(),
            hits: 0,
            ids: entries.iter().map(id).collect(),
            keys: entries
                .iter()
                .map(|m| {
                    (
                        s(&m["name"]).to_string(),
                        (id(m), "src".into(), "deps".into()),
                    )
                })
                .collect(),
        };
        assert!(
            plan.complete(&db, "repo", "sha", &outcomes[..2], true)
                .is_err()
        );
        plan.complete(&db, "repo", "sha", &outcomes, true)?;
        let usable = || {
            db.query_row("SELECT count(*) FROM mutants WHERE repo='repo' AND outcome IN ('CaughtMutant','MissedMutant','Unviable') AND tested>?",[now()-REFRESH],|r|r.get::<_,usize>(0))
        };
        assert_eq!(usable()?, 3);
        db.execute("UPDATE mutants SET tested=tested-?", [REFRESH])?;
        assert_eq!(usable()?, 0);
        Ok(())
    }
}
