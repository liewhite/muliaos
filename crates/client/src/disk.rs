//! 掉电也不会留下半个文件的写法。

use std::fs::{self, File, Permissions};
use std::io::{self, Write};
use std::path::Path;

/// [`replace`] 没做完。
#[derive(Debug)]
pub enum ReplaceError {
    /// 原来的文件没动
    Untouched(io::Error),
    /// 已经换成新内容，但没能确认落盘
    Unconfirmed(io::Error),
}

impl std::fmt::Display for ReplaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Untouched(e) => e.fmt(f),
            Self::Unconfirmed(e) => write!(f, "written, but could not confirm it reached the disk: {e}"),
        }
    }
}

impl std::error::Error for ReplaceError {}

/// 换到什么地方。
pub enum Target {
    /// 没有这个文件；换上之前别人抢先建了就失败，不覆盖
    New,
    /// 有没有都换上
    Any,
}

/// 写临时文件、落盘、改名换上、再让目录项落盘。`permissions` 不给时只有本用户能读写。
pub fn replace(
    path: &Path,
    content: &[u8],
    target: Target,
    permissions: Option<Permissions>,
) -> Result<(), ReplaceError> {
    let dir = prepare_and_swap(path, content, target, permissions).map_err(ReplaceError::Untouched)?;
    match sync_dir(dir) {
        // 有的文件系统（一些网络盘、FUSE）不支持对目录 fsync，那里只能做到这一步
        #[cfg(unix)]
        Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP)) => Ok(()),
        r => r.map_err(ReplaceError::Unconfirmed),
    }
}

fn prepare_and_swap<'a>(
    path: &'a Path,
    content: &[u8],
    target: Target,
    permissions: Option<Permissions>,
) -> io::Result<&'a Path> {
    let dir = path.parent().ok_or_else(|| io::Error::other("path has no parent directory"))?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(content)?;
    if let Some(p) = permissions {
        tmp.as_file().set_permissions(p)?;
    }
    tmp.as_file().sync_all()?;
    match target {
        Target::Any => tmp.persist(path)?,
        Target::New => match tmp.persist_noclobber(path) {
            Ok(file) => file,
            // 有的文件系统做不到「不存在才换上」（没有硬链接），退而求其次：看一眼再换
            Err(e) if e.error.kind() != io::ErrorKind::AlreadyExists && fs::symlink_metadata(path).is_err() => {
                e.file.persist(path)?
            }
            Err(e) => return Err(e.error),
        },
    };
    Ok(dir)
}

/// 让目录项落盘。
#[cfg(unix)]
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
pub fn sync_dir(_: &Path) -> io::Result<()> {
    Ok(())
}

pub fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}
