//! 与一个客户端的连接。这个客户端的派发、取消、确认只有这里做，同一时刻只有一条连接在做。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use muliao_protocol::{
    Attempt, CallId, JournalId, MAX_MESSAGE, MAX_SECRETS, PATH, PING, SILENCE, Seq, ToClient, ToServer, VERSION,
};
use rusqlite::Transaction;
use tokio::sync::{Notify, mpsc};
use tokio::time::{interval, timeout};

use super::{ClientId, Execution, Live, Online, Settled, store, token_hash};

pub fn router(execution: Execution) -> Router {
    Router::new().route(PATH, get(accept)).with_state(execution)
}

async fn accept(State(execution): State<Execution>, headers: HeaderMap, upgrade: WebSocketUpgrade) -> Response {
    let token =
        headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    let Some(hash) = token.map(token_hash) else { return StatusCode::UNAUTHORIZED.into_response() };
    let client = match execution.0.db.read(move |tx| store::client_by_token(tx, &hash)).await {
        Ok(Some(client)) => client,
        Ok(None) => return StatusCode::UNAUTHORIZED.into_response(),
        Err(e) => {
            tracing::error!("could not check a client's token: {e:#}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    upgrade.max_message_size(MAX_MESSAGE).max_frame_size(MAX_MESSAGE).on_upgrade(move |socket| async move {
        match serve(&execution, client, socket).await {
            Ok(()) => tracing::info!(%client, "client replaced or removed"),
            Err(e) => tracing::warn!(%client, "client disconnected: {e:#}"),
        }
    })
}

/// 到断开为止。
async fn serve(execution: &Execution, client: ClientId, socket: WebSocket) -> Result<()> {
    let (tx, mut rx) = socket.split();
    let Some(hello) = timeout(SILENCE, receive(&mut rx)).await.context("no hello")?? else { bail!("expected hello") };
    let ToServer::Hello { version, journal, attempt, machine, held, last } = hello else { bail!("expected hello") };
    ensure!(version == VERSION, "the client speaks protocol {version}, this server {VERSION}");

    let seat = Seat::take(execution, client, journal, attempt)?;
    let turn = execution.clients().entry(client).or_default().turn.clone();
    // 被踢时就地放弃：已交给写线程的事务照样做完，并且排在下一条连接的前面
    tokio::select! {
        () = seat.kick.notified() => Ok(()),
        end = async {
            let _turn = turn.lock().await;
            execution.0.db.write(move |tx| store::connected(tx, client, &machine)).await?;
            let (ack, acks) = mpsc::unbounded_channel();
            let sender = Sender { execution, client, journal, tx, canceled: HashSet::new() };
            // 收和发各走各的，收永远不等发：两边都在发大消息、又都不收，就会互相卡死
            tokio::select! {
                end = sender.run(held.into_iter().collect(), last, acks, &seat.wake) => end,
                end = handle(execution, client, &mut rx, &ack) => end,
            }
        } => end,
    }
}

/// 占着这个客户端的在线位置，丢弃时让出。
struct Seat<'a> {
    execution: &'a Execution,
    client: ClientId,
    wake: Arc<Notify>,
    kick: Arc<Notify>,
}

impl<'a> Seat<'a> {
    /// 同一份执行记录重连就顶掉旧连接；另一份则拒绝：令牌被复制到了两台机器，让它们轮流顶替会把对方的执行都判成丢失。
    /// 在网络里迟到的旧连接也拒绝：它报的是过时的情况。
    fn take(execution: &'a Execution, client: ClientId, journal: JournalId, attempt: Attempt) -> Result<Self> {
        let (wake, kick) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let mut clients = execution.clients();
        let slot = clients.entry(client).or_default();
        let stale = slot.latest.is_some_and(|(j, latest)| j == journal && attempt <= latest);
        ensure!(!stale, "a newer connection of this client was already here");
        if let Some(old) = &slot.online {
            ensure!(old.journal == journal, "this client is already connected from another installation");
            old.kick.notify_one();
        }
        slot.latest = Some((journal, attempt));
        slot.online = Some(Online { journal, wake: wake.clone(), kick: kick.clone() });
        Ok(Self { execution, client, wake, kick })
    }
}

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        let mut clients = self.execution.clients();
        let slot = clients.entry(self.client).or_default();
        if slot.online.as_ref().is_some_and(|o| Arc::ptr_eq(&o.kick, &self.kick)) {
            slot.online = None;
        }
    }
}

/// 发的一方：派发、取消、确认。
struct Sender<'a> {
    execution: &'a Execution,
    client: ClientId,
    journal: JournalId,
    tx: SplitSink<WebSocket, Message>,
    /// 没结局的里，已经让它取消的
    canceled: HashSet<CallId>,
}

impl Sender<'_> {
    async fn run(
        mut self,
        held: HashSet<CallId>,
        last: Seq,
        mut acks: mpsc::UnboundedReceiver<CallId>,
        wake: &Notify,
    ) -> Result<()> {
        let count = held.len();
        let strangers = self.reconcile(held, last).await?;
        self.send(&ToClient::Welcome { epoch: self.execution.0.epoch }).await?;
        tracing::info!(client = %self.client, held = count, "client connected");
        for call in strangers {
            self.send(&ToClient::Cancel { call }).await?;
        }
        self.dispatch().await?;
        let mut ping = interval(PING);
        loop {
            tokio::select! {
                Some(call) = acks.recv() => self.send(&ToClient::Ack { call }).await?,
                () = wake.notified() => self.dispatch().await?,
                _ = ping.tick() => self.send_raw(Message::Ping(Default::default())).await?,
            }
        }
    }

    /// 返回客户端手里有、这边却不认为没结局的。
    async fn reconcile(&self, held: HashSet<CallId>, last: Seq) -> Result<Vec<CallId>> {
        let (client, journal) = (self.client, self.journal);
        let committed =
            |me: &Execution, done: &store::Reconciled| done.settled.iter().for_each(|call| me.announce(*call));
        let work = move |tx: &Transaction| store::reconcile(tx, client, journal, &held, last);
        Ok(self.execution.change(work, committed).await?.strangers)
    }

    /// 把库里该告诉客户端的都告诉它。对过账之后，库里派发过的就是客户端接到了的。
    async fn dispatch(&mut self) -> Result<()> {
        let client = self.client;
        let open = self.execution.0.db.read(move |tx| store::open(tx, client)).await?;
        self.canceled.retain(|id| open.iter().any(|call| call.id == *id));
        for call in open {
            match call.stage {
                store::Stage::Waiting => self.start(call.id).await?,
                store::Stage::Sent { canceled: true, .. } => {
                    if self.canceled.insert(call.id) {
                        self.send(&ToClient::Cancel { call: call.id }).await?;
                    }
                }
                store::Stage::Sent { canceled: false, .. } => {}
            }
        }
        Ok(())
    }

    async fn start(&mut self, id: CallId) -> Result<()> {
        let (db, client, journal) = (&self.execution.0.db, self.client, self.journal);
        let work = db.read(move |tx| store::work(tx, id)).await?;
        let secrets = match self.reveal(&work.secrets) {
            Ok(secrets) => secrets,
            Err(e) => return self.execution.settle(client, id, Settled::NotStarted(format!("{e:#}"))).await,
        };
        // 先记再发：记了没发到，重连时看得出来，会重发；发了没记，就分不清有没有执行
        if let Some(seq) = db.write(move |tx| store::dispatch(tx, client, id, journal)).await? {
            self.send(&ToClient::Start { call: id, seq, cwd: work.cwd, secrets, operation: work.operation }).await?;
        }
        Ok(())
    }

    fn reveal(&self, names: &BTreeSet<String>) -> Result<BTreeMap<String, String>> {
        let secrets = self.execution.0.secrets.reveal(names)?;
        ensure!(serde_json::to_string(&secrets)?.len() <= MAX_SECRETS, "the secrets are too large");
        Ok(secrets)
    }

    async fn send(&mut self, message: &ToClient) -> Result<()> {
        self.send_raw(Message::text(serde_json::to_string(message)?)).await
    }

    async fn send_raw(&mut self, message: Message) -> Result<()> {
        Ok(timeout(SILENCE, self.tx.send(message)).await.context("sending timed out")??)
    }
}

/// 收的一方：存结局、留实时输出。
async fn handle(
    execution: &Execution,
    client: ClientId,
    rx: &mut SplitStream<WebSocket>,
    ack: &mpsc::UnboundedSender<CallId>,
) -> Result<()> {
    loop {
        match timeout(SILENCE, receive(rx)).await.context("the client went silent")?? {
            None => {}
            Some(ToServer::Hello { .. }) => bail!("a second hello"),
            Some(ToServer::Progress { call, from, to, text }) => show(execution, client, call, from, to, &text),
            Some(ToServer::Finished { call, outcome }) => {
                execution.settle(client, call, Settled::Finished(outcome)).await?;
                // 只排编号，每个结局一条连接里只报一次，所以排不长
                ack.send(call).context("the sender is gone")?;
            }
        }
    }
}

fn show(execution: &Execution, client: ClientId, call: CallId, from: u64, to: u64, text: &str) {
    const KEEP: usize = 64 << 10;
    // 移除客户端时先让它下线、再清它的输出；拿着锁看过在线才留，就不会留下没人清的
    let clients = execution.clients();
    if clients.get(&client).is_none_or(|slot| slot.online.is_none()) {
        return;
    }
    let mut live = execution.live();
    let l = live.entry(call).or_insert(Live { end: from, text: String::new() });
    // 接不上（断过线、取得慢）就从这段重新开始
    if l.end != from {
        l.text.clear();
    }
    l.text.push_str(text);
    l.end = to;
    let extra = l.text.len().saturating_sub(KEEP);
    l.text.drain(..l.text.ceil_char_boundary(extra));
}

/// 收一条；心跳为 None。
async fn receive(rx: &mut SplitStream<WebSocket>) -> Result<Option<ToServer>> {
    match rx.next().await.context("connection closed")?? {
        Message::Text(text) => Ok(Some(serde_json::from_str(&text).context("unreadable message")?)),
        Message::Ping(_) | Message::Pong(_) => Ok(None),
        Message::Close(_) => bail!("the client closed the connection"),
        Message::Binary(_) => bail!("unexpected binary message"),
    }
}
