//! Output-compressing filter for noisy commands (tests, builds, docker, az, package managers).
//! Keeps failures, warnings and the closing summary; hides passing noise and progress chatter.
//! Used by `keystone run -- <command>` so the model ingests tens of lines instead of thousands.

use regex::Regex;
use std::sync::OnceLock;

use crate::util::est_tokens;

pub struct Filtered {
    pub text: String,
    pub in_lines: usize,
    pub out_lines: usize,
    pub in_tokens: i64,
    pub out_tokens: i64,
}

fn re_ansi() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07|\x1b[@-_]").unwrap())
}

fn re_important() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"(?i)(\berror\b|\berr!|\bfail(ed|ure|ures|ing)?\b|\bexception\b|traceback|\bpanic(ked)?\b|\bfatal\b|\bwarn(ing)?\b|denied|not found|cannot |can't |unable to|undefined|unresolved|\bTS\d{4}\b|\bE\d{3,4}\b|assert|expected|✗|✖|×|segmentation fault|exit code [1-9]|timed? ?out)",
        )
        .unwrap()
    })
}

fn re_noise() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        let parts = [
            // passing tests
            r"^\s*(✓|√|✔|PASS\b|PASSED\b|ok\b|\.+\s*$)",
            // pytest progress dots, pytest -v, cargo test
            r"^\s*[.sxX]+\s*(\[\s*\d+%\])?\s*$",
            r"\bPASSED\b\s*(\[\s*\d+%\])?\s*$",
            r"^\s*test\s.+\.\.\.\s*ok\s*$",
            // build / package manager progress
            r"^\s*(Compiling|Downloading|Downloaded|Fetching|Fetched|Checking|Building|Collecting|Installing|Resolving|Unpacking|Preparing|Extracting|Pulling|Waiting|Verifying|Requirement already|Using cached|Fresh|Locking|Adding|Progress:|Packages:|Lockfile)\b",
            // docker
            r"^\s*(Step\s\d+/\d+|--->|\x23\d+\s|=>\s|\[\+\]|Sending build context|sha256:|[0-9a-f]{12}:\s)",
            // spinners and progress bars
            r"^\s*(ℹ|◐|◓|◑|◒|⠋|⠙|⠹|⠸|⠼|⠴|⠦|⠧|⠇|⠏)",
            r"^\s*\d+%\s*[|█▏▎▍▌▋▊▉\x23=\->\s]+",
            r"[█▓▒░]{4,}",
            r"[=\x23]{12,}>?\s*\]",
            // package manager chatter, bundlers
            r"^\s*(npm\s+(notice|http|timing)|yarn\s+install)",
            r"^\s*(transforming|rendering chunks|computing gzip|modules transformed)",
        ];
        Regex::new(&parts.join("|")).unwrap()
    })
}

/// Normalise terminal output: strip ANSI, resolve carriage-return overwrites.
pub fn clean(raw: &str) -> Vec<String> {
    let stripped = re_ansi().replace_all(raw, "");
    stripped
        .split('\n')
        .map(|l| {
            let l = l.trim_end_matches('\r');
            l.rsplit('\r').next().unwrap_or(l).trim_end().to_string()
        })
        .collect()
}

pub fn compress(raw: &str, max_lines: usize) -> Filtered {
    let lines = clean(raw);
    let in_lines = lines.len();
    let in_tokens = est_tokens(raw.len());
    if in_lines <= 40 {
        let text = lines.join("\n").trim().to_string();
        return Filtered { out_tokens: est_tokens(text.len()), out_lines: in_lines, text, in_lines, in_tokens };
    }

    const HEAD: usize = 4;
    const TAIL: usize = 14;
    let n = lines.len();
    let mut keep = vec![false; n];
    for i in 0..n {
        let l = &lines[i];
        if i < HEAD || i + TAIL >= n {
            keep[i] = !l.trim().is_empty();
            continue;
        }
        if l.trim().is_empty() {
            continue;
        }
        if re_important().is_match(l) && !re_noise().is_match(l) {
            // Keep the line with a little context: one before, three after (stack frames, code frames).
            for j in i.saturating_sub(1)..(i + 4).min(n) {
                if !lines[j].trim().is_empty() {
                    keep[j] = true;
                }
            }
        }
    }
    // Indented continuation of a kept block (tracebacks, compiler code frames).
    for i in 1..n {
        if keep[i - 1] && !keep[i] && (lines[i].starts_with("  ") || lines[i].starts_with('\t')) && !re_noise().is_match(&lines[i]) && !lines[i].trim().is_empty() {
            keep[i] = true;
        }
    }

    let mut out: Vec<String> = vec![];
    let mut hidden = 0usize;
    let mut last: Option<String> = None;
    let mut repeat = 0usize;
    let flush_repeat = |out: &mut Vec<String>, repeat: &mut usize| {
        if *repeat > 0 {
            if let Some(prev) = out.last_mut() {
                prev.push_str(&format!("  (×{})", *repeat + 1));
            }
            *repeat = 0;
        }
    };
    for i in 0..n {
        if !keep[i] {
            hidden += 1;
            continue;
        }
        if hidden > 0 {
            flush_repeat(&mut out, &mut repeat);
            out.push(format!("… [{} lines hidden]", hidden));
            hidden = 0;
            last = None;
        }
        if last.as_deref() == Some(lines[i].as_str()) {
            repeat += 1;
            continue;
        }
        flush_repeat(&mut out, &mut repeat);
        out.push(lines[i].clone());
        last = Some(lines[i].clone());
    }
    flush_repeat(&mut out, &mut repeat);
    if hidden > 0 {
        out.push(format!("… [{} lines hidden]", hidden));
    }

    if out.len() > max_lines {
        let head = max_lines / 2;
        let tail = max_lines - head;
        let cut = out.len() - head - tail;
        let mut trimmed: Vec<String> = out[..head].to_vec();
        trimmed.push(format!("… [{} more matching lines hidden]", cut));
        trimmed.extend_from_slice(&out[out.len() - tail..]);
        out = trimmed;
    }
    let text = out.join("\n");
    Filtered { out_tokens: est_tokens(text.len()), out_lines: out.len(), text, in_lines, in_tokens }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_failures_drops_passing_noise() {
        let mut s = String::from("============ test session starts ============\ncollected 400 items\n\n");
        for i in 0..400 {
            s.push_str(&format!("tests/test_mod_{}.py::test_case PASSED [ {}%]\n", i, i / 4));
            if i == 200 {
                s.push_str("tests/test_orders.py::test_total FAILED [ 50%]\n");
            }
        }
        s.push_str("=================== FAILURES ===================\n___ test_total ___\n    def test_total():\n>       assert total == 42\nE       assert 41 == 42\n\ntests/test_orders.py:12: AssertionError\n");
        s.push_str("=========== 1 failed, 400 passed in 3.21s ===========\n");
        let f = compress(&s, 120);
        assert!(f.text.contains("test_total FAILED"));
        assert!(f.text.contains("assert 41 == 42"));
        assert!(f.text.contains("1 failed, 400 passed"));
        assert!(f.out_lines < 40, "got {} lines:\n{}", f.out_lines, f.text);
        assert!(f.out_tokens * 5 < f.in_tokens);
    }

    #[test]
    fn short_output_passes_through() {
        let f = compress("hello\nworld\n", 120);
        assert_eq!(f.text, "hello\nworld");
    }

    #[test]
    fn strips_ansi_and_progress() {
        let l = clean("\x1b[32mok\x1b[0m\rprogress 10%\rprogress 100%\n");
        assert_eq!(l[0], "progress 100%");
    }
}
