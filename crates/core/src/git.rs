//! Full Git & VCS integration for Keystone:
//! - Rich status (conflicts, staged, unstaged, partially-staged `MM`, upstream, ahead/behind, merge/rebase/cherry-pick state)
//! - Scoped diffs (`staged`, `unstaged`, `all`, commit diff) + hunk-level stage/unstage/discard (`git apply`)
//! - Commit, amend, soft undo last commit, PR creation
//! - Network sync (`fetch`, `pull`, `push`) with SSH support & non-interactive timeouts
//! - Branches (list, checkout, create with guardrails, delete, merge, abort merge/rebase/cherry-pick)
//! - Conflict resolution (`ours`, `theirs`, `mark_resolved`) + structured conflict hunk extraction for AI resolution
//! - Stashes & non-destructive AI Checkpoints (`keystone-checkpoint:`)
//! - Commit history / graph data, commit inspector, cherry-pick, revert commit, and file blame
//! - Isolated git worktrees + fast freshness/drift helpers for Memory v2 & Dreaming

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::util::{basename, command, find_tool, run_capture, truncate, which};

/// Local read/write git flags: disable fsmonitor, SSH, and octal path quoting.
/// Note: NEVER pass `-c diff.external=...` (git treats any value, even empty/false, as a command to spawn);
/// instead pass `--no-ext-diff` directly to `diff` / `show` commands!
const LOCAL_GIT_FLAGS: &[&str] = &[
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.sshCommand=false",
    "-c",
    "core.autocrlf=input",
    "-c",
    "core.quotepath=false",
];

/// Network git flags (`fetch`, `pull`, `push`): allow user SSH config while preventing interactive hangs.
const NETWORK_GIT_FLAGS: &[&str] = &[
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.quotepath=false",
];

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let exe = which("git")?;
    let mut full: Vec<&str> = LOCAL_GIT_FLAGS.to_vec();
    full.extend_from_slice(args);
    run_capture(&exe, &full, Some(cwd), Duration::from_secs(15))
}

fn git_run(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let exe = which("git").ok_or("git is not installed on this machine")?;
    let mut cmd = command(&exe);
    cmd.args(LOCAL_GIT_FLAGS)
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0");
    let out = cmd.output().map_err(|e| format!("Failed to run git: {}", e))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        Ok(if stdout.is_empty() { stderr } else { stdout })
    } else {
        Err(if stderr.is_empty() {
            if stdout.is_empty() { "git command failed".into() } else { stdout }
        } else {
            stderr
        })
    }
}

fn git_run_raw_stdout(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let exe = which("git").ok_or("git is not installed on this machine")?;
    let mut cmd = command(&exe);
    cmd.args(LOCAL_GIT_FLAGS)
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0");
    let out = cmd.output().map_err(|e| format!("Failed to run git: {}", e))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        Ok(stdout)
    } else {
        Err(if stderr.is_empty() {
            if stdout.trim().is_empty() { "git command failed".into() } else { stdout.trim().to_string() }
        } else {
            stderr
        })
    }
}

fn git_run_stdin(cwd: &Path, args: &[&str], input: &[u8]) -> Result<String, String> {
    let exe = which("git").ok_or("git is not installed on this machine")?;
    let mut cmd = command(&exe);
    cmd.args(LOCAL_GIT_FLAGS)
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Failed to start git: {}", e))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input)
            .map_err(|e| format!("Failed to send patch to git: {}", e))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("Failed waiting for git: {}", e))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        Ok(if stdout.is_empty() { stderr } else { stdout })
    } else {
        Err(if stderr.is_empty() {
            if stdout.is_empty() { "git command failed".into() } else { stdout }
        } else {
            stderr
        })
    }
}

fn git_network_run(cwd: &Path, args: &[&str], timeout_secs: u64) -> Result<String, String> {
    let exe = which("git").ok_or("git is not installed on this machine")?;
    let mut cmd = command(&exe);
    cmd.args(NETWORK_GIT_FLAGS)
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Failed to start git: {}", e))?;
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("Git network operation timed out after {}s (check credentials or network).", timeout_secs));
                }
                std::thread::sleep(Duration::from_millis(60));
            }
            Err(e) => return Err(format!("Failed waiting for git: {}", e)),
        }
    }
    let out = child.wait_with_output().map_err(|e| format!("Failed reading git output: {}", e))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        Ok(if stdout.is_empty() { stderr } else { stdout })
    } else {
        Err(if stderr.is_empty() {
            if stdout.is_empty() { "git network command failed".into() } else { stdout }
        } else {
            stderr
        })
    }
}

fn safe_rel(file: &str) -> Result<&str, String> {
    let f = file.trim();
    if f.is_empty() || f.contains("..") || Path::new(f).is_absolute() || f.starts_with('-') {
        return Err("Invalid file path".into());
    }
    Ok(f)
}

fn safe_branch_name(name: &str) -> Result<&str, String> {
    let b = name.trim();
    if b.is_empty()
        || b.len() > 200
        || b.contains("..")
        || b.contains(' ')
        || b.contains('\t')
        || b.contains('\n')
        || b.contains('\r')
        || b.contains('\\')
        || b.contains(':')
        || b.contains('~')
        || b.contains('^')
        || b.contains('?')
        || b.contains('*')
        || b.contains('[')
        || b.contains("@{")
        || b.starts_with('/')
        || b.ends_with('/')
        || b.ends_with('.')
        || b.ends_with(".lock")
        || b.starts_with('-')
    {
        return Err("Provide a valid branch name such as feature/my-change or bugfix/login.".into());
    }
    Ok(b)
}

fn safe_stash_ref(ref_id: &str) -> Result<String, String> {
    let r = ref_id.trim();
    if let Some(inner) = r.strip_prefix("stash@{").and_then(|s| s.strip_suffix('}')) {
        if !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit()) {
            return Ok(r.to_string());
        }
    }
    if !r.is_empty() && r.chars().all(|c| c.is_ascii_digit()) {
        return Ok(format!("stash@{{{}}}", r));
    }
    Err("Invalid stash reference.".into())
}

fn git_dir_path(root: &Path) -> Option<PathBuf> {
    let raw = git(root, &["rev-parse", "--git-dir"])?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = PathBuf::from(trimmed);
    Some(if p.is_absolute() { p } else { root.join(p) })
}

fn parse_numstat(raw: &str) -> HashMap<String, (i64, i64)> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let mut it = line.split('\t');
        let a = it.next().unwrap_or("0");
        let d = it.next().unwrap_or("0");
        let p = it.next().unwrap_or("").trim();
        if p.is_empty() {
            continue;
        }
        // Handle rename syntax in numstat if present (`old => new` or `{a => b}`)
        let norm = p.replace('\\', "/");
        map.insert(norm, (a.parse::<i64>().unwrap_or(0), d.parse::<i64>().unwrap_or(0)));
    }
    map
}

fn code_to_state(code: &str) -> &'static str {
    match code {
        "?" => "untracked",
        "A" => "added",
        "D" => "deleted",
        "R" => "renamed",
        "C" => "copied",
        "U" => "conflicted",
        _ => "modified",
    }
}

fn is_conflict_xy(x: &str, y: &str) -> bool {
    x == "U" || y == "U" || (x == "A" && y == "A") || (x == "D" && y == "D")
}

// =============================================================================================
// Status & Diffs
// =============================================================================================

pub fn status(project_path: &str) -> Value {
    let root = Path::new(project_path);
    if which("git").is_none() {
        return json!({ "is_repo": false, "reason": "git isn't installed" });
    }
    let inside = git(root, &["rev-parse", "--is-inside-work-tree"]).unwrap_or_default();
    if inside.trim() != "true" {
        return json!({ "is_repo": false, "reason": "This folder isn't a git repository" });
    }

    let raw = git(root, &["status", "--porcelain=v1", "-b", "--untracked-files=all"]).unwrap_or_default();
    let mut branch = String::new();
    let mut upstream = String::new();
    let mut detached = false;
    let mut unborn = false;
    let mut ahead: i64 = 0;
    let mut behind: i64 = 0;

    let mut conflicts: Vec<Value> = vec![];
    let mut staged_files: Vec<Value> = vec![];
    let mut unstaged_files: Vec<Value> = vec![];
    let mut files: Vec<Value> = vec![];

    let staged_stats = parse_numstat(&git(root, &["diff", "--cached", "--numstat"]).unwrap_or_default());
    let unstaged_stats = parse_numstat(&git(root, &["diff", "--numstat"]).unwrap_or_default());
    let head_stats = parse_numstat(&git(root, &["diff", "HEAD", "--numstat"]).unwrap_or_default());

    for line in raw.lines() {
        if let Some(b) = line.strip_prefix("## ") {
            if b.starts_with("No commits yet on ") {
                unborn = true;
            }
            if b.starts_with("HEAD (no branch)") || b.starts_with("HEAD (detached") {
                detached = true;
            }
            let (left, right_opt) = match b.split_once("...") {
                Some((l, r)) => (l, Some(r)),
                None => (b, None),
            };
            branch = left
                .trim_start_matches("No commits yet on ")
                .trim_start_matches("Initial commit on ")
                .trim()
                .to_string();
            if let Some(r) = right_opt {
                let up = r.split(" [").next().unwrap_or(r).trim();
                upstream = up.to_string();
            }
            if let Some(i) = b.find('[') {
                for part in b[i + 1..].trim_end_matches(']').split(',') {
                    let part = part.trim();
                    if let Some(n) = part.strip_prefix("ahead ") {
                        ahead = n.parse().unwrap_or(0);
                    } else if let Some(n) = part.strip_prefix("behind ") {
                        behind = n.parse().unwrap_or(0);
                    }
                }
            }
            continue;
        }
        if line.len() < 4 {
            continue;
        }
        let x = &line[0..1];
        let y = &line[1..2];
        let raw_path = line[3..].trim().trim_matches('"');
        let (orig_path, path) = if let Some((from, to)) = raw_path.split_once(" -> ") {
            (
                Some(from.trim().trim_matches('"').replace('\\', "/")),
                to.trim().trim_matches('"').replace('\\', "/"),
            )
        } else {
            (None, raw_path.replace('\\', "/"))
        };

        if is_conflict_xy(x, y) {
            let code = format!("{}{}", x, y);
            conflicts.push(json!({
                "path": path,
                "state": "conflicted",
                "code": code,
                "staged": false,
                "added": 0,
                "deleted": 0,
            }));
            files.push(json!({
                "path": path,
                "state": "conflicted",
                "staged": false,
                "unstaged": true,
                "conflicted": true,
                "code": code,
                "added": 0,
                "deleted": 0,
            }));
            continue;
        }

        let is_untracked = x == "?" && y == "?";
        let has_staged = !is_untracked && x != " ";
        let has_unstaged = is_untracked || y != " ";

        if has_staged {
            let (a, d) = staged_stats.get(&path).copied().unwrap_or((0, 0));
            staged_files.push(json!({
                "path": path,
                "orig_path": orig_path,
                "state": code_to_state(x),
                "code": x,
                "staged": true,
                "scope": "staged",
                "added": a,
                "deleted": d,
            }));
        }

        if has_unstaged {
            let (a, d) = unstaged_stats.get(&path).copied().unwrap_or((0, 0));
            let st = if is_untracked { "untracked" } else { code_to_state(y) };
            unstaged_files.push(json!({
                "path": path,
                "state": st,
                "code": if is_untracked { "?" } else { y },
                "staged": false,
                "scope": "unstaged",
                "added": a,
                "deleted": d,
            }));
        }

        // Combined backwards-compatible entry
        let combined_state = if is_untracked {
            "untracked"
        } else if x == "A" {
            "added"
        } else if x == "D" || y == "D" {
            "deleted"
        } else if x == "R" {
            "renamed"
        } else {
            "modified"
        };
        let (ca, cd) = head_stats
            .get(&path)
            .copied()
            .or_else(|| staged_stats.get(&path).copied())
            .or_else(|| unstaged_stats.get(&path).copied())
            .unwrap_or((0, 0));
        files.push(json!({
            "path": path,
            "state": combined_state,
            "staged": has_staged,
            "unstaged": has_unstaged,
            "conflicted": false,
            "added": ca,
            "deleted": cd,
        }));
    }

    let gdir = git_dir_path(root);
    let in_merge = gdir.as_ref().map(|g| g.join("MERGE_HEAD").exists()).unwrap_or(false);
    let in_rebase = gdir
        .as_ref()
        .map(|g| g.join("rebase-merge").exists() || g.join("rebase-apply").exists())
        .unwrap_or(false);
    let in_cherry_pick = gdir.as_ref().map(|g| g.join("CHERRY_PICK_HEAD").exists()).unwrap_or(false);

    let stash_count = git(root, &["stash", "list"])
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);
    let remote_url = git(root, &["config", "--get", "remote.origin.url"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let head_sha = if unborn {
        String::new()
    } else {
        git(root, &["rev-parse", "--short", "HEAD"])
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let last_commit_subject = if unborn {
        String::new()
    } else {
        git(root, &["log", "-1", "--format=%s"])
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let has_parent = !unborn && git(root, &["rev-parse", "--verify", "--quiet", "HEAD~1"]).is_some();

    json!({
        "is_repo": true,
        "branch": branch,
        "upstream": upstream,
        "detached": detached,
        "unborn": unborn,
        "ahead": ahead,
        "behind": behind,
        "head_sha": head_sha,
        "last_commit_subject": last_commit_subject,
        "can_undo_commit": has_parent,
        "remote_url": remote_url,
        "stash_count": stash_count,
        "in_merge": in_merge,
        "in_rebase": in_rebase,
        "in_cherry_pick": in_cherry_pick,
        "conflicts": conflicts,
        "staged_files": staged_files,
        "unstaged_files": unstaged_files,
        "files": files,
    })
}

fn synthetic_new_file_diff(root: &Path, file: &str) -> Result<String, String> {
    let safe_path = crate::security::resolve_contained_path(root, file, true)?;
    let body = std::fs::read_to_string(&safe_path).unwrap_or_else(|_| "(binary or unreadable file)".into());
    let lines: Vec<&str> = body.lines().take(500).collect();
    let count = lines.len();
    let mut out = format!(
        "diff --git a/{0} b/{0}\nnew file mode 100644\n--- /dev/null\n+++ b/{0}\n@@ -0,0 +1,{1} @@\n",
        file, count
    );
    for l in lines {
        out.push('+');
        out.push_str(l);
        out.push('\n');
    }
    Ok(out)
}

pub fn diff(project_path: &str, file: &str) -> Result<String, String> {
    diff_scoped(project_path, file, "all", None)
}

pub fn diff_scoped(
    project_path: &str,
    file: &str,
    scope: &str,
    commit_sha: Option<&str>,
) -> Result<String, String> {
    let root = Path::new(project_path);

    if let Some(sha) = commit_sha.map(str::trim).filter(|s| !s.is_empty()) {
        if !valid_sha(sha) {
            return Err("Invalid commit SHA.".into());
        }
        let text = if file.trim().is_empty() {
            git(root, &["show", "--no-ext-diff", "--no-color", "--format=", sha]).unwrap_or_default()
        } else {
            let rel = safe_rel(file)?;
            git(root, &["show", "--no-ext-diff", "--no-color", "--format=", sha, "--", rel]).unwrap_or_default()
        };
        return Ok(truncate(&text, 220_000));
    }

    let file = safe_rel(file)?;
    let scope = scope.trim().to_ascii_lowercase();
    let tracked = git(root, &["ls-files", "--error-unmatch", "--", file])
        .map(|s| !s.contains("error:") && !s.is_empty())
        .unwrap_or(false);

    let text = match scope.as_str() {
        "staged" => git(root, &["diff", "--no-ext-diff", "--cached", "--no-color", "--", file]).unwrap_or_default(),
        "unstaged" => {
            if tracked {
                git(root, &["diff", "--no-ext-diff", "--no-color", "--", file]).unwrap_or_default()
            } else {
                synthetic_new_file_diff(root, file)?
            }
        }
        "conflict" => {
            let safe_path = crate::security::resolve_contained_path(root, file, true)?;
            let body = std::fs::read_to_string(&safe_path).unwrap_or_else(|_| "(binary or unreadable conflicted file)".into());
            let mut out = format!("conflict file: {}\n", file);
            for l in body.lines().take(800) {
                out.push_str(l);
                out.push('\n');
            }
            out
        }
        _ => {
            if tracked {
                let d = git(root, &["diff", "--no-ext-diff", "HEAD", "--no-color", "--", file]).unwrap_or_default();
                if d.is_empty() {
                    // Unborn branch with staged files has no HEAD yet.
                    let staged = git(root, &["diff", "--no-ext-diff", "--cached", "--no-color", "--", file]).unwrap_or_default();
                    if staged.is_empty() {
                        git(root, &["diff", "--no-ext-diff", "--no-color", "--", file]).unwrap_or_default()
                    } else {
                        staged
                    }
                } else {
                    d
                }
            } else {
                synthetic_new_file_diff(root, file)?
            }
        }
    };
    Ok(truncate(&text, 220_000))
}

/// Apply a unified diff hunk patch directly to index or working tree (`stage`, `unstage`, `discard`).
pub fn apply_hunk(project_path: &str, patch: &str, mode: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    if patch.trim().is_empty() || !patch.contains("@@") {
        return Err("Invalid diff hunk patch.".into());
    }
    let mut buf = patch.replace("\r\n", "\n");
    if !buf.ends_with('\n') {
        buf.push('\n');
    }
    let args: &[&str] = match mode.trim() {
        "stage" => &["apply", "--cached", "--unidiff-zero", "--whitespace=nowarn", "-"],
        "unstage" => &["apply", "--cached", "--reverse", "--unidiff-zero", "--whitespace=nowarn", "-"],
        "discard" => &["apply", "--reverse", "--unidiff-zero", "--whitespace=nowarn", "-"],
        _ => return Err("Unknown hunk mode (use stage, unstage, or discard).".into()),
    };
    git_run_stdin(root, args, buf.as_bytes())?;
    Ok(status(project_path))
}

// =============================================================================================
// Stage / Unstage / Discard / Commit / Undo
// =============================================================================================

pub fn stage(project_path: &str, files: &[String]) -> Result<Value, String> {
    let root = Path::new(project_path);
    if files.is_empty() {
        git_run(root, &["add", "-A"])?;
    } else {
        let mut args = vec!["add", "--"];
        for f in files {
            args.push(safe_rel(f)?);
        }
        git_run(root, &args)?;
    }
    Ok(status(project_path))
}

pub fn unstage(project_path: &str, files: &[String]) -> Result<Value, String> {
    let root = Path::new(project_path);
    let has_head = git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_some();
    if files.is_empty() {
        if has_head {
            git_run(root, &["reset", "HEAD"])?;
        } else {
            let _ = git_run(root, &["rm", "-r", "--cached", "."]);
        }
    } else if has_head {
        let mut args = vec!["reset", "HEAD", "--"];
        for f in files {
            args.push(safe_rel(f)?);
        }
        git_run(root, &args)?;
    } else {
        let mut args = vec!["rm", "--cached", "--"];
        for f in files {
            args.push(safe_rel(f)?);
        }
        git_run(root, &args)?;
    }
    Ok(status(project_path))
}

pub fn revert_file(project_path: &str, file: &str) -> Result<Value, String> {
    revert_file_scoped(project_path, file, "all")
}

pub fn revert_file_scoped(project_path: &str, file: &str, scope: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let rel = safe_rel(file)?;
    let tracked = git(root, &["ls-files", "--error-unmatch", "--", rel])
        .map(|s| !s.contains("error:") && !s.is_empty())
        .unwrap_or(false);
    if tracked {
        if scope == "unstaged" {
            // Discard ONLY working-tree changes, preserving anything already staged in the index.
            git_run(root, &["checkout", "--", rel])?;
        } else {
            let has_head = git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_some();
            if has_head {
                let _ = git_run(root, &["reset", "HEAD", "--", rel]);
                if git(root, &["cat-file", "-e", &format!("HEAD:{}", rel)]).is_some() {
                    git_run(root, &["checkout", "HEAD", "--", rel])?;
                } else {
                    // Was newly added (not in HEAD)
                    let target = crate::security::resolve_contained_path(root, rel, false)?;
                    if target.is_file() {
                        std::fs::remove_file(&target).map_err(|e| e.to_string())?;
                    }
                }
            } else {
                let _ = git_run(root, &["rm", "--cached", "--", rel]);
            }
        }
    } else {
        let target = crate::security::resolve_contained_path(root, rel, false)?;
        if target.is_file() {
            std::fs::remove_file(&target).map_err(|e| e.to_string())?;
        }
    }
    Ok(status(project_path))
}

pub fn discard_all(project_path: &str, include_untracked: bool) -> Result<Value, String> {
    let root = Path::new(project_path);
    let _ = git_run(root, &["checkout", "--", "."]);
    if include_untracked {
        let _ = git_run(root, &["clean", "-fd"]);
    }
    Ok(status(project_path))
}

pub fn commit(project_path: &str, message: &str, stage_all: bool) -> Result<Value, String> {
    commit_opts(project_path, message, stage_all, false)
}

pub fn commit_opts(project_path: &str, message: &str, stage_all: bool, amend: bool) -> Result<Value, String> {
    let root = Path::new(project_path);
    let msg = message.trim();
    if msg.is_empty() {
        return Err("Write a commit message first.".into());
    }
    if stage_all {
        git_run(root, &["add", "-A"])?;
    }
    let out = if amend {
        git_run(root, &["commit", "--amend", "-m", msg])?
    } else {
        git_run(root, &["commit", "-m", msg])?
    };
    let hash = git(root, &["rev-parse", "--short", "HEAD"])
        .unwrap_or_default()
        .trim()
        .to_string();
    Ok(json!({ "ok": true, "hash": hash, "output": out, "status": status(project_path) }))
}

/// Soft-undo the latest commit (`git reset --soft HEAD~1`), keeping all changes staged and returning its message.
pub fn undo_last_commit(project_path: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    if git(root, &["rev-parse", "--verify", "--quiet", "HEAD~1"]).is_none() {
        return Err("Cannot undo the initial commit (no parent commit exists).".into());
    }
    let message = git(root, &["log", "-1", "--format=%B"])
        .unwrap_or_default()
        .trim()
        .to_string();
    let undone_sha = git(root, &["rev-parse", "--short", "HEAD"])
        .unwrap_or_default()
        .trim()
        .to_string();
    git_run(root, &["reset", "--soft", "HEAD~1"])?;
    Ok(json!({
        "ok": true,
        "undone_sha": undone_sha,
        "message": message,
        "status": status(project_path),
    }))
}

// =============================================================================================
// Network Operations (Fetch, Pull, Push, PR)
// =============================================================================================

pub fn fetch(project_path: &str, prune: bool) -> Result<Value, String> {
    let root = Path::new(project_path);
    let out = if prune {
        git_network_run(root, &["fetch", "--all", "--prune"], 45)?
    } else {
        git_network_run(root, &["fetch", "--all"], 45)?
    };
    Ok(json!({ "ok": true, "output": out, "status": status(project_path) }))
}

pub fn pull(project_path: &str, rebase: bool) -> Result<Value, String> {
    let root = Path::new(project_path);
    let args: &[&str] = if rebase { &["pull", "--rebase"] } else { &["pull"] };
    match git_network_run(root, args, 60) {
        Ok(out) => Ok(json!({ "ok": true, "conflicted": false, "output": out, "status": status(project_path) })),
        Err(err) => {
            let st = status(project_path);
            let conflicted = st["conflicts"].as_array().map(|a| !a.is_empty()).unwrap_or(false)
                || st["in_merge"].as_bool().unwrap_or(false)
                || st["in_rebase"].as_bool().unwrap_or(false);
            if conflicted {
                Ok(json!({ "ok": false, "conflicted": true, "output": err, "status": st }))
            } else {
                Err(err)
            }
        }
    }
}

pub fn push(project_path: &str, set_upstream: bool) -> Result<Value, String> {
    let root = Path::new(project_path);
    let has_upstream = git(root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).is_some();
    let out = if set_upstream || !has_upstream {
        git_network_run(root, &["push", "-u", "origin", "HEAD"], 60)?
    } else {
        git_network_run(root, &["push"], 60)?
    };
    Ok(json!({ "ok": true, "output": out, "status": status(project_path) }))
}

fn find_gh() -> Option<PathBuf> {
    if let Some(p) = find_tool("gh") {
        return Some(p);
    }
    if cfg!(windows) {
        let p = PathBuf::from(r"C:\Program Files\GitHub CLI\gh.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn create_pr(project_path: &str, title: &str, body: &str, base: &str, draft: bool) -> Result<Value, String> {
    let root = Path::new(project_path);
    let gh = find_gh().ok_or("GitHub CLI (gh) is not installed on this machine")?;
    let title = title.trim();
    if title.is_empty() {
        return Err("A pull request needs a title.".into());
    }
    // Push current branch to origin with upstream tracking first (with SSH enabled).
    let _ = git_network_run(root, &["push", "-u", "origin", "HEAD"], 60)?;

    let mut args = vec!["pr", "create", "--title", title, "--body", body.trim()];
    if !base.trim().is_empty() {
        args.push("--base");
        args.push(base.trim());
    }
    if draft {
        args.push("--draft");
    }
    let mut cmd = command(&gh);
    cmd.args(&args).current_dir(root);
    let out = cmd.output().map_err(|e| format!("Could not start gh: {}", e))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() {
        return Err(if stderr.is_empty() { stdout } else { stderr });
    }
    let url = stdout
        .lines()
        .rev()
        .find(|l| l.starts_with("http"))
        .unwrap_or(&stdout)
        .to_string();
    Ok(json!({ "ok": true, "url": url, "output": stdout }))
}

// =============================================================================================
// Branches, Merge & Conflict Resolution
// =============================================================================================

pub fn branches_list(project_path: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let fmt = "%(refname:short)%09%(refname)%09%(HEAD)%09%(objectname:short)%09%(upstream:short)%09%(upstream:track,nobracket)%09%(committerdate:relative)%09%(contents:subject)";
    let raw = git_run_raw_stdout(
        root,
        &["for-each-ref", "--sort=-committerdate", &format!("--format={}", fmt), "refs/heads", "refs/remotes"],
    )?;

    let mut current = String::new();
    let mut local = vec![];
    let mut remote = vec![];

    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.splitn(8, '\t').collect();
        if cols.len() < 8 {
            continue;
        }
        let name = cols[0].trim();
        let full_ref = cols[1].trim();
        let is_head = cols[2].trim() == "*";
        let sha = cols[3].trim();
        let upstream = cols[4].trim();
        let track = cols[5].trim();
        let rel_date = cols[6].trim();
        let subject = cols[7].trim();

        if full_ref.ends_with("/HEAD") {
            continue;
        }
        let mut ahead = 0i64;
        let mut behind = 0i64;
        let mut gone = false;
        if !track.is_empty() {
            for part in track.split(',') {
                let p = part.trim();
                if let Some(n) = p.strip_prefix("ahead ") {
                    ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = p.strip_prefix("behind ") {
                    behind = n.parse().unwrap_or(0);
                } else if p == "gone" {
                    gone = true;
                }
            }
        }
        if is_head {
            current = name.to_string();
        }
        let item = json!({
            "name": name,
            "current": is_head,
            "sha": sha,
            "upstream": upstream,
            "ahead": ahead,
            "behind": behind,
            "gone": gone,
            "rel_date": rel_date,
            "subject": subject,
            "is_remote": full_ref.starts_with("refs/remotes/"),
        });
        if full_ref.starts_with("refs/heads/") {
            local.push(item);
        } else if full_ref.starts_with("refs/remotes/") {
            remote.push(item);
        }
    }

    Ok(json!({ "current": current, "local": local, "remote": remote }))
}

pub fn branch_checkout(project_path: &str, name: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let b = safe_branch_name(name)?;
    let local_exists = git(root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{}", b)]).is_some();
    if local_exists {
        git_run(root, &["checkout", b])?;
    } else if git(root, &["show-ref", "--verify", "--quiet", &format!("refs/remotes/{}", b)]).is_some() {
        // Track remote branch (e.g. `origin/feature/x` -> local `feature/x`)
        let local_name = b.split_once('/').map(|(_, rest)| rest).unwrap_or(b);
        if git(root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{}", local_name)]).is_some() {
            git_run(root, &["checkout", local_name])?;
        } else {
            git_run(root, &["checkout", "--track", b])?;
        }
    } else {
        git_run(root, &["checkout", b])?;
    }
    Ok(json!({ "ok": true, "branch": b, "status": status(project_path) }))
}

pub fn branch_create(
    project_path: &str,
    name: &str,
    base: &str,
    checkout: bool,
    forbid_agent_prefix: bool,
) -> Result<Value, String> {
    let root = Path::new(project_path);
    let b = safe_branch_name(name)?;
    if forbid_agent_prefix {
        let lower = b.to_lowercase();
        if lower.starts_with("claude/") || lower.starts_with("codex/") || lower.starts_with("antigravity/") {
            return Err(
                "Blocked by Keystone guardrail: use a task-type branch name (e.g. feature/..., bugfix/...) instead of an agent-named branch."
                    .into(),
            );
        }
    }
    let base_clean = base.trim();
    if !base_clean.is_empty() && base_clean.starts_with('-') {
        return Err("Invalid base ref.".into());
    }
    if checkout {
        if base_clean.is_empty() {
            git_run(root, &["checkout", "-b", b])?;
        } else {
            git_run(root, &["checkout", "-b", b, base_clean])?;
        }
    } else if base_clean.is_empty() {
        git_run(root, &["branch", b])?;
    } else {
        git_run(root, &["branch", b, base_clean])?;
    }
    Ok(json!({ "ok": true, "branch": b, "status": status(project_path) }))
}

pub fn branch_delete(project_path: &str, name: &str, force: bool) -> Result<Value, String> {
    let root = Path::new(project_path);
    let b = safe_branch_name(name)?;
    let cur = git(root, &["branch", "--show-current"]).unwrap_or_default();
    if cur.trim() == b {
        return Err("Cannot delete the currently checked-out branch. Switch branches first.".into());
    }
    let flag = if force { "-D" } else { "-d" };
    git_run(root, &["branch", flag, b])?;
    Ok(json!({ "ok": true, "deleted": b, "branches": branches_list(project_path)? }))
}

pub fn merge_branch(project_path: &str, source: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let b = safe_branch_name(source)?;
    match git_run(root, &["merge", "--no-edit", b]) {
        Ok(out) => Ok(json!({ "ok": true, "conflicted": false, "output": out, "status": status(project_path) })),
        Err(err) => {
            let st = status(project_path);
            let conflicted = st["conflicts"].as_array().map(|a| !a.is_empty()).unwrap_or(false)
                || st["in_merge"].as_bool().unwrap_or(false);
            if conflicted {
                Ok(json!({ "ok": false, "conflicted": true, "output": err, "status": st }))
            } else {
                Err(err)
            }
        }
    }
}

pub fn abort_operation(project_path: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let gdir = git_dir_path(root).ok_or("Not a git repository")?;
    if gdir.join("MERGE_HEAD").exists() {
        git_run(root, &["merge", "--abort"])?;
        return Ok(json!({ "ok": true, "aborted": "merge", "status": status(project_path) }));
    }
    if gdir.join("rebase-merge").exists() || gdir.join("rebase-apply").exists() {
        git_run(root, &["rebase", "--abort"])?;
        return Ok(json!({ "ok": true, "aborted": "rebase", "status": status(project_path) }));
    }
    if gdir.join("CHERRY_PICK_HEAD").exists() {
        git_run(root, &["cherry-pick", "--abort"])?;
        return Ok(json!({ "ok": true, "aborted": "cherry-pick", "status": status(project_path) }));
    }
    Err("No merge, rebase, or cherry-pick in progress.".into())
}

pub fn conflict_resolve(project_path: &str, file: &str, strategy: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let rel = safe_rel(file)?;
    match strategy.trim() {
        "ours" => {
            git_run(root, &["checkout", "--ours", "--", rel])?;
            git_run(root, &["add", "--", rel])?;
        }
        "theirs" => {
            git_run(root, &["checkout", "--theirs", "--", rel])?;
            git_run(root, &["add", "--", rel])?;
        }
        "mark_resolved" => {
            git_run(root, &["add", "--", rel])?;
        }
        _ => return Err("Unknown conflict strategy (use ours, theirs, or mark_resolved).".into()),
    }
    Ok(status(project_path))
}

/// Extract structured conflict blocks from a conflicted file so an AI agent can resolve it cleanly.
pub fn conflict_context(project_path: &str, file: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let rel = safe_rel(file)?;
    let safe_path = crate::security::resolve_contained_path(root, rel, true)?;
    let raw = std::fs::read_to_string(&safe_path).map_err(|e| format!("Could not read conflicted file: {}", e))?;
    let redacted = crate::security::redact_secrets(&raw);

    let mut blocks: Vec<Value> = vec![];
    let lines: Vec<&str> = redacted.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].starts_with("<<<<<<<") {
            let start_line = i + 1;
            let ours_label = lines[i].trim_start_matches('<').trim().to_string();
            let mut ours = vec![];
            let mut theirs = vec![];
            let mut theirs_label = String::new();
            let mut in_theirs = false;
            i += 1;
            while i < lines.len() && !lines[i].starts_with(">>>>>>>") {
                if lines[i].starts_with("=======") && !in_theirs {
                    in_theirs = true;
                } else if in_theirs {
                    theirs.push(lines[i]);
                } else {
                    ours.push(lines[i]);
                }
                i += 1;
            }
            if i < lines.len() && lines[i].starts_with(">>>>>>>") {
                theirs_label = lines[i].trim_start_matches('>').trim().to_string();
            }
            blocks.push(json!({
                "start_line": start_line,
                "end_line": i + 1,
                "ours_label": ours_label,
                "theirs_label": theirs_label,
                "ours": truncate(&ours.join("\n"), 2000),
                "theirs": truncate(&theirs.join("\n"), 2000),
            }));
        }
        i += 1;
    }

    let branch = git(root, &["branch", "--show-current"])
        .unwrap_or_default()
        .trim()
        .to_string();
    Ok(json!({
        "file": rel,
        "branch": branch,
        "conflict_count": blocks.len(),
        "blocks": blocks,
    }))
}

// =============================================================================================
// Stashes & AI Safety Checkpoints
// =============================================================================================

const CHECKPOINT_PREFIX: &str = "keystone-checkpoint:";

pub fn stashes_list(project_path: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let raw = git(root, &["stash", "list", "--format=%gd%x09%h%x09%cr%x09%gs"]).unwrap_or_default();
    let mut stashes = vec![];
    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.splitn(4, '\t').collect();
        if cols.len() < 4 {
            continue;
        }
        let ref_id = cols[0].trim();
        let sha = cols[1].trim();
        let rel_date = cols[2].trim();
        let msg = cols[3].trim();
        let is_checkpoint = msg.contains(CHECKPOINT_PREFIX);
        let label = if let Some((_, after)) = msg.split_once(CHECKPOINT_PREFIX) {
            after.trim().to_string()
        } else {
            msg.to_string()
        };
        stashes.push(json!({
            "ref": ref_id,
            "sha": sha,
            "rel_date": rel_date,
            "message": msg,
            "label": label,
            "is_checkpoint": is_checkpoint,
        }));
    }
    Ok(json!({ "stashes": stashes }))
}

/// Save a git stash, or when `snapshot_only = true`, save a non-destructive AI Checkpoint snapshot
/// in `refs/stash` without wiping your working tree!
pub fn stash_save(
    project_path: &str,
    message: &str,
    include_untracked: bool,
    snapshot_only: bool,
) -> Result<Value, String> {
    let root = Path::new(project_path);
    let clean_msg = message.trim();

    if snapshot_only {
        let label = if clean_msg.is_empty() {
            "Snapshot before agent run".to_string()
        } else {
            clean_msg.to_string()
        };
        let full_msg = format!("{} {}", CHECKPOINT_PREFIX, label);

        // Check if there are any untracked files when `include_untracked` is true.
        let has_untracked = include_untracked
            && git(root, &["ls-files", "--others", "--exclude-standard"])
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);

        if !has_untracked {
            // Zero-touch atomic snapshot via `git stash create` + `git stash store`!
            let oid = git_run(root, &["stash", "create", &full_msg])?;
            let oid = oid.trim();
            if oid.is_empty() {
                return Err("Working tree has no changes to checkpoint.".into());
            }
            git_run(root, &["stash", "store", "-m", &full_msg, oid])?;
        } else {
            // Includes untracked files: push -u, then immediately restore working tree + index.
            let out = git_run(root, &["stash", "push", "-u", "-m", &full_msg])?;
            if out.contains("No local changes to save") {
                return Err("Working tree has no changes to checkpoint.".into());
            }
            let _ = git_run(root, &["stash", "apply", "--index", "stash@{0}"]);
        }

        return Ok(json!({
            "ok": true,
            "checkpoint": true,
            "label": label,
            "status": status(project_path),
            "stashes": stashes_list(project_path)?["stashes"],
        }));
    }

    let mut args = vec!["stash", "push"];
    if include_untracked {
        args.push("-u");
    }
    if !clean_msg.is_empty() {
        args.push("-m");
        args.push(clean_msg);
    }
    let out = git_run(root, &args)?;
    if out.contains("No local changes to save") {
        return Err("No local changes to stash.".into());
    }
    Ok(json!({
        "ok": true,
        "checkpoint": false,
        "output": out,
        "status": status(project_path),
        "stashes": stashes_list(project_path)?["stashes"],
    }))
}

pub fn stash_apply(project_path: &str, ref_id: &str, pop: bool) -> Result<Value, String> {
    let root = Path::new(project_path);
    let r = safe_stash_ref(ref_id)?;
    let cmd = if pop { "pop" } else { "apply" };
    match git_run(root, &["stash", cmd, &r]) {
        Ok(out) => Ok(json!({
            "ok": true,
            "conflicted": false,
            "output": out,
            "status": status(project_path),
            "stashes": stashes_list(project_path)?["stashes"],
        })),
        Err(err) => {
            let st = status(project_path);
            let conflicted = st["conflicts"].as_array().map(|a| !a.is_empty()).unwrap_or(false);
            if conflicted {
                Ok(json!({
                    "ok": false,
                    "conflicted": true,
                    "output": err,
                    "status": st,
                    "stashes": stashes_list(project_path)?["stashes"],
                }))
            } else {
                Err(err)
            }
        }
    }
}

pub fn stash_drop(project_path: &str, ref_id: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let r = safe_stash_ref(ref_id)?;
    git_run(root, &["stash", "drop", &r])?;
    Ok(json!({
        "ok": true,
        "status": status(project_path),
        "stashes": stashes_list(project_path)?["stashes"],
    }))
}

pub fn stash_show(project_path: &str, ref_id: &str) -> Result<String, String> {
    let root = Path::new(project_path);
    let r = safe_stash_ref(ref_id)?;
    let out = git_run_raw_stdout(root, &["stash", "show", "-p", "--include-untracked", "--no-color", &r])?;
    Ok(truncate(&out, 200_000))
}

// =============================================================================================
// Commit Log / Graph, Inspector, Cherry-Pick, Revert Commit & Blame
// =============================================================================================

fn parse_ref_decorations(raw: &str) -> Vec<Value> {
    let mut out = vec![];
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(branch) = part.strip_prefix("HEAD -> ") {
            out.push(json!({ "name": branch.trim(), "kind": "head" }));
        } else if let Some(tag) = part.strip_prefix("tag: ") {
            out.push(json!({ "name": tag.trim(), "kind": "tag" }));
        } else if part == "HEAD" {
            out.push(json!({ "name": "HEAD", "kind": "head" }));
        } else if part.contains('/') {
            out.push(json!({ "name": part, "kind": "remote" }));
        } else {
            out.push(json!({ "name": part, "kind": "branch" }));
        }
    }
    out
}

pub fn log(
    project_path: &str,
    limit: usize,
    all_branches: bool,
    file_filter: &str,
    search: &str,
) -> Result<Value, String> {
    let root = Path::new(project_path);
    if git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_none() {
        return Ok(json!({ "commits": [] }));
    }
    let n = format!("-n{}", limit.clamp(1, 200));
    let mut args: Vec<String> = vec![
        "log".into(),
        "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ar%x1f%D%x1f%s".into(),
        n,
    ];
    if all_branches {
        args.push("--all".into());
    }
    let q = search.trim();
    if !q.is_empty() && !q.starts_with('-') {
        args.push(format!("--grep={}", q));
        args.push("-i".into());
    }
    let f = file_filter.trim();
    if !f.is_empty() {
        let rel = safe_rel(f)?;
        args.push("--".into());
        args.push(rel.to_string());
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let raw = git_run_raw_stdout(root, &arg_refs)?;

    // Compute clean graph lanes (0..N) for visual branch rails in the UI.
    let mut active_lanes: Vec<String> = vec![];
    let mut commits: Vec<Value> = vec![];

    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\x1f').collect();
        if cols.len() < 7 {
            continue;
        }
        let hash = cols[0].trim().to_string();
        let short_hash = cols[1].trim().to_string();
        let parents: Vec<String> = cols[2]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let author = cols[3].trim().to_string();
        let rel_date = cols[4].trim().to_string();
        let refs = parse_ref_decorations(cols[5].trim());
        let subject = cols[6].trim().to_string();

        let lane = if let Some(pos) = active_lanes.iter().position(|h| h == &hash) {
            pos
        } else {
            active_lanes.push(hash.clone());
            active_lanes.len() - 1
        };

        let mut next_lanes = active_lanes.clone();
        if parents.is_empty() {
            next_lanes.remove(lane);
        } else {
            next_lanes[lane] = parents[0].clone();
            for p in parents.iter().skip(1) {
                if !next_lanes.contains(p) {
                    next_lanes.push(p.clone());
                }
            }
            // Deduplicate any converging lane that now points to the same commit
            let mut dedup: Vec<String> = vec![];
            for l in next_lanes {
                if !dedup.contains(&l) {
                    dedup.push(l);
                }
            }
            next_lanes = dedup;
        }
        let lane_count = active_lanes.len().max(next_lanes.len()).clamp(1, 8);
        active_lanes = next_lanes;

        commits.push(json!({
            "hash": hash,
            "short_hash": short_hash,
            "parents": parents,
            "is_merge": cols[2].split_whitespace().count() > 1,
            "author": author,
            "rel_date": rel_date,
            "refs": refs,
            "subject": subject,
            "lane": lane.min(7),
            "lane_count": lane_count,
        }));
    }

    Ok(json!({ "commits": commits }))
}

pub fn commit_detail(project_path: &str, sha: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let sha = sha.trim();
    if !valid_sha(sha) {
        return Err("Invalid commit SHA.".into());
    }
    let meta_raw = git_run_raw_stdout(
        root,
        &["show", "-s", "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%ai%x1f%ar%x1f%s%x1f%b", sha],
    )?;
    let cols: Vec<&str> = meta_raw.splitn(9, '\x1f').collect();
    if cols.len() < 9 {
        return Err("Commit not found.".into());
    }
    let numstat_raw = git(root, &["show", "--numstat", "--format=", sha]).unwrap_or_default();
    let ns_map = parse_numstat(&numstat_raw);
    let name_status_raw = git(root, &["show", "--name-status", "--format=", sha]).unwrap_or_default();

    let mut files = vec![];
    for line in name_status_raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut it = line.split('\t');
        let st_code = it.next().unwrap_or("M").trim();
        let p1 = it.next().unwrap_or("").trim();
        let p2 = it.next().map(str::trim);
        let path = p2.unwrap_or(p1).replace('\\', "/");
        if path.is_empty() {
            continue;
        }
        let code_first = st_code.chars().next().unwrap_or('M').to_string();
        let (a, d) = ns_map.get(&path).copied().unwrap_or((0, 0));
        files.push(json!({
            "path": path,
            "state": code_to_state(&code_first),
            "added": a,
            "deleted": d,
        }));
    }

    Ok(json!({
        "hash": cols[0].trim(),
        "short_hash": cols[1].trim(),
        "parents": cols[2].split_whitespace().collect::<Vec<_>>(),
        "author": cols[3].trim(),
        "email": cols[4].trim(),
        "date": cols[5].trim(),
        "rel_date": cols[6].trim(),
        "subject": cols[7].trim(),
        "body": cols[8].trim(),
        "files": files,
    }))
}

pub fn cherry_pick(project_path: &str, sha: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let sha = sha.trim();
    if !valid_sha(sha) {
        return Err("Invalid commit SHA.".into());
    }
    match git_run(root, &["cherry-pick", sha]) {
        Ok(out) => Ok(json!({ "ok": true, "conflicted": false, "output": out, "status": status(project_path) })),
        Err(err) => {
            let st = status(project_path);
            let conflicted = st["conflicts"].as_array().map(|a| !a.is_empty()).unwrap_or(false)
                || st["in_cherry_pick"].as_bool().unwrap_or(false);
            if conflicted {
                Ok(json!({ "ok": false, "conflicted": true, "output": err, "status": st }))
            } else {
                Err(err)
            }
        }
    }
}

pub fn revert_commit(project_path: &str, sha: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let sha = sha.trim();
    if !valid_sha(sha) {
        return Err("Invalid commit SHA.".into());
    }
    match git_run(root, &["revert", "--no-edit", sha]) {
        Ok(out) => Ok(json!({ "ok": true, "conflicted": false, "output": out, "status": status(project_path) })),
        Err(err) => {
            let st = status(project_path);
            let conflicted = st["conflicts"].as_array().map(|a| !a.is_empty()).unwrap_or(false);
            if conflicted {
                Ok(json!({ "ok": false, "conflicted": true, "output": err, "status": st }))
            } else {
                Err(err)
            }
        }
    }
}

pub fn blame(project_path: &str, file: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let rel = safe_rel(file)?;
    let _ = crate::security::resolve_contained_path(root, rel, true)?;
    let raw = git_run_raw_stdout(root, &["blame", "--line-porcelain", "--", rel])?;

    let mut lines_out = vec![];
    let mut cur_hash = String::new();
    let mut cur_line: usize = 0;
    let mut cur_author = String::new();
    let mut cur_time: i64 = 0;
    let mut cur_summary = String::new();

    for l in raw.lines() {
        if let Some(code) = l.strip_prefix('\t') {
            if lines_out.len() < 1500 {
                let short_hash: String = cur_hash.chars().take(8).collect();
                lines_out.push(json!({
                    "line": cur_line,
                    "hash": cur_hash,
                    "short_hash": short_hash,
                    "author": cur_author,
                    "time": cur_time,
                    "summary": cur_summary,
                    "text": code,
                }));
            }
        } else if let Some(a) = l.strip_prefix("author ") {
            cur_author = a.trim().to_string();
        } else if let Some(t) = l.strip_prefix("author-time ") {
            cur_time = t.trim().parse().unwrap_or(0);
        } else if let Some(s) = l.strip_prefix("summary ") {
            cur_summary = s.trim().to_string();
        } else {
            let mut parts = l.split_whitespace();
            if let (Some(h), Some(_orig), Some(final_ln)) = (parts.next(), parts.next(), parts.next()) {
                if h.len() == 40 && h.chars().all(|c| c.is_ascii_hexdigit()) {
                    cur_hash = h.to_string();
                    cur_line = final_ln.parse().unwrap_or(lines_out.len() + 1);
                }
            }
        }
    }
    Ok(json!({ "file": rel, "lines": lines_out }))
}

// =============================================================================================
// Git Worktrees (parallel isolated threads)
// =============================================================================================

pub fn worktrees_list(project_path: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let raw = git_run(root, &["worktree", "list", "--porcelain"])?;
    let canon_root = root.canonicalize().ok();
    let mut out = vec![];
    let mut cur_path = String::new();
    let mut cur_head = String::new();
    let mut cur_branch = String::new();

    let flush = |out: &mut Vec<Value>, path: &mut String, head: &mut String, branch: &mut String| {
        if path.is_empty() {
            return;
        }
        let is_main = canon_root
            .as_ref()
            .and_then(|r| Path::new(path.as_str()).canonicalize().ok().map(|c| c == *r))
            .unwrap_or(false);
        out.push(json!({
            "path": path.clone(),
            "head": head.chars().take(8).collect::<String>(),
            "branch": branch.clone(),
            "is_main": is_main,
        }));
        path.clear();
        head.clear();
        branch.clear();
    };

    for line in raw.lines() {
        if line.trim().is_empty() {
            flush(&mut out, &mut cur_path, &mut cur_head, &mut cur_branch);
        } else if let Some(p) = line.strip_prefix("worktree ") {
            cur_path = p.trim().to_string();
        } else if let Some(h) = line.strip_prefix("HEAD ") {
            cur_head = h.trim().to_string();
        } else if let Some(b) = line.strip_prefix("branch ") {
            cur_branch = b.trim().trim_start_matches("refs/heads/").to_string();
        }
    }
    flush(&mut out, &mut cur_path, &mut cur_head, &mut cur_branch);
    Ok(json!({ "worktrees": out }))
}

pub fn worktree_create(project_path: &str, branch: &str, base: &str, forbid_agent_prefix: bool) -> Result<Value, String> {
    let root = Path::new(project_path);
    let b = safe_branch_name(branch)?;
    if base.trim().starts_with('-') {
        return Err("Invalid base ref name.".into());
    }
    if forbid_agent_prefix {
        let lower = b.to_lowercase();
        if lower.starts_with("claude/") || lower.starts_with("codex/") || lower.starts_with("antigravity/") {
            return Err("Blocked by Keystone guardrail: use a task-type branch name (e.g. feature/..., bugfix/...) instead of an agent-named branch.".into());
        }
    }
    let parent = root.parent().ok_or("Could not resolve parent folder for worktree")?;
    let repo_name = basename(project_path);
    let wt_base = parent.join(format!("{}-worktrees", repo_name));
    let dest = wt_base.join(b.replace('/', std::path::MAIN_SEPARATOR_STR));
    if dest.exists() {
        return Err(format!("Worktree folder already exists: {}", dest.display()));
    }
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let dest_str = dest.to_string_lossy().to_string();
    let exists = git(root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{}", b)]).is_some();
    if exists {
        git_run(root, &["worktree", "add", &dest_str, b])?;
    } else if !base.trim().is_empty() {
        git_run(root, &["worktree", "add", "-b", b, &dest_str, base.trim()])?;
    } else {
        git_run(root, &["worktree", "add", "-b", b, &dest_str])?;
    }
    Ok(json!({ "path": dest_str, "branch": b }))
}

pub fn init_repo(dir: &Path) -> Result<(), String> {
    if which("git").is_none() {
        return Ok(());
    }
    if git_run(dir, &["init", "-b", "main"]).is_ok() {
        return Ok(());
    }
    git_run(dir, &["init"]).map(|_| ())
}

pub fn worktree_remove(project_path: &str, worktree_path: &str, force: bool) -> Result<Value, String> {
    let root = Path::new(project_path);
    let p = worktree_path.trim();
    if p.is_empty() || p.starts_with('-') {
        return Err("Missing or invalid worktree path".into());
    }
    if force {
        git_run(root, &["worktree", "remove", "--force", "--", p])?;
    } else {
        git_run(root, &["worktree", "remove", "--", p])?;
    }
    worktrees_list(project_path)
}

// =============================================================================================
// Fast Freshness, Drift & Context Helpers (Memory v2, Dreaming & AI VCS)
// =============================================================================================

pub(crate) fn git_fast(cwd: &Path, args: &[&str]) -> Option<String> {
    let exe = which("git")?;
    let mut full: Vec<&str> = LOCAL_GIT_FLAGS.to_vec();
    full.extend_from_slice(args);
    run_capture(&exe, &full, Some(cwd), Duration::from_secs(4))
}

pub(crate) fn valid_sha(sha: &str) -> bool {
    let s = sha.trim();
    s.len() >= 6 && s.len() <= 40 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Detect the repo's default base branch (`main`, `master`, or `origin/HEAD` target).
pub fn default_base_branch(project_path: &str) -> String {
    let root = Path::new(project_path);
    if let Some(sym) = git_fast(root, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]) {
        let trimmed = sym.trim();
        if let Some((_, b)) = trimmed.split_once('/') {
            if !b.is_empty() {
                return b.to_string();
            }
        }
    }
    for cand in ["main", "master", "develop"] {
        if git_fast(root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{}", cand)]).is_some()
            || git_fast(root, &["show-ref", "--verify", "--quiet", &format!("refs/remotes/origin/{}", cand)]).is_some()
        {
            return cand.to_string();
        }
    }
    "main".to_string()
}

/// Gather unified working-tree or staged diff (plus truncated untracked previews) for AI VCS tools.
pub fn working_diff_bundle(project_path: &str, scope: &str, max_bytes: usize) -> (String, String, bool) {
    let root = Path::new(project_path);
    let has_head = git_fast(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_some();
    let staged_patch = git(root, &["diff", "--no-ext-diff", "--cached", "--no-color"]).unwrap_or_default();
    let staged_stat = git(root, &["diff", "--cached", "--stat"]).unwrap_or_default();

    let (used_staged, stat, mut patch) = match scope {
        "staged" => (true, staged_stat, staged_patch),
        "unstaged" => (
            false,
            git(root, &["diff", "--stat"]).unwrap_or_default(),
            git(root, &["diff", "--no-ext-diff", "--no-color"]).unwrap_or_default(),
        ),
        _ => {
            if !staged_patch.trim().is_empty() && scope == "auto" {
                (true, staged_stat, staged_patch)
            } else if has_head {
                (
                    false,
                    git(root, &["diff", "HEAD", "--stat"]).unwrap_or_default(),
                    git(root, &["diff", "--no-ext-diff", "HEAD", "--no-color"]).unwrap_or_default(),
                )
            } else {
                (true, staged_stat, staged_patch)
            }
        }
    };

    // Include untracked files when scanning full working tree (`all` / `unstaged` / `auto` with no staged diff).
    if !used_staged {
        if let Some(untracked_raw) = git(root, &["ls-files", "--others", "--exclude-standard"]) {
            for rel in untracked_raw.lines().map(str::trim).filter(|s| !s.is_empty()).take(12) {
                if patch.len() >= max_bytes {
                    break;
                }
                if let Ok(d) = synthetic_new_file_diff(root, rel) {
                    if !patch.is_empty() && !patch.ends_with('\n') {
                        patch.push('\n');
                    }
                    patch.push_str(&truncate(&d, 4000));
                }
            }
        }
    }

    (truncate(&stat, 4000), truncate(&patch, max_bytes), used_staged)
}

/// Gather branch log + diffstat + diff against `base` for AI PR description generation.
pub fn branch_diff_against(project_path: &str, base: &str, max_bytes: usize) -> (String, String, String) {
    let root = Path::new(project_path);
    let base_ref = if git_fast(root, &["rev-parse", "--verify", "--quiet", base]).is_some() {
        base.to_string()
    } else if git_fast(root, &["rev-parse", "--verify", "--quiet", &format!("origin/{}", base)]).is_some() {
        format!("origin/{}", base)
    } else {
        "HEAD~5".to_string()
    };
    let range = format!("{}..HEAD", base_ref);
    let commits = git(root, &["log", "--oneline", "-n", "40", &range]).unwrap_or_default();
    let stat = git(root, &["diff", "--stat", &range]).unwrap_or_default();
    let patch = git(root, &["diff", "--no-ext-diff", "--no-color", &range]).unwrap_or_default();
    (truncate(&commits, 3000), truncate(&stat, 3000), truncate(&patch, max_bytes))
}

/// Current `(short_sha, branch)` for a project repository, if it is a git repo with at least one commit.
pub fn head_info(project_path: &str) -> Option<(String, String)> {
    let root = Path::new(project_path);
    if !root.is_dir() {
        return None;
    }
    let sha = git_fast(root, &["rev-parse", "--short=12", "HEAD"])?.trim().to_string();
    if !valid_sha(&sha) {
        return None;
    }
    let branch = git_fast(root, &["branch", "--show-current"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "detached".into());
    Some((sha, branch))
}

/// Dirty (modified/added/deleted) tracked & untracked repo-relative paths in the working tree.
pub fn dirty_files(project_path: &str) -> Vec<String> {
    let root = Path::new(project_path);
    let Some(raw) = git_fast(root, &["status", "--porcelain=v1"]) else {
        return vec![];
    };
    let mut out = vec![];
    for line in raw.lines() {
        if line.len() < 4 {
            continue;
        }
        let mut p = line[3..].trim().trim_matches('"').replace('\\', "/");
        if let Some((_, to)) = p.split_once(" -> ") {
            p = to.to_string();
        }
        if !p.is_empty() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Returns `(commits_behind, changed_files_since_sha)` including working-tree edits.
pub fn drift_since(project_path: &str, since_sha: &str) -> (i64, Vec<String>) {
    let root = Path::new(project_path);
    if !root.is_dir() || !valid_sha(since_sha) {
        return (0, vec![]);
    }
    let range = format!("{}..HEAD", since_sha.trim());
    let commits = git_fast(root, &["rev-list", "--count", &range])
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let mut changed: Vec<String> = vec![];
    if commits > 0 {
        if let Some(raw) = git_fast(root, &["diff", "--name-only", &range]) {
            for line in raw.lines() {
                let p = line.trim().replace('\\', "/");
                if !p.is_empty() && !changed.contains(&p) {
                    changed.push(p);
                }
            }
        }
    }
    for p in dirty_files(project_path) {
        if !changed.contains(&p) {
            changed.push(p);
        }
    }
    (commits, changed)
}

/// Count commits since `since_sha` that touched any of `paths`, plus return which of `paths` changed in commits or working tree.
pub fn file_drift_since(project_path: &str, since_sha: &str, paths: &[String]) -> (i64, Vec<String>) {
    let root = Path::new(project_path);
    if !root.is_dir() || paths.is_empty() {
        return (0, vec![]);
    }
    let dirty = dirty_files(project_path);
    let mut modified: Vec<String> = vec![];
    let mut commits = 0i64;
    if valid_sha(since_sha) {
        let range = format!("{}..HEAD", since_sha.trim());
        let mut args: Vec<&str> = vec!["rev-list", "--count", &range, "--"];
        for p in paths {
            args.push(p.as_str());
        }
        commits = git_fast(root, &args)
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        if commits > 0 {
            let mut dargs: Vec<&str> = vec!["diff", "--name-only", &range, "--"];
            for p in paths {
                dargs.push(p.as_str());
            }
            if let Some(raw) = git_fast(root, &dargs) {
                for line in raw.lines() {
                    let p = line.trim().replace('\\', "/");
                    if !p.is_empty() && !modified.contains(&p) {
                        modified.push(p);
                    }
                }
            }
        }
    }
    for p in paths {
        let norm = p.replace('\\', "/");
        if dirty.iter().any(|d| d.eq_ignore_ascii_case(&norm)) && !modified.iter().any(|m| m.eq_ignore_ascii_case(&norm)) {
            modified.push(norm);
        }
    }
    (commits, modified)
}

/// Compact recent commit log (`hash subject`) for reflection/dreaming grounding.
pub fn recent_commits(project_path: &str, limit: usize) -> Vec<String> {
    let root = Path::new(project_path);
    if !root.is_dir() {
        return vec![];
    }
    let n = format!("-n{}", limit.clamp(1, 30));
    git_fast(root, &["log", "--oneline", &n])
        .map(|raw| raw.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
        .unwrap_or_default()
}

/// Compact git log + diffstat for specific files since `since_sha` (used by Dreaming to re-verify stale memories).
pub fn file_change_log(project_path: &str, since_sha: &str, paths: &[String]) -> String {
    let root = Path::new(project_path);
    if !root.is_dir() || paths.is_empty() {
        return String::new();
    }
    if valid_sha(since_sha) {
        let range = format!("{}..HEAD", since_sha.trim());
        let mut args: Vec<&str> = vec!["log", "--oneline", "--stat", "-n5", &range, "--"];
        for p in paths {
            args.push(p.as_str());
        }
        if let Some(out) = git_fast(root, &args) {
            if !out.trim().is_empty() {
                return truncate(out.trim(), 1200);
            }
        }
    }
    String::new()
}

// =============================================================================================
// Unit Tests
// =============================================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_temp_repo() -> Option<PathBuf> {
        which("git")?;
        let dir = std::env::temp_dir().join(format!("ks-git-test-{}", crate::util::new_id("g")));
        std::fs::create_dir_all(&dir).unwrap();
        init_repo(&dir).unwrap();
        git_run(&dir, &["config", "user.email", "test@keystone.local"]).unwrap();
        git_run(&dir, &["config", "user.name", "Keystone Test"]).unwrap();
        std::fs::write(dir.join("app.txt"), "line1\nline2\nline3\nline4\nline5\n").unwrap();
        git_run(&dir, &["add", "-A"]).unwrap();
        git_run(&dir, &["commit", "-m", "init: initial commit"]).unwrap();
        Some(dir)
    }

    #[test]
    fn status_splits_partially_staged_and_scoped_diffs() {
        let Some(dir) = mk_temp_repo() else { return };
        let p = dir.to_string_lossy().to_string();

        // Stage one edit, then make a second unstaged edit -> `MM`
        std::fs::write(dir.join("app.txt"), "line1-staged\nline2\nline3\nline4\nline5\n").unwrap();
        stage(&p, &["app.txt".into()]).unwrap();
        std::fs::write(dir.join("app.txt"), "line1-staged\nline2\nline3\nline4\nline5-unstaged\n").unwrap();
        std::fs::write(dir.join("brand_new.txt"), "hello\n").unwrap();

        let st = status(&p);
        assert_eq!(st["is_repo"], true);
        assert_eq!(st["staged_files"].as_array().unwrap().len(), 1);
        assert_eq!(st["unstaged_files"].as_array().unwrap().len(), 2);
        assert_eq!(st["staged_files"][0]["path"], "app.txt");

        let d_staged = diff_scoped(&p, "app.txt", "staged", None).unwrap();
        assert!(d_staged.contains("+line1-staged"));
        assert!(!d_staged.contains("+line5-unstaged"));

        let d_unstaged = diff_scoped(&p, "app.txt", "unstaged", None).unwrap();
        assert!(d_unstaged.contains("+line5-unstaged"));
        assert!(!d_unstaged.contains("+line1-staged"));

        // Discard only unstaged keeps staged intact!
        let st2 = revert_file_scoped(&p, "app.txt", "unstaged").unwrap();
        assert_eq!(st2["staged_files"].as_array().unwrap().len(), 1);
        assert_eq!(st2["unstaged_files"].as_array().unwrap().len(), 1); // only brand_new.txt left

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_hunk_stage_unstage_and_discard() {
        let Some(dir) = mk_temp_repo() else { return };
        let p = dir.to_string_lossy().to_string();

        std::fs::write(dir.join("app.txt"), "line1-edited\nline2\nline3\nline4\nline5\n").unwrap();
        let patch = diff_scoped(&p, "app.txt", "unstaged", None).unwrap();
        assert!(patch.contains("@@"));

        // Stage the hunk
        let st1 = apply_hunk(&p, &patch, "stage").unwrap();
        assert_eq!(st1["staged_files"].as_array().unwrap().len(), 1);
        assert_eq!(st1["unstaged_files"].as_array().unwrap().len(), 0);

        // Unstage the hunk
        let st2 = apply_hunk(&p, &patch, "unstage").unwrap();
        assert_eq!(st2["staged_files"].as_array().unwrap().len(), 0);
        assert_eq!(st2["unstaged_files"].as_array().unwrap().len(), 1);

        // Discard the hunk
        let st3 = apply_hunk(&p, &patch, "discard").unwrap();
        assert_eq!(st3["unstaged_files"].as_array().unwrap().len(), 0);
        assert_eq!(std::fs::read_to_string(dir.join("app.txt")).unwrap(), "line1\nline2\nline3\nline4\nline5\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_amend_undo_and_log_inspector() {
        let Some(dir) = mk_temp_repo() else { return };
        let p = dir.to_string_lossy().to_string();

        std::fs::write(dir.join("feat.txt"), "v1\n").unwrap();
        let c1 = commit_opts(&p, "feat: add feature", true, false).unwrap();
        assert_eq!(c1["ok"], true);
        let sha1 = c1["hash"].as_str().unwrap().to_string();

        // Amend commit message
        let c2 = commit_opts(&p, "feat: add feature (amended)", false, true).unwrap();
        assert_eq!(c2["ok"], true);
        let sha2 = c2["hash"].as_str().unwrap().to_string();
        assert_ne!(sha1, sha2);

        // Inspect commit detail + log + blame
        let lg = log(&p, 10, false, "", "").unwrap();
        let commits = lg["commits"].as_array().unwrap();
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0]["subject"], "feat: add feature (amended)");

        let det = commit_detail(&p, &sha2).unwrap();
        assert_eq!(det["files"][0]["path"], "feat.txt");

        let bl = blame(&p, "feat.txt").unwrap();
        assert_eq!(bl["lines"].as_array().unwrap().len(), 1);
        assert_eq!(bl["lines"][0]["text"], "v1");

        // Undo last commit keeps changes staged and returns message
        let undone = undo_last_commit(&p).unwrap();
        assert_eq!(undone["message"], "feat: add feature (amended)");
        assert_eq!(undone["status"]["staged_files"].as_array().unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn branches_merge_conflict_resolve_and_checkpoints() {
        let Some(dir) = mk_temp_repo() else { return };
        let p = dir.to_string_lossy().to_string();

        // Guardrail blocks agent-prefixed branch
        assert!(branch_create(&p, "claude/bad", "", true, true).is_err());

        // Create feature branch & edit app.txt
        branch_create(&p, "feature/a", "", true, true).unwrap();
        std::fs::write(dir.join("app.txt"), "from-feature\nline2\nline3\nline4\nline5\n").unwrap();
        commit_opts(&p, "feat: feature change", true, false).unwrap();

        // Switch back to main and make conflicting edit
        let brs = branches_list(&p).unwrap();
        let main_name = brs["local"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["name"].as_str().unwrap())
            .find(|&n| n != "feature/a")
            .unwrap()
            .to_string();
        branch_checkout(&p, &main_name).unwrap();
        std::fs::write(dir.join("app.txt"), "from-main\nline2\nline3\nline4\nline5\n").unwrap();
        commit_opts(&p, "fix: main change", true, false).unwrap();

        // Merge creates conflict
        let mr = merge_branch(&p, "feature/a").unwrap();
        assert_eq!(mr["conflicted"], true);
        assert_eq!(mr["status"]["in_merge"], true);
        assert_eq!(mr["status"]["conflicts"].as_array().unwrap().len(), 1);

        let ctx = conflict_context(&p, "app.txt").unwrap();
        assert_eq!(ctx["conflict_count"], 1);

        // Resolve with theirs & commit
        let resolved = conflict_resolve(&p, "app.txt", "theirs").unwrap();
        assert_eq!(resolved["conflicts"].as_array().unwrap().len(), 0);
        commit_opts(&p, "merge: accept feature/a", false, false).unwrap();

        // Delete merged branch
        branch_delete(&p, "feature/a", false).unwrap();

        // Non-destructive AI Checkpoint preserves working tree edits!
        std::fs::write(dir.join("app.txt"), "wip-before-ai\nline2\nline3\nline4\nline5\n").unwrap();
        let cp = stash_save(&p, "before refactor", false, true).unwrap();
        assert_eq!(cp["checkpoint"], true);
        assert_eq!(
            std::fs::read_to_string(dir.join("app.txt")).unwrap(),
            "wip-before-ai\nline2\nline3\nline4\nline5\n"
        );
        let st_list = stashes_list(&p).unwrap();
        assert_eq!(st_list["stashes"][0]["is_checkpoint"], true);
        assert_eq!(st_list["stashes"][0]["label"], "before refactor");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
