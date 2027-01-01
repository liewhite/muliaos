//! 语音转文字，配置了 `[transcription]` 才有。用百炼录音识别的同步接口（multimodal-generation，不流式），录音只在内存里。
//!
//! 人在页面上等着，所以不重试，出了什么错直接说。不用全模态的对话模型：它会把话当成提问来回答，还慢。

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Result, ensure};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::models::ApiKey;
use crate::refuse;

/// 配置文件的 `[transcription]`。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub api_key: ApiKey,
    pub model: String,
    #[serde(default = "base_url")]
    pub base_url: String,
    /// 一段录音最多多少字节
    #[serde(default = "max_bytes")]
    pub max_bytes: usize,
    /// 热词和权重
    #[serde(default)]
    pub vocabulary: BTreeMap<String, i32>,
    /// 会说哪些语言，如 `["zh", "en"]`
    #[serde(default)]
    pub language_hints: Vec<String>,
}

fn base_url() -> String {
    "https://dashscope.aliyuncs.com/api/v1".into()
}

fn max_bytes() -> usize {
    10 << 20
}

const TIMEOUT: Duration = Duration::from_secs(60);

/// 录音的格式，按媒体类型认。Chrome 和 Firefox 录的是 webm 或 ogg，iOS 是 mp4。
fn format(media: &str) -> Option<&'static str> {
    Some(match media {
        "audio/webm" => "webm",
        "audio/ogg" => "ogg",
        "audio/mp4" => "mp4",
        "audio/x-m4a" | "audio/m4a" => "m4a",
        "audio/aac" => "aac",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/flac" => "flac",
        "audio/amr" => "amr",
        _ => return None,
    })
}

pub struct Transcriber {
    settings: Settings,
    http: reqwest::Client,
}

impl Transcriber {
    pub fn new(settings: Settings) -> Result<Self> {
        ensure!(settings.base_url.parse::<reqwest::Url>().is_ok(), "transcription.base_url is not a URL");
        Ok(Self { settings, http: reqwest::Client::builder().no_proxy().timeout(TIMEOUT).build()? })
    }

    pub fn max_bytes(&self) -> usize {
        self.settings.max_bytes
    }

    /// 说了什么，原样的文字；没听到人说话是空的。`kind`：录音的 content-type。
    pub async fn transcribe(&self, audio: &[u8], kind: &str) -> Result<String> {
        let media = kind.split(';').next().unwrap_or_default().trim().to_lowercase();
        let Some(format) = format(&media) else { refuse!("不认识这种录音：{kind}") };
        if audio.is_empty() {
            refuse!("录音是空的");
        }
        let Settings { api_key: ApiKey(key), model, base_url, vocabulary, language_hints, .. } = &self.settings;
        let data = format!("data:{media};base64,{}", BASE64_STANDARD.encode(audio));
        let mut parameters = json!({ "format": format });
        if !vocabulary.is_empty() {
            parameters["vocabulary"] = json!(vocabulary);
        }
        if !language_hints.is_empty() {
            parameters["language_hints"] = json!(language_hints);
        }
        let content = json!([{ "type": "input_audio", "input_audio": { "data": data } }]);
        let body = json!({
            "model": model,
            "input": { "messages": [{ "role": "user", "content": content }] },
            "parameters": parameters,
        });
        let url = format!("{}/services/aigc/multimodal-generation/generation", base_url.trim_end_matches('/'));
        let sent = self.http.post(url).bearer_auth(key).header("x-dashscope-sse", "disable").json(&body).send().await;
        let answer = match sent {
            Ok(response) => (response.status(), response.text().await),
            Err(e) => refuse!("连不上转写服务：{:#}", anyhow::Error::new(e)),
        };
        let (status, text) = match answer {
            (status, Ok(text)) => (status, text),
            (_, Err(e)) => refuse!("转写服务没说完就断了：{:#}", anyhow::Error::new(e)),
        };
        let said = serde_json::from_str::<Value>(&text).ok();
        match said.as_ref().and_then(|v| v["output"]["text"].as_str()).filter(|_| status.is_success()) {
            Some(text) => Ok(text.trim().to_string()),
            None => refuse!("转写服务返回 HTTP {status}：{}", text.chars().take(300).collect::<String>()),
        }
    }
}
