use std::path::{Path, PathBuf};
use std::process::Command;

/// Find a CLI on PATH. On Windows tries .exe, .cmd, .bat (npm shims are
/// .cmd; Claude ships an .exe in ~/.local/bin).
pub fn find_cli(path_dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    let candidates: &[String] = &if cfg!(windows) {
        vec![
            format!("{name}.exe"),
            format!("{name}.cmd"),
            format!("{name}.bat"),
        ]
    } else {
        vec![name.to_string()]
    };
    for dir in path_dirs {
        for candidate in candidates {
            let p = dir.join(candidate);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Run `<cli> --version`-style probes. .cmd/.bat shims can't be spawned by
/// CreateProcess directly, so they go through `cmd /c`.
pub fn cli_version(cli: &Path, arg: &str) -> Option<String> {
    let ext = cli
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    let mut command = if matches!(ext.as_str(), "cmd" | "bat") {
        let mut c = Command::new("cmd");
        c.arg("/c").arg(cli).arg(arg);
        c
    } else {
        let mut c = Command::new(cli);
        c.arg(arg);
        c
    };

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

/// Fast non-cryptographic content fingerprint (hex). Used only to detect
/// whether a migrated artifact changed since we wrote it (an agent continuing
/// the session), which gates undo — not for any security purpose.
pub fn quick_hash(bytes: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Write-then-rename in the destination directory: readers never observe a
/// partial file, and Windows' rename-refuses-to-overwrite doubles as the id
/// collision guard (target names are always freshly generated).
pub fn atomic_write(final_path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let dir = final_path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no parent")
    })?;
    let file_name = final_path
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no name"))?
        .to_string_lossy()
        .to_string();
    let tmp = dir.join(format!(".{file_name}.portal-tmp"));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
    }
    // Windows rename does not replace an existing destination. Move the old
    // file aside first and restore it if promoting the temp file fails.
    let backup = dir.join(format!(".{file_name}.portal-backup"));
    let had_existing = final_path.exists();
    if had_existing {
        let _ = std::fs::remove_file(&backup);
        std::fs::rename(final_path, &backup)?;
    }
    match std::fs::rename(&tmp, final_path) {
        Ok(()) => {
            if had_existing {
                let _ = std::fs::remove_file(&backup);
            }
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            if had_existing {
                let _ = std::fs::rename(&backup, final_path);
            }
            Err(e)
        }
    }
}

/// Canonical form used to align the same project across agents that record
/// cwd differently (`P:\x`, `P:/x`, `p:\x` are all the same workspace).
pub fn normalize_cwd(cwd: &str) -> String {
    let mut s = cwd.trim().replace('\\', "/");
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let lower = bytes[0].to_ascii_lowercase() as char;
        s.replace_range(0..1, &lower.to_string());
    }
    while s.ends_with('/') && s.len() > 1 {
        s.pop();
    }
    s
}

/// Convert a `file:///` URI to a native Windows path. Handles both a literal
/// drive colon (`file:///p:/ecce/x`) and a percent-encoded one
/// (`file:///p%3A/afterpic`), and uppercases the drive letter (`P:\afterpic`).
/// Returns None if it isn't a `file:///` URI. Antigravity and Copilot both
/// record workspaces as such URIs.
pub fn file_uri_to_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file:///")?;
    let mut s = percent_decode(rest).replace('/', "\\");
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let upper = bytes[0].to_ascii_uppercase() as char;
        s.replace_range(0..1, &upper.to_string());
    }
    Some(s)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(b as char);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

/// Parent repository of a workspace that lives in a known agent worktree,
/// when that parent can be recovered without guessing.
///
/// Two layouts are reliable:
/// - Claude Code checks out worktrees at `<repo>/.claude/worktrees/<name>`,
///   so the parent is the path prefix before that marker.
/// - Codex and Antigravity keep worktrees under `~/.codex/worktrees` and
///   `~/.gemini/antigravity/worktrees`. The directory name is not the parent
///   repo. The parent is taken only from a git worktree `.git` file whose
///   `gitdir:` points at `<repo>/.git/worktrees/<name>`.
///
/// Returns None for an ordinary checkout, and for a worktree whose parent
/// cannot be read. Callers then keep the workspace as its own project.
pub fn worktree_parent(cwd: &str) -> Option<String> {
    let normalized = normalize_cwd(cwd);
    if let Some(parent) = path_marker_parent(&normalized, "/.claude/worktrees/") {
        return Some(parent);
    }
    if path_contains_marker(&normalized, "/.codex/worktrees/")
        || path_contains_marker(&normalized, "/.gemini/antigravity/worktrees/")
    {
        return gitdir_worktree_parent(cwd);
    }
    None
}

/// Workspace used to group a session with its repository. A known worktree
/// joins its parent; every other path is unchanged.
pub fn project_workspace(cwd: &str) -> String {
    worktree_parent(cwd).unwrap_or_else(|| cwd.to_string())
}

fn path_contains_marker(normalized: &str, marker: &str) -> bool {
    marker_index(normalized, marker).is_some()
}

fn path_marker_parent(normalized: &str, marker: &str) -> Option<String> {
    let index = marker_index(normalized, marker)?;
    let parent = &normalized[..index];
    let rest = &normalized[index + marker.len()..];
    if parent.is_empty() || rest.is_empty() {
        return None;
    }
    Some(parent.to_string())
}

fn marker_index(haystack: &str, marker: &str) -> Option<usize> {
    haystack
        .to_ascii_lowercase()
        .find(&marker.to_ascii_lowercase())
}

fn gitdir_worktree_parent(cwd: &str) -> Option<String> {
    let candidates = [cwd.to_string(), cwd.replace('\\', "/")];
    for candidate in candidates {
        let path = Path::new(&candidate);
        let Ok(raw) = std::fs::read_to_string(path.join(".git")) else {
            continue;
        };
        let Some(line) = raw.lines().next() else {
            continue;
        };
        let Some(gitdir) = line.trim().strip_prefix("gitdir:") else {
            continue;
        };
        let gitdir = gitdir.trim();
        if gitdir.is_empty() {
            continue;
        }
        let gitdir_path = Path::new(gitdir);
        let resolved = if gitdir_path.is_absolute() {
            gitdir_path.to_path_buf()
        } else {
            path.join(gitdir_path)
        };
        let normalized = normalize_cwd(&resolved.to_string_lossy());
        if let Some(parent) = path_marker_parent(&normalized, "/.git/worktrees/") {
            return Some(parent);
        }
    }
    None
}

/// Human label for a workspace: its final path segment.
pub fn label_from_cwd(cwd: &str) -> String {
    let normalized = normalize_cwd(cwd);
    normalized
        .rsplit('/')
        .find(|seg| !seg.is_empty())
        .unwrap_or(&normalized)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_separators_and_drive_case() {
        assert_eq!(
            normalize_cwd(r"P:\rioblocks\bentokit"),
            "p:/rioblocks/bentokit"
        );
        assert_eq!(
            normalize_cwd("P:/rioblocks/bentokit"),
            "p:/rioblocks/bentokit"
        );
        assert_eq!(
            normalize_cwd(r"p:\rioblocks\bentokit\"),
            "p:/rioblocks/bentokit"
        );
        assert_eq!(normalize_cwd("/home/igorls/dev/x"), "/home/igorls/dev/x");
    }

    #[test]
    fn labels_are_final_segment() {
        assert_eq!(label_from_cwd(r"P:\agent-portal"), "agent-portal");
        assert_eq!(label_from_cwd("/home/igorls/dev/meshguard"), "meshguard");
    }

    #[test]
    fn file_uris_map_to_windows_paths() {
        // percent-encoded colon (Copilot's workspace.json)
        assert_eq!(
            file_uri_to_path("file:///p%3A/afterpic").as_deref(),
            Some(r"P:\afterpic")
        );
        // literal colon (Antigravity's summary uris)
        assert_eq!(
            file_uri_to_path("file:///p:/ecce/gespatri").as_deref(),
            Some(r"P:\ecce\gespatri")
        );
        assert_eq!(file_uri_to_path("p:/afterpic"), None);
    }

    #[test]
    fn claude_worktree_groups_with_its_repository() {
        assert_eq!(
            worktree_parent(r"P:\repo\.claude\worktrees\feat"),
            Some("p:/repo".into())
        );
        assert_eq!(
            worktree_parent("/home/igorls/dev/meshguard/.claude/worktrees/swarm"),
            Some("/home/igorls/dev/meshguard".into())
        );
        assert_eq!(worktree_parent(r"P:\repo"), None);
        assert_eq!(worktree_parent("/.claude/worktrees/feat"), None);
    }

    #[test]
    fn external_worktree_parent_comes_from_gitdir() {
        let root = std::env::temp_dir().join(format!("portal-wt-{}", std::process::id()));
        let repo = root.join("draftline");
        let worktree = root
            .join(".gemini")
            .join("antigravity")
            .join("worktrees")
            .join("draftline")
            .join("sync_studio_rendering");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!(
                "gitdir: {}/.git/worktrees/sync_studio_rendering\n",
                repo.display()
            ),
        )
        .unwrap();

        let parent = worktree_parent(&worktree.display().to_string());
        assert_eq!(
            parent.as_deref(),
            Some(normalize_cwd(&repo.display().to_string()).as_str())
        );

        let bare = root
            .join(".gemini")
            .join("antigravity")
            .join("worktrees")
            .join("draftline")
            .join("no-git");
        std::fs::create_dir_all(&bare).unwrap();
        assert_eq!(worktree_parent(&bare.display().to_string()), None);
        std::fs::remove_dir_all(root).ok();
    }
}
