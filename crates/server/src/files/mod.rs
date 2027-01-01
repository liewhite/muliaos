//! 平台保存的文件：消息的附件、工具看到的图片、agent 发给用户的文件。
//!
//! 按内容的摘要存，内容相同只有一份；存好就不再变，也不删。别处存的是 [`File`]，里面有显示和取用要的全部，
//! 所以不另记在库里：附件和引用它的消息在同一个 JSON 里，不会对不上。

mod image;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use futures_util::{Stream, StreamExt};
use muliao_protocol::Sha256;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use tokio::io::AsyncWriteExt;

use crate::refuse;

/// 保存着的一个文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub hash: Sha256,
    /// 显示和下载时的名字
    pub name: String,
    pub mime: String,
    pub size: u64,
}

impl File {
    pub fn is_image(&self) -> bool {
        image::MIMES.contains(&self.mime.as_str())
    }
}

/// 照各服务商的限制处理好的一张图，可以直接发给模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub mime: &'static str,
    pub base64: String,
}

/// 图片 → 发给模型的各段；读不了的是空的。
pub type Pictures = HashMap<Sha256, Arc<Vec<Picture>>>;

/// 配置文件的 `[files]`。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// 一个文件最多多少字节
    pub max_bytes: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self { max_bytes: 256 << 20 }
    }
}

#[derive(Clone)]
pub struct Files {
    dir: Arc<PathBuf>,
    max_bytes: u64,
}

impl Files {
    pub fn open(dir: PathBuf, Settings { max_bytes }: Settings) -> Result<Self> {
        // 上次没写完的
        let partial = dir.join(PARTIAL);
        if partial.exists() {
            std::fs::remove_dir_all(&partial)?;
        }
        std::fs::create_dir_all(&partial)?;
        Ok(Self { dir: Arc::new(dir), max_bytes })
    }

    /// 边收边存，存好才返回。太大是拒绝。
    pub async fn put<E: Into<anyhow::Error>>(
        &self,
        name: &str,
        mut content: impl Stream<Item = Result<impl AsRef<[u8]>, E>> + Unpin,
    ) -> Result<File> {
        let partial = tempfile::NamedTempFile::new_in(self.dir.join(PARTIAL))?;
        let mut out = tokio::fs::File::from_std(partial.reopen()?);
        let (mut hash, mut size, mut head) = (sha2::Sha256::new(), 0u64, Vec::new());
        while let Some(chunk) = content.next().await {
            let chunk = chunk.map_err(Into::into)?;
            let chunk = chunk.as_ref();
            size += chunk.len() as u64;
            if size > self.max_bytes {
                refuse!("{name} 太大了，最多 {} MB", self.max_bytes >> 20);
            }
            if head.len() < SNIFF {
                head.extend_from_slice(&chunk[..chunk.len().min(SNIFF - head.len())]);
            }
            hash.update(chunk);
            out.write_all(chunk).await?;
        }
        out.flush().await?;
        out.sync_all().await?;
        let hash = Sha256::from(<[u8; 32]>::from(hash.finalize()));
        let to = self.path(hash);
        std::fs::create_dir_all(to.parent().expect("it is in a directory"))?;
        partial.persist(&to)?;
        Ok(File { hash, name: clean(name), mime: mime(name, &head).into(), size })
    }

    pub async fn put_bytes(&self, name: &str, content: Vec<u8>) -> Result<File> {
        self.put(name, futures_util::stream::iter([Ok::<_, anyhow::Error>(content)])).await
    }

    /// 网页说的附件：在不在、是什么类型由这里核对，不听它的。
    pub async fn find(&self, hash: Sha256, name: &str) -> Result<File> {
        let (me, name) = (self.clone(), name.to_string());
        tokio::task::spawn_blocking(move || me.look(hash, &name)).await?
    }

    /// 同 [`Self::find`]，在当前线程上读。
    pub fn look(&self, hash: Sha256, name: &str) -> Result<File> {
        let Ok(mut file) = std::fs::File::open(self.path(hash)) else { refuse!("附件 {name} 没有上传好") };
        let mut head = [0; SNIFF];
        let n = std::io::Read::read(&mut file, &mut head)?;
        let size = file.metadata()?.len();
        Ok(File { hash, name: clean(name), mime: mime(name, &head[..n]).into(), size })
    }

    /// 内容在磁盘上的哪里。
    pub fn path(&self, hash: Sha256) -> PathBuf {
        let hash = hash.to_string();
        self.dir.join(&hash[..2]).join(hash)
    }

    /// 准备好这些图片。处理过的留在磁盘上：每次请求发出去的逐字节相同，才用得上提示缓存。
    pub async fn pictures(&self, files: impl IntoIterator<Item = &File>) -> Result<Pictures> {
        let mut all = Pictures::new();
        for file in files {
            if file.is_image() && !all.contains_key(&file.hash) {
                let (me, hash) = (self.clone(), file.hash);
                let pictures = tokio::task::spawn_blocking(move || me.picture(hash)).await??;
                all.insert(hash, Arc::new(pictures));
            }
        }
        Ok(all)
    }

    fn picture(&self, hash: Sha256) -> Result<Vec<Picture>> {
        let path = self.path(hash);
        let ready = path.with_extension("pictures");
        if !ready.exists() {
            let source = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
            // 坏的图不能让会话从此请求不了
            let pictures = image::prepare(&source).unwrap_or_else(|why| {
                tracing::warn!(%hash, "unreadable picture: {why}");
                Vec::new()
            });
            let partial = tempfile::NamedTempFile::new_in(self.dir.join(PARTIAL))?;
            serde_json::to_writer(&partial, &pictures)?;
            partial.persist(&ready)?;
        }
        let pictures: Vec<(String, String)> = serde_json::from_slice(&std::fs::read(&ready)?)?;
        let known = |mime: &str| image::MIMES.into_iter().find(|m| *m == mime).context("an unknown kind of picture");
        pictures.into_iter().map(|(mime, base64)| Ok(Picture { mime: known(&mime)?, base64 })).collect()
    }
}

const PARTIAL: &str = "partial";

/// 看开头多少字节认类型。
const SNIFF: usize = 16;

/// 图片只信内容，其余看扩展名：只影响怎么显示，给网页时另有一道关。
fn mime(name: &str, head: &[u8]) -> &'static str {
    if let Some(image) = image::sniff(head) {
        return image;
    }
    let extension = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match extension.as_str() {
        "pdf" => "application/pdf",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" | "oga" => "audio/ogg",
        "txt" | "md" | "log" | "csv" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// 只要文件名那一段，去掉控制字符。
fn clean(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = last.chars().filter(|c| !c.is_control()).take(200).collect();
    if name.trim().is_empty() { "文件".into() } else { name }
}

/// 这份内容是不是认得的图片。
pub fn is_picture(content: &[u8]) -> bool {
    image::sniff(&content[..content.len().min(SNIFF)]).is_some()
}

/// 外面给的编号。
pub fn parse_hash(text: &str) -> Result<Sha256> {
    match Sha256::try_from(text.to_string()) {
        Ok(hash) => Ok(hash),
        Err(_) => bail!(crate::refused::Refused("文件的编号不对".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &Path) -> Files {
        Files::open(dir.to_path_buf(), Settings { max_bytes: 1 << 20 }).unwrap()
    }

    #[tokio::test]
    async fn keeps_one_copy_and_names_it_safely() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let one = files.put_bytes("../../a\n.txt", b"hello".to_vec()).await.unwrap();
        assert_eq!((one.name.as_str(), one.mime.as_str(), one.size), ("a.txt", "text/plain", 5));
        let other = files.put_bytes("b.html", b"hello".to_vec()).await.unwrap();
        assert_eq!((one.hash, other.mime.as_str()), (other.hash, "application/octet-stream"));
        assert_eq!(files.find(one.hash, "c").await.unwrap().size, 5);
        assert!(files.find(Sha256::of(b"nothing"), "c").await.unwrap_err().is::<crate::refused::Refused>());
        assert!(files.put_bytes("big", vec![0; (1 << 20) + 1]).await.unwrap_err().to_string().contains("太大"));
        assert_eq!(std::fs::read_dir(dir.path().join(PARTIAL)).unwrap().count(), 0, "nothing half-done stays");
    }

    #[tokio::test]
    async fn a_broken_picture_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let broken = files.put_bytes("x.png", b"\x89PNG\r\n\x1a\nnonsense".to_vec()).await.unwrap();
        assert!(broken.is_image());
        assert!(files.pictures([&broken]).await.unwrap()[&broken.hash].is_empty());
    }
}
