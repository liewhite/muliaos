//! 服务商现在有哪些模型，和人或模型写下的模型名对不对。指定模型的地方都经过 [`Models::check`]。

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use reqwest::{IntoUrl, RequestBuilder, StatusCode};
use serde::Deserialize;
use tokio::sync::Mutex;

use super::{Endpoint, ModelRef, Models, wire};
use crate::refused::Refused;

/// 列表隔多久重新查。名字不在列表里时只信很新的：可能是刚上的模型。
const FRESH: Duration = Duration::from_secs(600);
const VERY_FRESH: Duration = Duration::from_secs(10);
/// 查一个服务商最多等多久。
const PATIENCE: Duration = Duration::from_secs(20);
const MAX_PAGES: usize = 20;
/// 说错名字时最多列出几个。
const SHOWN: usize = 50;

/// 上一次查到的，或为什么没查到。
type Listed = Result<Vec<String>, String>;

#[derive(Default)]
pub struct Cache(Mutex<Option<(Instant, Listed)>>);

/// 一个服务商的模型，按名字排好。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    pub provider: String,
    pub models: Listed,
}

#[derive(Deserialize)]
struct Page {
    data: Vec<Model>,
    #[serde(default)]
    has_more: bool,
    last_id: Option<String>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
}

impl Models {
    /// 全部服务商的，按服务商名排好。
    pub async fn catalogs(&self) -> Vec<Catalog> {
        let one = |(name, endpoint): (&String, _)| {
            let provider = name.clone();
            async move { Catalog { provider, models: self.list(endpoint, FRESH).await } }
        };
        let mut all = join_all(self.0.endpoints.iter().map(one)).await;
        all.sort_by(|a, b| a.provider.cmp(&b.provider));
        all
    }

    /// 写下的模型能不能用：服务商要配置了，名字要在它的列表里，或者单独查得到（别名不在列表里）；
    /// 查不了就只看服务商。会等网络。
    pub async fn check(&self, text: &str) -> Result<ModelRef, Refused> {
        let why = match text.parse::<ModelRef>() {
            Err(why) => why,
            Ok(model) => match self.0.endpoints.get(&model.provider) {
                None => {
                    let mut names: Vec<_> = self.0.endpoints.keys().map(String::as_str).collect();
                    names.sort();
                    format!("没有配置服务商 {}，现有：{}", model.provider, names.join("、"))
                }
                Some(endpoint) => {
                    let has = |listed: &Listed| match listed {
                        Ok(names) => names.is_empty() || names.contains(&model.model),
                        Err(_) => true,
                    };
                    if has(&self.list(endpoint, FRESH).await)
                        || has(&self.list(endpoint, VERY_FRESH).await)
                        || !self.is_missing(endpoint, &model.model).await
                    {
                        return Ok(model);
                    }
                    format!("服务商 {} 没有模型 {}", model.provider, model.model)
                }
            },
        };
        let known = self.catalogs().await.into_iter().flat_map(|Catalog { provider, models }| {
            models.unwrap_or_default().into_iter().map(move |model| ModelRef { provider: provider.clone(), model })
        });
        let near = near(text, &known.collect::<Vec<_>>());
        let hint = if near.is_empty() { String::new() } else { format!("。名字相近的：{}", near.join("、")) };
        Err(Refused(format!("模型 {text} 用不了：{why}{hint}")))
    }

    /// 同时来问的等同一次查询。没查到的也记一会儿，坏掉的服务商不会让每次核对都等很久。
    async fn list(&self, endpoint: &Endpoint, age: Duration) -> Listed {
        let mut cache = endpoint.catalog.0.lock().await;
        if let Some((at, listed)) = &*cache {
            let age = if listed.is_ok() { age } else { age.min(PATIENCE) };
            if at.elapsed() < age {
                return listed.clone();
            }
        }
        let listed = tokio::time::timeout(PATIENCE, self.fetch(endpoint)).await;
        let listed = listed.unwrap_or_else(|_| Err(format!("超过 {} 秒没有答复", PATIENCE.as_secs())));
        *cache = Some((Instant::now(), listed.clone()));
        listed
    }

    /// 服务商明确说没有这个模型。别的答复、没有答复都不算。
    async fn is_missing(&self, endpoint: &Endpoint, model: &str) -> bool {
        let Ok(mut url) = models_url(endpoint).parse::<reqwest::Url>() else { return false };
        // 名字里可以有斜杠，要算在一段里
        url.set_query(None);
        if let Ok(mut path) = url.path_segments_mut() {
            path.push(model);
        }
        let asked = self.get(endpoint, url).timeout(PATIENCE).send().await;
        asked.is_ok_and(|response| response.status() == StatusCode::NOT_FOUND)
    }

    fn get(&self, Endpoint { provider, .. }: &Endpoint, url: impl IntoUrl) -> RequestBuilder {
        let headers = wire(provider.protocol).headers(&provider.api_key.0);
        headers.into_iter().fold(self.0.http.get(url), |get, (header, value)| get.header(header, value))
    }

    async fn fetch(&self, endpoint: &Endpoint) -> Listed {
        let url = models_url(endpoint);
        let broken = |e: reqwest::Error| format!("{:#}", anyhow::Error::new(e));
        let (mut names, mut after) = (Vec::new(), None);
        for _ in 0..MAX_PAGES {
            let mut get = self.get(endpoint, &url);
            if let Some(after) = &after {
                get = get.query(&[("after_id", after)]);
            }
            let response = get.send().await.and_then(reqwest::Response::error_for_status).map_err(broken)?;
            let Page { data, has_more, last_id } = response.json().await.map_err(broken)?;
            names.extend(data.into_iter().map(|m| m.id));
            after = last_id.filter(|_| has_more);
            if after.is_none() {
                break;
            }
        }
        names.sort();
        names.dedup();
        Ok(names)
    }
}

fn models_url(Endpoint { provider, .. }: &Endpoint) -> String {
    wire(provider.protocol).models_url(provider.base_url.trim_end_matches('/'))
}

/// 名字相近的，给完整写法。把模型名拆成一段段字母和数字，共有的段最多的算最近，至少要共有一段字母。
fn near(text: &str, known: &[ModelRef]) -> Vec<String> {
    let wanted = segments(text.split_once(':').map_or(text, |(_, model)| model));
    let score = |model: &ModelRef| {
        let has = segments(&model.model);
        let shared = || wanted.iter().map(|(segment, n)| (segment, *n.min(has.get(segment).unwrap_or(&0))));
        let word = shared().any(|(segment, n)| n > 0 && segment.starts_with(char::is_alphabetic));
        if word { shared().map(|(_, n)| n).sum() } else { 0 }
    };
    let scored: Vec<(usize, &ModelRef)> = known.iter().map(|m| (score(m), m)).collect();
    let best = scored.iter().map(|(score, _)| *score).max().unwrap_or(0);
    let mut nearest: Vec<_> =
        scored.into_iter().filter(|(score, _)| best > 0 && *score == best).map(|(_, m)| m.to_string()).collect();
    nearest.sort();
    nearest.truncate(SHOWN);
    nearest
}

/// 各段出现几次。
fn segments(name: &str) -> BTreeMap<String, usize> {
    let mut all = BTreeMap::new();
    let name = name.to_lowercase();
    for word in name.split(|c: char| !c.is_alphanumeric()) {
        let chars: Vec<char> = word.chars().collect();
        for segment in chars.chunk_by(|a, b| a.is_numeric() == b.is_numeric()) {
            *all.entry(segment.iter().collect()).or_default() += 1;
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::extract::{Path, RawQuery};
    use axum::routing::get;
    use serde_json::json;

    use super::*;

    #[test]
    fn near_names_share_the_most_segments() {
        let known: Vec<ModelRef> =
            ["a:claude-opus-4-1", "a:claude-opus-4-5", "b:claude-sonnet-4-5", "b:gpt-5", "b:model-1"]
                .map(|m| m.parse().unwrap())
                .into();
        assert_eq!(near("x:Claude-Opus-4.5", &known), ["a:claude-opus-4-5"]);
        assert_eq!(near("opus", &known), ["a:claude-opus-4-1", "a:claude-opus-4-5"]);
        assert_eq!(near("gpt5", &known), ["b:gpt-5"]);
        assert!(near("x:5", &known).is_empty(), "a shared number alone means nothing");
    }

    /// 单独查：只认得别名，有一个查不了。
    fn one(id: &str, alias: &str) -> StatusCode {
        match id {
            id if id == alias => StatusCode::OK,
            "busy" => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::NOT_FOUND,
        }
    }

    #[tokio::test]
    async fn checks_against_what_the_provider_lists() {
        let asked = Arc::<AtomicUsize>::default();
        let count = asked.clone();
        let router = Router::new()
            .route(
                "/a/v1/models",
                get(async |RawQuery(query): RawQuery| {
                    axum::Json(match query.unwrap().contains("after_id=opus-1") {
                        false => json!({ "data": [{ "id": "opus-1" }], "has_more": true, "last_id": "opus-1" }),
                        true => json!({ "data": [{ "id": "haiku-1" }], "has_more": false, "last_id": "haiku-1" }),
                    })
                }),
            )
            .route("/a/v1/models/{id}", get(async |Path(id): Path<String>| one(&id, "opus-latest")))
            .route("/o/models/{id}", get(async |Path(id): Path<String>| one(&id, "lab/gpt")))
            .route(
                "/o/models",
                get(async move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({ "object": "list", "data": [{ "id": "gpt-5" }] }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = |protocol: &str, path: &str| json!({ "protocol": protocol, "base_url": format!("{base}/{path}"), "api_key": "key" });
        let settings = json!({ "default": "a:opus-1", "providers": {
            "a": provider("anthropic", "a"), "o": provider("openai-responses", "o"), "silent": provider("anthropic", "none"),
        } });
        let models = Models::new(serde_json::from_value(settings).unwrap()).unwrap();

        let catalogs = models.catalogs().await;
        assert_eq!(catalogs[0].models, Ok(vec!["haiku-1".into(), "opus-1".into()]), "every page");
        assert!(catalogs[2].models.is_err());
        for good in ["a:haiku-1", "o:gpt-5", "silent:whatever"] {
            assert_eq!(models.check(good).await.unwrap().to_string(), good);
        }
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the list is remembered");
        for unlisted in ["a:opus-latest", "o:lab/gpt", "o:busy"] {
            assert_eq!(models.check(unlisted).await.unwrap().to_string(), unlisted);
        }
        for (bad, hints) in [
            ("o:opus-2", ["没有模型 opus-2", "a:opus-1"]),
            ("z:gpt-5", ["没有配置服务商 z，现有：a、o、silent", "o:gpt-5"]),
            ("gpt", ["<服务商>:<模型名>", "o:gpt-5"]),
        ] {
            let Refused(why) = models.check(bad).await.unwrap_err();
            assert!(hints.iter().all(|h| why.contains(h)), "{why}");
        }
    }
}
