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

/// Whether a failed baseline build only targets Windows: x86 Windows calling
/// conventions the host rejects (E0570), unresolved `winapi`/`std::os::windows`
/// paths (winapi is empty off Windows), or a crate's own compile_error! saying so.
fn windows_only(log: &str) -> bool {
    log.lines().map(str::trim).any(|l| {
        let lower = l.to_lowercase();
        if l.starts_with("error[E0570]") {
            ["\"stdcall\"", "\"fastcall\"", "\"thiscall\"", "\"vectorcall\""]
                .iter()
                .any(|abi| l.contains(abi))
        } else if ["error[E0432]", "error[E0433]", "error[E0412]", "error[E0425]"]
            .iter()
            .any(|c| l.starts_with(c))
        {
            l.contains("winapi") || l.contains("os::windows") || l.contains("`windows` in `os`")
        } else {
            l.starts_with("error: ")
                && !l.starts_with("error: could not compile")
                && lower.contains("windows")
                && (lower.contains("only") || lower.contains("not supported") || lower.contains("unsupported"))
        }
    })
}

#[cfg(test)]
mod windows_tests {
    use super::windows_only;
    #[test]
    fn detects_windows_only_builds() {
        // blockgameentity/boyish's baseline on desu, 2026-12-16.
        assert!(windows_only(
            "   Compiling detour2 v0.9.0\nerror[E0570]: \"stdcall\" is not a supported ABI for the current target\n   --> src/macros.rs:181:56\nerror: could not compile `detour2` (lib) due to 30 previous errors"
        ));
        assert!(windows_only("error[E0432]: unresolved import `winapi::um`"));
        assert!(windows_only("error[E0433]: failed to resolve: could not find `windows` in `os`"));
        assert!(windows_only("error: This crate only supports Windows"));
    }
    #[test]
    fn leaves_other_failures_alone() {
        assert!(!windows_only("error: failed to run custom build command for `openssl-sys v0.9.110`"));
        assert!(!windows_only("error: could not compile `windows_x86_64_gnu` (lib) due to 1 previous error"));
        assert!(!windows_only("error[E0570]: \"x86-interrupt\" is not a supported ABI for the current target"));
        assert!(!windows_only("error[E0432]: unresolved import `crate::platform`"));
        assert!(!windows_only("test windows::only_paths ... FAILED"));
    }
}
