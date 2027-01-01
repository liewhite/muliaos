//! 读一段文件、按前提写一批文件、列目录。都是阻塞的。

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail, ensure};
use muliao_protocol::{
    Bytes, DirEntry, Effect, EntryKind, Expect, Failure, FileChunk, ListDir, Listing, MAX_LISTED, ReadFile, Sha256,
    WriteFile, WriteFiles,
};

use crate::disk::{self, ReplaceError, Target};

/// 绝对路径、`~` 开头的，或相对 `cwd` 的。
pub fn resolve(cwd: &Path, home: &Path, path: &str) -> PathBuf {
    match path.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) if rest.starts_with(std::path::is_separator) => home.join(&rest[1..]),
        Some(_) | None => cwd.join(path),
    }
}

/// `cwd` 里的 `within` 里的 `path` 真正在哪里；走到底之后不在里面就是错误，没有这样东西是 None。
/// `within` 的每一级都要在上一级里面：`site/a` 不能是指到 `site` 外面的链接，即使还在 `cwd` 里。
fn confine(cwd: &Path, within: &str, path: &str) -> Result<Option<PathBuf>> {
    let mut base = fs::canonicalize(cwd).with_context(|| cwd.display().to_string())?;
    let levels = Path::new(within).components().map(|level| level.as_os_str());
    for part in levels.chain([OsStr::new(path)]) {
        let real = match fs::canonicalize(base.join(part)) {
            Ok(real) => real,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(None),
            Err(e) => return Err(e).with_context(|| part.display().to_string()),
        };
        ensure!(real.starts_with(&base), "{} leads outside the directory", part.display());
        base = real;
    }
    Ok(Some(base))
}

pub fn read(cwd: &Path, home: &Path, op: &ReadFile) -> Result<FileChunk> {
    let path = match &op.within {
        None => resolve(cwd, home, &op.path),
        Some(within) => confine(cwd, within, &op.path)?.with_context(|| format!("{} does not exist", op.path))?,
    };
    let context = || path.display().to_string();
    // 先看种类：打开命名管道会一直等
    let meta = fs::metadata(&path).with_context(context)?;
    ensure!(meta.is_file(), "{} is not a regular file", path.display());
    let mut file = File::open(&path).with_context(context)?;
    file.seek(SeekFrom::Start(op.offset))?;
    let mut content = Vec::new();
    file.take(op.limit.get() as u64).read_to_end(&mut content).with_context(context)?;
    Ok(FileChunk { content: Bytes(content), size: meta.len() })
}

pub fn list(cwd: &Path, op: &ListDir) -> Result<Option<Listing>> {
    let Some(dir) = confine(cwd, &op.within, &op.path)? else { return Ok(None) };
    let entry = |found: io::Result<fs::DirEntry>| -> io::Result<DirEntry> {
        let found = found?;
        // 跟着符号链接走；看不了的（断了的链接、没有权限）照样列出来
        let meta = fs::metadata(found.path()).ok();
        let kind = match &meta {
            Some(m) if m.is_dir() => EntryKind::Dir,
            Some(m) if m.is_file() => EntryKind::File { size: m.len() },
            Some(_) | None => EntryKind::Other,
        };
        let modified = meta.and_then(|m| m.modified().ok()?.duration_since(UNIX_EPOCH).ok());
        let name = found.file_name().to_string_lossy().into_owned();
        Ok(DirEntry { name, kind, modified: modified.map(|t| t.as_millis() as i64) })
    };
    let context = || dir.display().to_string();
    let found = fs::read_dir(&dir).with_context(context)?;
    let mut entries: Vec<_> = found.map(entry).collect::<io::Result<_>>().with_context(context)?;
    entries.sort_by(|a, b| (a.kind != EntryKind::Dir, &a.name).cmp(&(b.kind != EntryKind::Dir, &b.name)));
    let omitted = entries.len().saturating_sub(MAX_LISTED) as u64;
    entries.truncate(MAX_LISTED);
    Ok(Some(Listing { entries, omitted }))
}

/// 同时来的两批各自「核对再写」不能交错，否则前提白核对。
static WRITING: Mutex<()> = Mutex::new(());

pub fn write(cwd: &Path, home: &Path, op: &WriteFiles) -> Result<(), Failure> {
    let _turn = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let ready = prepare(cwd, home, op).map_err(|e| Failure { effect: Effect::Nothing, message: format!("{e:#}") })?;
    for (n, (file, place)) in ready.into_iter().enumerate() {
        put(place, &file.content.0).map_err(|e| {
            let written = match e {
                ReplaceError::Untouched(_) => n,
                ReplaceError::Unconfirmed(_) => n + 1,
            };
            let wrote: Vec<_> = op.files[..written].iter().map(|f| f.path.clone()).collect();
            let effect = if wrote.is_empty() { Effect::Nothing } else { Effect::Wrote(wrote) };
            Failure { effect, message: format!("{}: {e}", file.path) }
        })?;
    }
    Ok(())
}

/// 要写到哪，那里现在有什么。
struct Place {
    /// 真实路径：同一个文件只有一种写法
    path: PathBuf,
    current: Option<Permissions>,
}

/// 核对全部前提，什么都不改。
fn prepare<'a>(cwd: &Path, home: &Path, op: &'a WriteFiles) -> Result<Vec<(&'a WriteFile, Place)>> {
    let mut seen = HashSet::new();
    op.files
        .iter()
        .map(|f| {
            let path = real(&resolve(cwd, home, &f.path)).with_context(|| f.path.clone())?;
            ensure!(seen.insert(path.clone()), "{} is listed twice", f.path);
            let current = check(&path, &f.path, &f.expect)?;
            Ok((f, Place { path, current }))
        })
        .collect()
}

/// 把 `..` 和符号链接都走到底，还不存在的部分照原样接上。符号链接要写到它指的文件，不是换掉链接。
fn real(path: &Path) -> io::Result<PathBuf> {
    let mut real = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Prefix(_) | Component::RootDir => real.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                real.pop();
            }
            Component::Normal(name) => {
                let next = real.join(name);
                real = match fs::symlink_metadata(&next) {
                    Ok(_) => match fs::canonicalize(&next) {
                        Err(e) if e.kind() == ErrorKind::NotFound => {
                            let message = format!("{} is a broken symbolic link", next.display());
                            return Err(io::Error::new(e.kind(), message));
                        }
                        found => found?,
                    },
                    Err(e) if e.kind() == ErrorKind::NotFound => next,
                    Err(e) => return Err(e),
                };
            }
        }
    }
    Ok(real)
}

/// 前提符合就交出文件现在的权限，没有这个文件是 None。
fn check(path: &Path, name: &str, expect: &Expect) -> Result<Option<Permissions>> {
    let current = match fs::metadata(path) {
        Ok(m) if m.is_file() => Some(m.permissions()),
        Ok(_) => bail!("{name} is not a regular file"),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| name.to_string()),
    };
    match (expect, &current) {
        (Expect::Anything, _) | (Expect::Absent, None) => {}
        (Expect::Absent, Some(_)) => bail!("{name} already exists"),
        (Expect::Content(_), None) => bail!("{name} no longer exists"),
        (Expect::Content(expected), Some(_)) => {
            let content = fs::read(path).with_context(|| name.to_string())?;
            ensure!(Sha256::of(&content) == *expected, "{name} changed since it was read");
        }
    }
    Ok(current)
}

fn put(Place { path, current }: Place, content: &[u8]) -> Result<(), ReplaceError> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(ReplaceError::Untouched)?;
    }
    match current {
        Some(permissions) => disk::replace(&path, content, Target::Any, Some(permissions)),
        // 「什么都行」也不覆盖刚冒出来的：可能是这一批里只差大小写的另一个名字
        None => disk::replace(&path, content, Target::New, new_file_permissions()),
    }
}

/// 临时文件默认只有自己能读；新建的普通文件用常见的 644。
#[cfg(unix)]
fn new_file_permissions() -> Option<Permissions> {
    use std::os::unix::fs::PermissionsExt;
    Some(Permissions::from_mode(0o644))
}

#[cfg(not(unix))]
fn new_file_permissions() -> Option<Permissions> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use muliao_protocol::Limit;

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

        let sha = Sha256::of(b"one");
        let stale = w(vec![file("sub/a", "new", Expect::Content(sha)), file("b", "new", Expect::Absent)]);
        assert!(stale.unwrap_err().message.contains("already exists"));
        assert_eq!(text("sub/a"), "one");
        assert!(w(vec![file("b", "x", Expect::Anything), file("~/b", "y", Expect::Anything)]).is_err());

        w(vec![file("sub/a", "new", Expect::Content(sha))]).unwrap();
        assert!(w(vec![file("sub/a", "x", Expect::Content(sha))]).is_err(), "changed since it was read");
    }

    /// 同一个新文件换几种写法，也不能后写的盖掉先写的还说成功。
    #[test]
    fn one_new_file_under_two_names_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("sub", dir.path().join("link")).unwrap();
        let both = |a: &str, b: &str| {
            let files = vec![file(a, "first", Expect::Absent), file(b, "second", Expect::Absent)];
            write(dir.path(), dir.path(), &WriteFiles { files })
        };
        for (a, b) in [("new", "sub/../new"), ("new", "gone/../new"), ("sub/new", "link/new"), ("x/y", "./x/z/../y")] {
            let failure = both(a, b).unwrap_err();
            assert!(failure.effect == Effect::Nothing && failure.message.contains("listed twice"), "{failure:?}");
        }
        // 只差大小写：看文件系统。算同一个文件就在写第二份时失败，并说清楚写了哪个
        match both("case", "CASE") {
            Ok(()) => assert_eq!(fs::read_to_string(dir.path().join("CASE")).unwrap(), "second"),
            Err(failure) => assert_eq!(failure.effect, Effect::Wrote(vec!["case".into()])),
        }
        assert_eq!(fs::read_to_string(dir.path().join("case")).unwrap(), "first");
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
            write(dir.path(), dir.path(), &WriteFiles { files }).unwrap_err()
        };
        mode("unlistable", 0o300);
        mode("closed", 0o500);
        let (unconfirmed, untouched) = (fails(&["a", "unlistable/f"]), fails(&["closed/f"]));
        assert_eq!(unconfirmed.effect, Effect::Wrote(vec!["a".into(), "unlistable/f".into()]));
        assert_eq!(untouched.effect, Effect::Nothing);
        mode("unlistable", 0o700);
        mode("closed", 0o700);
        assert_eq!(fs::read_to_string(dir.path().join("unlistable/f")).unwrap(), "new");

        std::os::unix::fs::symlink("nowhere", dir.path().join("dangling")).unwrap();
        assert!(fails(&["dangling"]).message.contains("broken symbolic link"));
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
        let r = |path: &str, offset, limit| {
            let limit = Limit::try_from(limit).unwrap();
            read(dir.path(), dir.path(), &ReadFile { path: path.into(), within: None, offset, limit })
        };
        assert_eq!(r("f", 3, 4).unwrap(), FileChunk { content: Bytes("3456".into()), size: 10 });
        assert_eq!(r("f", 20, 4).unwrap(), FileChunk { content: Bytes::default(), size: 10 });
        assert!(r(".", 0, 1).is_err() && r("missing", 0, 1).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn nothing_outside_is_read_or_listed() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("work");
        fs::create_dir_all(cwd.join("site/a/sub")).unwrap();
        for file in ["secret", "work/private", "work/site/a/index.html"] {
            fs::write(dir.path().join(file), "text").unwrap();
        }
        symlink(dir.path(), cwd.join("site/out")).unwrap();
        symlink("..", cwd.join("site/work")).unwrap();
        symlink("a", cwd.join("site/alias")).unwrap();
        symlink("../../private", cwd.join("site/a/up")).unwrap();
        symlink("index.html", cwd.join("site/a/same")).unwrap();
        symlink("nowhere", cwd.join("site/a/broken")).unwrap();

        let read = |within: &str, path: &str| {
            let within = Some(within.to_string());
            super::read(&cwd, dir.path(), &ReadFile { path: path.into(), within, offset: 0, limit: Limit::MAX })
        };
        assert!(read("", "private").is_ok() && read("site/alias", "same").is_ok() && read("", "site/a/up").is_ok());
        let absolute = cwd.join("private");
        for (within, path) in [
            ("", "../secret"),
            ("..", "secret"),
            ("site/out", "secret"),
            ("site/work", "private"),
            ("site/a", "up"),
            ("site/a", "../../private"),
            ("site/a", absolute.to_str().unwrap()),
        ] {
            let why = read(within, path).unwrap_err().to_string();
            assert!(why.contains("outside"), "{within} {path}: {why}");
        }
        assert!(read("", "~/secret").is_err(), "the home directory is not known here");

        let list = |within: &str, path: &str| list(&cwd, &ListDir { within: within.into(), path: path.into() });
        let all = list("site/a", "").unwrap().unwrap();
        let names: Vec<_> = all.entries.iter().map(|e| &*e.name).collect();
        assert_eq!(names, ["sub", "broken", "index.html", "same", "up"]);
        assert_eq!((all.entries[1].kind, all.entries[3].kind), (EntryKind::Other, EntryKind::File { size: 4 }));
        assert!(all.entries[2].modified.is_some() && all.omitted == 0);
        assert!(list("", "gone").unwrap().is_none() && list("site/out", "").is_err() && list("", "private").is_err());
    }
}
