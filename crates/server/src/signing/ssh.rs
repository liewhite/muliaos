//! OpenSSH 的 ed25519 用户证书（PROTOCOL.certkeys）。

use base64::prelude::{BASE64_STANDARD, Engine};
use serde::{Deserialize, Serialize};
use ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey};
use ssh_key::{LineEnding, PrivateKey, PublicKey};

const CERTIFICATE: &str = "ssh-ed25519-cert-v01@openssh.com";
const KEY: &str = "ssh-ed25519";
/// 开头往前留一点，容服务器的时钟偏差。
const SKEW: i64 = 300;

/// 请 CA 签一张用户证书。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// 给哪把钥匙签（`ssh-ed25519 AAAA…`）
    pub public_key: String,
    /// 能登录的「账户@主机」
    pub logins: Vec<String>,
    pub minutes: u32,
    /// 只许从哪些地址用（CIDR，逗号分隔）
    pub source: Option<String>,
    /// 记在证书里，服务器日志看得到
    pub label: String,
    /// 随机的
    pub nonce: [u8; 32],
}

impl Request {
    /// 签名覆盖的字节。从 `at`（epoch 秒）起有效。
    pub fn to_sign(&self, ca: &[u8; 32], at: i64) -> Result<Vec<u8>, String> {
        let key = PublicKey::from_openssh(&self.public_key).map_err(|e| format!("请求里的公钥不对：{e}"))?;
        let key = key.key_data().ed25519().ok_or("请求里的公钥不是 ed25519 的")?;
        let moment = |at: i64| u64::try_from(at).map_err(|_| "时间不对".to_string());
        let serial = u64::from_be_bytes(self.nonce[..8].try_into().expect("8 bytes"));
        let logins = self.logins.iter().fold(Wire::default(), |w, login| w.bytes(login));
        let options = match &self.source {
            None => Wire::default(),
            Some(source) => Wire::default().bytes("source-address").bytes(Wire::default().bytes(source).0),
        };
        // 只给终端与端口转发；不给 X11、agent 转发与 ~/.ssh/rc
        let extensions = ["permit-port-forwarding", "permit-pty"];
        let extensions = extensions.into_iter().fold(Wire::default(), |w, name| w.bytes(name).bytes(""));
        Ok(Wire::default()
            .bytes(CERTIFICATE)
            .bytes(self.nonce)
            .bytes(key.0)
            .raw(serial.to_be_bytes())
            .raw(1u32.to_be_bytes()) // 用户证书
            .bytes(&self.label)
            .bytes(logins.0)
            .raw(moment(at - SKEW)?.to_be_bytes())
            .raw(moment(at + i64::from(self.minutes) * 60)?.to_be_bytes())
            .bytes(options.0)
            .bytes(extensions.0)
            .bytes("")
            .bytes(Wire::default().bytes(KEY).bytes(ca).0)
            .0)
    }

    /// 证书文件的那一行。
    pub fn signed(&self, ca: &[u8; 32], at: i64, signature: &[u8; 64]) -> Result<String, String> {
        let signature = Wire::default().bytes(KEY).bytes(signature).0;
        let all = Wire(self.to_sign(ca, at)?).bytes(signature).0;
        Ok(format!("{CERTIFICATE} {} {}", BASE64_STANDARD.encode(all), self.label))
    }
}

/// 是不是 SSH 认的待签字节：给任何一种公钥（ed25519、ecdsa、rsa、sk-……）的证书，或 `ssh-keygen -Y` 的签名。
/// 证书开头是带长度的类型名，长度字段写的什么都不管。
pub fn is_ours(bytes: &[u8]) -> bool {
    let kind = &bytes[bytes.len().min(4)..bytes.len().min(68)];
    bytes.starts_with(b"SSHSIG") || kind.windows(7).any(|w| w == b"-cert-v")
}

/// 读不带口令的 OpenSSH 私钥文件，返回种子。换行被单行输入框删掉了也认。
pub fn read_private(text: &str) -> Result<[u8; 32], String> {
    const MARK: &str = "OPENSSH PRIVATE KEY-----";
    let body = text.replace(&format!("-----BEGIN {MARK}"), "").replace(&format!("-----END {MARK}"), "");
    let body: Vec<u8> = body.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let lines: Vec<_> = body.chunks(70).map(String::from_utf8_lossy).collect();
    let file = format!("-----BEGIN {MARK}\n{}\n-----END {MARK}\n", lines.join("\n"));
    let key = PrivateKey::from_openssh(file).map_err(|e| format!("读不懂：{e}"))?;
    if key.is_encrypted() {
        return Err("私钥带了口令：要用不带口令的（ssh-keygen -N ''）".into());
    }
    key.key_data().ed25519().map(|pair| pair.private.to_bytes()).ok_or_else(|| "不是 ed25519 的".into())
}

/// 种子对应的私钥文件与公钥行。
pub fn write_private(seed: &[u8; 32]) -> Result<(String, String), ssh_key::Error> {
    let key = PrivateKey::from(Ed25519Keypair::from(Ed25519PrivateKey::from_bytes(seed)));
    Ok((key.to_openssh(LineEnding::LF)?.to_string(), key.public_key().to_openssh()?))
}

/// 公钥行。
pub fn public_line(key: &[u8; 32]) -> String {
    format!("{KEY} {}", BASE64_STANDARD.encode(Wire::default().bytes(KEY).bytes(key).0))
}

/// SSH 线上格式（RFC 4251）。
#[derive(Default)]
struct Wire(Vec<u8>);

impl Wire {
    fn raw(mut self, bytes: impl AsRef<[u8]>) -> Self {
        self.0.extend(bytes.as_ref());
        self
    }

    fn bytes(self, bytes: impl AsRef<[u8]>) -> Self {
        let bytes = bytes.as_ref();
        let length = u32::try_from(bytes.len()).expect("a certificate is small");
        self.raw(length.to_be_bytes()).raw(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signing::{Algorithm, Key};
    use std::process::Command;

    #[test]
    fn certificates_match_what_ssh_keygen_makes() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let done = Command::new("ssh-keygen").args(args).current_dir(&dir).output().unwrap();
            assert!(done.status.success(), "{args:?}: {}", String::from_utf8_lossy(&done.stderr));
            String::from_utf8(done.stdout).unwrap()
        };
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        run(&["-q", "-t", "ed25519", "-N", "", "-C", "ca", "-f", "ca"]);
        run(&["-q", "-t", "ed25519", "-N", "p", "-f", "locked"]);
        assert!(read_private(&read("locked")).unwrap_err().contains("口令"));
        let ca = Key::read(Algorithm::Ed25519, &read("ca").replace('\n', "")).unwrap();
        let public: [u8; 32] = bs58::decode(ca.identity().address).into_vec().unwrap().try_into().unwrap();
        assert!(read("ca.pub").starts_with(&public_line(&public)));

        let (private, line) = write_private(&[7; 32]).unwrap();
        std::fs::write(dir.path().join("user.pub"), &line).unwrap();
        assert!(read_private(&private).unwrap() == [7; 32]);
        for source in [None, Some("203.0.113.7/32,10.0.0.0/8".to_string())] {
            let mut args = vec!["-q", "-s", "ca", "-I", "muliao:a", "-n", "admin@relay,root@jlp", "-V"];
            let limit = source.as_ref().map(|s| format!("source-address={s}"));
            args.extend(["0x6a000000:0x6a000708", "-O", "clear", "-O", "permit-pty", "-O", "permit-port-forwarding"]);
            args.extend(limit.iter().flat_map(|limit| ["-O", limit.as_str()]));
            let request = |nonce: [u8; 32]| Request {
                public_key: line.clone(),
                logins: vec!["admin@relay".into(), "root@jlp".into()],
                minutes: 25,
                source: source.clone(),
                label: "muliao:a".into(),
                nonce,
            };
            let serial = u64::from_be_bytes([1; 8]).to_string();
            args.extend(["-z", &serial, "user.pub"]);
            run(&args);
            let theirs = BASE64_STANDARD.decode(read("user-cert.pub").split(' ').nth(1).unwrap()).unwrap();
            // 随机数是它自己挑的，换成我们的再比；签名也就只能各签各的
            let mut expected = theirs[..theirs.len() - 4 - 83].to_vec();
            let at = 4 + CERTIFICATE.len() + 4;
            expected[at..at + 32].copy_from_slice(&[1; 32]);
            let ours = request([1; 32]);
            assert_eq!(ours.to_sign(&public, 0x6a000000 + SKEW).unwrap(), expected);

            let signature = ca.sign(&ours.to_sign(&public, 0x6a000000).unwrap()).unwrap();
            let signed = ours.signed(&public, 0x6a000000, signature.as_slice().try_into().unwrap()).unwrap();
            std::fs::write(dir.path().join("mine-cert.pub"), signed + "\n").unwrap();
            let shown = run(&["-L", "-f", "mine-cert.pub"]);
            assert!(shown.contains("admin@relay") && shown.contains("permit-pty"), "{shown}");
            assert_eq!(shown.contains("source-address"), source.is_some());
        }
    }
}
