//! 登录好的网页，按接口说话。

use reqwest::header::{COOKIE, SET_COOKIE};
use reqwest::{Client as Http, Method, Response, StatusCode};
use serde_json::{Value, json};

use super::world::World;

pub struct Page<'a> {
    pub w: &'a World,
    pub http: Http,
    pub cookie: String,
}

impl<'a> Page<'a> {
    pub fn login(w: &'a World) -> Self {
        let mut page = Self { w, http: Http::new(), cookie: String::new() };
        let response = page.ask(Method::POST, "/api/login", Some(json!({ "password": "open sesame" })));
        page.cookie = response.headers()[SET_COOKIE].to_str().unwrap().split(';').next().unwrap().into();
        page
    }

    pub fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.http.request(method, format!("http://{}{path}", self.w.server.address)).header(COOKIE, &self.cookie)
    }

    pub fn send(&self, request: reqwest::RequestBuilder) -> Response {
        self.w.server.block(request.send()).unwrap()
    }

    pub fn ask(&self, method: Method, path: &str, body: Option<Value>) -> Response {
        let request = self.request(method, path);
        self.send(match body {
            Some(body) => request.json(&body),
            None => request,
        })
    }

    pub fn get(&self, path: &str) -> Value {
        let response = self.ask(Method::GET, &format!("/api/{path}"), None);
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        self.w.server.block(response.json()).unwrap()
    }

    /// 做成了返回答复（没有就是 null），没做成返回状态和原因。
    pub fn post(&self, path: &str, body: Value) -> Result<Value, (u16, String)> {
        let response = self.ask(Method::POST, &format!("/api/{path}"), Some(body));
        let (status, text) = (response.status(), self.w.server.block(response.text()).unwrap());
        let value: Value = serde_json::from_str(&text).unwrap_or_default();
        match status.is_success() {
            true => Ok(value),
            false => Err((status.as_u16(), value["error"].as_str().unwrap_or(&text).into())),
        }
    }

    /// 被拒绝，原因里有这几个字。
    pub fn refused(&self, path: &str, body: Value, why: &str) {
        let (status, said) = self.post(path, body).unwrap_err();
        assert!((400..500).contains(&status) && said.contains(why), "{status} {said}");
    }
}
