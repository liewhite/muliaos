//! 假的模型、真的服务端、真的客户端进程，和一个 agent。

use std::fs;
use std::path::PathBuf;

use muliao_server::agents::AgentId;
use muliao_server::execution::ClientId;
use muliao_server::sessions::{Mail, SessionId, Snapshot, State};
use serde_json::{Value, json};

use super::model::{Answer, FakeModel};
use super::{Client, Server, until};

pub struct World {
    pub dir: tempfile::TempDir,
    pub model: FakeModel,
    pub server: Server,
    pub client: ClientId,
    pub agent: AgentId,
    /// 客户端的凭据，和它的进程
    token: String,
    process: Client,
}

impl World {
    pub fn new(script: impl Fn(usize, &Value) -> Answer + Send + Sync + 'static) -> Self {
        let (dir, model) = (tempfile::tempdir().unwrap(), FakeModel::start(script));
        let data = dir.path().join("data");
        let server = Server::with_models(&data, None, model.address);
        let (id, token) = server.add_client(&data);
        let process = Client::start(&dir.path().join("state"), server.address, &token);
        fs::create_dir(dir.path().join("work")).unwrap();
        // 固定说明里写着是什么机器
        until("the client connects", || server.knows(id));
        let work = dir.path().join("work");
        let agent = server.add_agent(id, json!({ "name": "工人", "description": "测试", "workspace": work }));
        Self { dir, model, server, client: id, agent, token, process }
    }

    pub fn restart_server(self) -> Self {
        self.while_down(|| {})
    }

    /// 服务端停着的时候做点什么，再原地重起。
    pub fn while_down(self, work: impl FnOnce()) -> Self {
        let address = self.server.kill();
        work();
        let server = Server::with_models(&self.dir.path().join("data"), Some(address), self.model.address);
        Self { server, ..self }
    }

    /// 正常退出，再起来。
    pub fn restart_client(self) -> Self {
        self.process.quit();
        let process = Client::start(&self.dir.path().join("state"), self.server.address, &self.token);
        Self { process, ..self }
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join("work").join(name)
    }

    /// 和同事共用工作目录的另一个 agent。
    pub fn add(&self, name: &str, mut more: Value) -> AgentId {
        more["name"] = name.into();
        more["description"] = format!("{name}的活").into();
        more["workspace"] = self.dir.path().join("work").to_str().unwrap().into();
        self.server.add_agent(self.client, more)
    }

    pub fn open(&self, text: &str) -> SessionId {
        self.open_with(self.agent, text)
    }

    pub fn open_with(&self, agent: AgentId, text: &str) -> SessionId {
        let mail = Mail::user(text);
        self.server.block(self.server.sessions.create(agent, None, mail)).unwrap()
    }

    pub fn send(&self, id: SessionId, text: &str) {
        let mail = Mail::user(text);
        self.server.block(self.server.sessions.send(id, mail)).unwrap();
    }

    pub fn stop(&self, id: SessionId) {
        self.server.block(self.server.sessions.stop(id)).unwrap();
    }

    pub fn see(&self, id: SessionId) -> Snapshot {
        self.server.block(self.server.sessions.snapshot(id)).unwrap()
    }

    /// 等它在等着什么。
    pub fn waits(&self, id: SessionId) -> Snapshot {
        until("the session waits", || self.see(id).state == State::Waiting);
        self.see(id)
    }

    /// 等它都做完，或者失败。
    pub fn rest(&self, id: SessionId) -> Snapshot {
        until("the session rests", || {
            let now = self.see(id);
            !matches!(now.state, State::Running | State::Waiting) && now.queued.is_empty()
        });
        self.see(id)
    }
}
