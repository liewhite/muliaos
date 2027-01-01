//! 读一段文件、按前提写一批文件。都是阻塞的。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail, ensure};
use muliao_protocol::{Bytes, Expect, MAX_CONTENT, Outcome, ReadFile, WriteFiles};
use sha2::{Digest, Sha256};

use crate::disk::{self, ReplaceError};

/// 绝对路径、`~` 开头的，或相对 `cwd` 的。
pub fn resolve(cwd: &Path, home: &Path, path: &str) -> PathBuf {
    match path.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) if rest.starts_with(std::path::is_separator) => home.join(&rest[1..]),
        Some(_) | None => cwd.join(path),
    }
}

pub fn read(cwd: &Path, home: &Path, op: &ReadFile) -> Result<Outcome> {
    let path = resolve(cwd, home, &op.path);
    let context = || path.display().to_string();
    // 先看种类：打开命名管道会一直等
    let meta = fs::metadata(&path).with_context(context)?;
    ensure!(meta.is_file(), "{} is not a regular file", path.display());
    let mut file = File::open(&path).with_context(context)?;
    file.seek(SeekFrom::Start(op.offset))?;
    let mut content = Vec::new();
    file.take(op.limit.min(MAX_CONTENT) as u64).read_to_end(&mut content).with_context(context)?;
    Ok(Outcome::File { content: Bytes(content), size: meta.len() })
}

/// 同时来的两批各自「核对再写」不能交错，否则前提白核对。
static WRITING: Mutex<()> = Mutex::new(());

pub fn write(cwd: &Path, home: &Path, op: &WriteFiles) -> Result<Outcome> {
    let _turn = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let mut seen = HashSet::new();
    let mut ready = Vec::new();
    for f in &op.files {
        let named = resolve(cwd, home, &f.path);
        // 符号链接要写到它指的文件，不是换掉链接
        let path = match fs::canonicalize(&named) {
            Ok(p) => p,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                ensure!(fs::symlink_metadata(&named).is_err(), "{} is a broken symbolic link", f.path);
                named
            }
            Err(e) => return Err(e).with_context(|| f.path.clone()),
        };
        ensure!(seen.insert(path.clone()), "{} is listed twice", f.path);
        check(&path, &f.path, &f.expect)?;
        ready.push((path, f));
    }
    for (n, (path, f)) in ready.iter().enumerate() {
        if let Err(e) = put(path, &f.content.0) {
            let written = match e.downcast_ref() {
                Some(ReplaceError::Unconfirmed(_)) => n + 1,
                Some(ReplaceError::Untouched(_)) | None => n,
            };
            let changed: Vec<_> = op.files[..written].iter().map(|f| f.path.as_str()).collect();
            let changed = if changed.is_empty() { "nothing".into() } else { changed.join(", ") };
            bail!("{}: {e:#} (changed: {changed})", f.path);
        }
    }
    Ok(Outcome::Written)
}

fn check(path: &Path, name: &str, expect: &Expect) -> Result<()> {
    let current = match fs::metadata(path) {
        Ok(m) if m.is_file() => Some(()),
        Ok(_) => bail!("{name} is not a regular file"),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| name.to_string()),
    };
    match (expect, current) {
        (Expect::Anything, _) | (Expect::Absent, None) => Ok(()),
        (Expect::Absent, Some(())) => bail!("{name} already exists"),
        (Expect::Content(_), None) => bail!("{name} no longer exists"),
        (Expect::Content(sha), Some(())) => {
            let content = fs::read(path).with_context(|| name.to_string())?;
            ensure!(format!("{:x}", Sha256::digest(&content)) == *sha, "{name} changed since it was read");
            Ok(())
        }
    }
}

fn put(path: &Path, content: &[u8]) -> Result<()> {
    fs::create_dir_all(path.parent().context("no parent directory")?)?;
    let permissions = match fs::metadata(path) {
        Ok(m) => Some(m.permissions()),
        Err(e) if e.kind() == ErrorKind::NotFound => new_file_permissions(),
        Err(e) => return Err(e.into()),
    };
    Ok(disk::replace(path, content, permissions)?)
}

/// 临时文件默认只有自己能读；新建的普通文件用常见的 644。
#[cfg(unix)]
fn new_file_permissions() -> Option<fs::Permissions> {
    use std::os::unix::fs::PermissionsExt;
    Some(fs::Permissions::from_mode(0o644))
}

#[cfg(not(unix))]
fn new_file_permissions() -> Option<fs::Permissions> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use muliao_protocol::WriteFile;

    fn file(path: &str, content: &str, expect: Expect) -> WriteFile {
        WriteFile { path: path.into(), content: Bytes(content.into()), expect }
    }

    #[test]
    fn writes_all_or_nothing_when_an_expectation_fails() {
        let dir = tempfile::tempdir().unwrap();
        let w = |files| write(dir.path(), dir.path(), &WriteFiles { files });
        let text = |p: &str| fs::read_to_string(dir.path().join(p)).unwrap();
        w(vec![file("sub/a", "one", Expect::Absent), file("~/b", "two", Expect::Anything)]).unwrap();
        assert_eq!((text("sub/a"), text("b")), ("one".into(), "two".into()));

        let sha = format!("{:x}", Sha256::digest("one"));
        let stale = w(vec![file("sub/a", "new", Expect::Content(sha.clone())), file("b", "new", Expect::Absent)]);
        assert!(stale.unwrap_err().to_string().contains("already exists"));
        assert_eq!(text("sub/a"), "one");
        assert!(w(vec![file("b", "x", Expect::Anything), file("~/b", "y", Expect::Anything)]).is_err());

        w(vec![file("sub/a", "new", Expect::Content(sha.clone()))]).unwrap();
        assert!(w(vec![file("sub/a", "x", Expect::Content(sha))]).is_err(), "changed since it was read");
    }

    /// 换上之后才失败的，不能说成没改。
    #[cfg(unix)]
    #[test]
    fn says_what_changed_when_writing_fails_halfway() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mode = |name: &str, mode| {
            fs::create_dir_all(dir.path().join(name)).unwrap();
            fs::set_permissions(dir.path().join(name), fs::Permissions::from_mode(mode)).unwrap();
        };
        let fails = |paths: &[&str]| {
            let files = paths.iter().map(|p| file(p, "new", Expect::Anything)).collect();
            write(dir.path(), dir.path(), &WriteFiles { files }).unwrap_err().to_string()
        };
        mode("unlistable", 0o300);
        mode("closed", 0o500);
        let (unconfirmed, untouched) = (fails(&["a", "unlistable/f"]), fails(&["closed/f"]));
        assert!(unconfirmed.ends_with("(changed: a, unlistable/f)"), "{unconfirmed}");
        assert!(untouched.ends_with("(changed: nothing)"), "{untouched}");
        mode("unlistable", 0o700);
        mode("closed", 0o700);
        assert_eq!(fs::read_to_string(dir.path().join("unlistable/f")).unwrap(), "new");

        std::os::unix::fs::symlink("nowhere", dir.path().join("dangling")).unwrap();
        assert!(fails(&["dangling"]).contains("broken symbolic link"));
    }

    #[cfg(unix)]
    #[test]
    fn keeps_permissions_and_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("run.sh");
        fs::write(&real, "old").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&real, dir.path().join("link")).unwrap();
        write(dir.path(), dir.path(), &WriteFiles { files: vec![file("link", "new", Expect::Anything)] }).unwrap();
        assert_eq!(fs::read_to_string(&real).unwrap(), "new");
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o755);
        assert!(fs::symlink_metadata(dir.path().join("link")).unwrap().is_symlink());
    }

    #[test]
    fn reads_a_range() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("f"), "0123456789").unwrap();
        let r =
            |path: &str, offset, limit| read(dir.path(), dir.path(), &ReadFile { path: path.into(), offset, limit });
        assert_eq!(r("f", 3, 4).unwrap(), Outcome::File { content: Bytes("3456".into()), size: 10 });
        assert_eq!(r("f", 20, 4).unwrap(), Outcome::File { content: Bytes::default(), size: 10 });
        assert!(r(".", 0, 1).is_err() && r("missing", 0, 1).is_err());
    }
}
