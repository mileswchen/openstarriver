//! WI-270: deterministic content fingerprint for local (non-git) plugin sources.
//!
//! A local path install has no git SHA, so the host records a content fingerprint
//! as the source's identity: a sha256 aggregate over sorted (relative path, file
//! sha256) pairs. `.git`, `node_modules`, `.venv` and symlinks are excluded. The
//! aggregate is independent of directory walk / file creation order.

use sha2::{Digest, Sha256};
use std::path::Path;

/// Directory names excluded from the fingerprint (build/VCS noise, not plugin content).
const EXCLUDED_DIRS: &[&str] = &[".git", "node_modules", ".venv"];

/// Deterministic sha256 hex fingerprint of a directory's content. See module docs.
pub fn content_fingerprint(dir: &Path) -> anyhow::Result<String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    collect(dir, dir, &mut entries)?;
    // Sort by relative path so walk order never affects the aggregate.
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut agg = Sha256::new();
    for (rel, hash) in &entries {
        agg.update(rel.as_bytes());
        agg.update([0u8]);
        agg.update(hash.as_bytes());
        agg.update([b'\n']);
    }
    Ok(hex(&agg.finalize()))
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if EXCLUDED_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            collect(root, &path, out)?;
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = std::fs::read(&path)?;
            let mut h = Sha256::new();
            h.update(&bytes);
            out.push((rel, hex(&h.finalize())));
        }
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, rel: &str, body: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn fingerprint_is_stable_across_runs_and_creation_order() {
        let a = tempfile::tempdir().unwrap();
        write(a.path(), "SKILL.md", "v1");
        write(a.path(), "ui/index.html", "<html>");
        let fp1 = content_fingerprint(a.path()).unwrap();
        let fp2 = content_fingerprint(a.path()).unwrap();
        assert_eq!(fp1, fp2, "repeated runs agree");
        // Same content, different creation order → same fingerprint.
        let b = tempfile::tempdir().unwrap();
        write(b.path(), "ui/index.html", "<html>");
        write(b.path(), "SKILL.md", "v1");
        assert_eq!(fp1, content_fingerprint(b.path()).unwrap(), "creation order irrelevant");
        assert_eq!(fp1.len(), 64, "sha256 hex");
    }

    #[test]
    fn excluded_dirs_and_symlinks_do_not_affect_fingerprint() {
        let a = tempfile::tempdir().unwrap();
        write(a.path(), "SKILL.md", "v1");
        let base = content_fingerprint(a.path()).unwrap();
        write(a.path(), "node_modules/dep/index.js", "noise");
        write(a.path(), ".venv/lib/x.py", "noise");
        write(a.path(), ".git/HEAD", "ref: refs/heads/main");
        assert_eq!(base, content_fingerprint(a.path()).unwrap(), "excluded dirs ignored");
    }

    #[test]
    fn fingerprint_changes_when_content_changes() {
        let a = tempfile::tempdir().unwrap();
        write(a.path(), "SKILL.md", "v1");
        let before = content_fingerprint(a.path()).unwrap();
        write(a.path(), "SKILL.md", "v2");
        assert_ne!(before, content_fingerprint(a.path()).unwrap(), "content edit changes fingerprint");
        // Adding a file also changes it.
        write(a.path(), "extra.md", "x");
        assert_ne!(before, content_fingerprint(a.path()).unwrap());
    }

    #[test]
    fn empty_dir_has_a_stable_fingerprint() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        assert_eq!(content_fingerprint(a.path()).unwrap(), content_fingerprint(b.path()).unwrap());
    }
}
