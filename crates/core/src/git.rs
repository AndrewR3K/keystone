//! Git integration for the workspace: status, diffs, stage/unstage/revert, commit, PR creation,
//! and isolated git worktrees for parallel agent threads.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::util::{basename, command, find_tool, run_capture, truncate, which};

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let exe = which("git")?;
    run_capture(&exe, args, Some(cwd), Duration::from_secs(15))
}

fn git_run(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let exe = which("git").ok_or("git is not installed on this machine")?;
    let mut cmd = command(&exe);
    cmd.args(args).current_dir(cwd);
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

fn safe_rel(file: &str) -> Result<&str, String> {
    let f = file.trim();
    if f.is_empty() || f.contains("..") || Path::new(f).is_absolute() {
        return Err("Invalid file path".into());
    }
    Ok(f)
}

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
    let mut ahead = 0;
    let mut behind = 0;
    let mut files = vec![];
    for line in raw.lines() {
        if let Some(b) = line.strip_prefix("## ") {
            let head = b.split("...").next().unwrap_or(b);
            branch = head.trim_start_matches("No commits yet on ").to_string();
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
        let mut path = line[3..].trim().trim_matches('"').to_string();
        if let Some((_, to)) = path.split_once(" -> ") {
            path = to.to_string();
        }
        let state = match (x, y) {
            ("?", "?") => "untracked",
            ("A", _) => "added",
            ("D", _) | (_, "D") => "deleted",
            ("R", _) => "renamed",
            _ => "modified",
        };
        files.push(json!({ "path": path, "state": state, "staged": x != " " && x != "?", "added": 0, "deleted": 0 }));
    }
    // Line counts for tracked changes.
    let numstat = git(root, &["diff", "HEAD", "--numstat"]).unwrap_or_default();
    for line in numstat.lines() {
        let mut it = line.split('\t');
        let (a, d, p) = (it.next().unwrap_or("0"), it.next().unwrap_or("0"), it.next().unwrap_or(""));
        for f in files.iter_mut() {
            if f["path"] == p {
                f["added"] = json!(a.parse::<i64>().unwrap_or(0));
                f["deleted"] = json!(d.parse::<i64>().unwrap_or(0));
            }
        }
    }
    json!({ "is_repo": true, "branch": branch, "ahead": ahead, "behind": behind, "files": files })
}

pub fn diff(project_path: &str, file: &str) -> Result<String, String> {
    let root = Path::new(project_path);
    let file = safe_rel(file)?;
    let tracked = git(root, &["ls-files", "--error-unmatch", "--", file]).map(|s| !s.contains("error:") && !s.is_empty()).unwrap_or(false);
    let text = if tracked {
        git(root, &["diff", "HEAD", "--no-color", "--", file]).unwrap_or_default()
    } else {
        let body = std::fs::read_to_string(root.join(file)).unwrap_or_else(|_| "(binary or unreadable file)".into());
        let mut out = format!("new file: {}\n@@ -0,0 +1,{} @@\n", file, body.lines().count().min(400));
        for l in body.lines().take(400) {
            out.push('+');
            out.push_str(l);
            out.push('\n');
        }
        out
    };
    Ok(truncate(&text, 200_000))
}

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
    if files.is_empty() {
        git_run(root, &["reset", "HEAD"])?;
    } else {
        let mut args = vec!["reset", "HEAD", "--"];
        for f in files {
            args.push(safe_rel(f)?);
        }
        git_run(root, &args)?;
    }
    Ok(status(project_path))
}

pub fn revert_file(project_path: &str, file: &str) -> Result<Value, String> {
    let root = Path::new(project_path);
    let rel = safe_rel(file)?;
    let tracked = git(root, &["ls-files", "--error-unmatch", "--", rel]).map(|s| !s.contains("error:") && !s.is_empty()).unwrap_or(false);
    if tracked {
        let _ = git_run(root, &["reset", "HEAD", "--", rel]);
        git_run(root, &["checkout", "HEAD", "--", rel])?;
    } else {
        let canon_root = root.canonicalize().map_err(|_| "Project folder missing".to_string())?;
        let target = canon_root.join(rel);
        let canon_target = target.canonicalize().map_err(|_| "File not found".to_string())?;
        if !canon_target.starts_with(&canon_root) {
            return Err("Path is outside the repository".into());
        }
        if canon_target.is_file() {
            std::fs::remove_file(&canon_target).map_err(|e| e.to_string())?;
        }
    }
    Ok(status(project_path))
}

pub fn commit(project_path: &str, message: &str, stage_all: bool) -> Result<Value, String> {
    let root = Path::new(project_path);
    let msg = message.trim();
    if msg.is_empty() {
        return Err("Write a commit message first.".into());
    }
    if stage_all {
        git_run(root, &["add", "-A"])?;
    }
    let out = git_run(root, &["commit", "-m", msg])?;
    let hash = git(root, &["rev-parse", "--short", "HEAD"]).unwrap_or_default().trim().to_string();
    Ok(json!({ "ok": true, "hash": hash, "output": out, "status": status(project_path) }))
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
    // Push current branch to origin with upstream tracking first.
    let _ = git_run(root, &["push", "-u", "origin", "HEAD"])?;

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
    let url = stdout.lines().rev().find(|l| l.starts_with("http")).unwrap_or(&stdout).to_string();
    Ok(json!({ "ok": true, "url": url, "output": stdout }))
}

// ---------------------------------------------------------------------------------------------
// Git Worktrees (parallel isolated threads)
// ---------------------------------------------------------------------------------------------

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
    let b = branch.trim();
    if b.is_empty() || b.contains("..") || b.contains(' ') || b.starts_with('/') || b.ends_with('/') {
        return Err("Provide a valid branch name such as feature/my-change or bugfix/login.".into());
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
    // If branch already exists locally, attach it; otherwise create `-b <branch> [base]`.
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
    if p.is_empty() {
        return Err("Missing worktree path".into());
    }
    if force {
        git_run(root, &["worktree", "remove", "--force", p])?;
    } else {
        git_run(root, &["worktree", "remove", p])?;
    }
    worktrees_list(project_path)
}

// ---- fast freshness & drift helpers (used by Memory v2, Stale Context & Dreaming) ----

fn git_fast(cwd: &Path, args: &[&str]) -> Option<String> {
    let exe = which("git")?;
    run_capture(&exe, args, Some(cwd), Duration::from_secs(4))
}

fn valid_sha(sha: &str) -> bool {
    let s = sha.trim();
    s.len() >= 6 && s.len() <= 40 && s.chars().all(|c| c.is_ascii_hexdigit())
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
