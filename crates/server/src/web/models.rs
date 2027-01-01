//! 选模型用的接口。

use axum::extract::State;
use axum::{Json, Router, routing::get};
use serde::Serialize;
use ts_rs::TS;

use super::Web;
use crate::models::Catalog;

#[derive(Debug, Serialize, TS)]
pub struct Models {
    /// 没指定模型的 agent 用哪个
    pub default: String,
    pub providers: Vec<ModelProvider>,
}

#[derive(Debug, Serialize, TS)]
pub struct ModelProvider {
    pub name: String,
    /// 完整写法 `<服务商>:<模型名>`
    pub models: Vec<String>,
    /// 为什么查不到它的列表；这时名字写什么都收
    pub error: Option<String>,
}

pub fn routes() -> Router<Web> {
    Router::new().route("/models", get(all))
}

async fn all(State(web): State<Web>) -> Json<Models> {
    let models = &web.0.models;
    let provider = |Catalog { provider: name, models }: Catalog| match models {
        Ok(models) => {
            let models = models.iter().map(|m| format!("{name}:{m}")).collect();
            ModelProvider { name, models, error: None }
        }
        Err(why) => ModelProvider { name, models: Vec::new(), error: Some(why) },
    };
    let providers = models.catalogs().await.into_iter().map(provider).collect();
    Json(Models { default: models.default_model().to_string(), providers })
}
