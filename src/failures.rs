/// Arguments after cargo-mutants' `--`, for the test tool: leave `skip` out
/// (exact names).
fn test_args(nextest: bool, skip: &[String]) -> Vec<String> {
    if skip.is_empty() {
        return Vec::new();
    }
    let mut v = vec!["--".to_owned()];
    if nextest {
        let tests: Vec<String> = skip.iter().map(|t| format!("test(={t})")).collect();
        v.extend(["-E".to_owned(), format!("not ({})", tests.join(" | "))]);
    } else {
        v.extend(["--".to_owned(), "--exact".to_owned()]);
        for t in skip {
            v.extend(["--skip".to_owned(), t.clone()]);
        }
    }
    v
}

/// Tests a test run reports as failed: nextest's FAIL/TIMEOUT/SIG* lines
/// (`TIMEOUT [ 120.0s] (407/543) crate path::to::test`) and libtest's
/// `test path::to::test ... FAILED`. In order, each once.
fn failing_tests(log: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in log.lines() {
        let l = line.trim();
        let name = if let Some(rest) = l.strip_prefix("test ") {
            rest.strip_suffix(" ... FAILED").map(str::to_owned)
        } else {
            let l = match l.strip_prefix("TRY ") {
                Some(r) => r.split_once(' ').map_or("", |(_, r)| r),
                None => l,
            };
            let status = l.split_whitespace().next().unwrap_or("");
            let failed = matches!(status, "FAIL" | "TIMEOUT" | "ABORT" | "LEAK-FAIL")
                || status.starts_with("SIG");
            match (failed, l.split_once(']')) {
                (true, Some((_, rest))) => {
                    let rest = rest.trim_start();
                    let rest = match rest.strip_prefix('(') {
                        Some(r) => r.split_once(')').map_or("", |(_, r)| r),
                        None => rest,
                    };
                    let words: Vec<&str> = rest.split_whitespace().collect();
                    (words.len() == 2).then(|| words[1].to_owned())
                }
                _ => None,
            }
        };
        if let Some(n) = name
            && !n.is_empty()
            && !out.contains(&n)
        {
            out.push(n);
        }
    }
    out
}
