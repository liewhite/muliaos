//! 到服务端的连接：断了就重连，一直到客户端退出。

use std::collections::HashSet;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use muliao_protocol::{MAX_MESSAGE, Machine, PING, Reply, SILENCE, ToClient};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::TcpStream;
use tokio::time::{interval, sleep, timeout};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};

use crate::Config;
use crate::runner::Runner;

const CONNECT: Duration = Duration::from_secs(20);
const RETRY_FIRST: Duration = Duration::from_millis(500);
const RETRY_MAX: Duration = Duration::from_secs(30);
/// 多久取一次实时输出
const PROGRESS: Duration = Duration::from_millis(200);

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// 保持连接，不返回。
pub async fn keep(config: &Config, runner: &Arc<Runner>, machine: &Machine) {
    let mut wait = RETRY_FIRST;
    loop {
        let connection = async {
            let mut socket = connect(config).await?;
            shake_hands(&mut socket, runner, machine).await?;
            tracing::info!("connected");
            wait = RETRY_FIRST;
            let (tx, rx) = socket.split();
            // 收和发各走各的，收永远不等发：两边都在发大消息、又都不收，就会互相卡死
            tokio::select! {
                end = send(tx, runner) => end,
                end = receive(rx, runner) => end,
            }
        };
        let end: Result<Infallible> = connection.await;
        let Err(e) = end;
        tracing::warn!("disconnected: {e:#}; retrying in {wait:?}");
        sleep(wait).await;
        wait = (wait * 2).min(RETRY_MAX);
    }
}

async fn shake_hands(socket: &mut Socket, runner: &Runner, machine: &Machine) -> Result<()> {
    send_one(socket, encode(&runner.hello(machine.clone()))?).await?;
    match receive_one(socket).await? {
        Reply::Welcome { epoch } => runner.accept(epoch),
        Reply::Refused { message } => bail!("the server refused: {message}"),
    }
}

async fn connect(config: &Config) -> Result<Socket> {
    let mut request = config.endpoint().into_client_request()?;
    let mut token = HeaderValue::from_str(&format!("Bearer {}", config.token))?;
    token.set_sensitive(true);
    request.headers_mut().insert("authorization", token);
    let limits = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let connecting = connect_async_with_config(request, Some(limits), false);
    let (socket, _) = timeout(CONNECT, connecting).await.context("connecting timed out")??;
    Ok(socket)
}

async fn send(mut tx: SplitSink<Socket, Message>, runner: &Runner) -> Result<Infallible> {
    runner.rewind();
    let mut reported = HashSet::new();
    let (mut ping, mut show) = (interval(PING), interval(PROGRESS));
    loop {
        while let Some(outcome) = runner.outcome(&mut reported) {
            send_one(&mut tx, encode(&outcome)?).await?;
        }
        tokio::select! {
            () = runner.finished() => {}
            _ = show.tick() => for progress in runner.progress() {
                send_one(&mut tx, encode(&progress)?).await?;
            },
            _ = ping.tick() => send_one(&mut tx, Message::Ping(Default::default())).await?,
        }
    }
}

async fn receive(mut rx: SplitStream<Socket>, runner: &Arc<Runner>) -> Result<Infallible> {
    loop {
        match receive_one(&mut rx).await? {
            ToClient::Start { call, seq, cwd, secrets, operation } => runner.start(call, seq, cwd, secrets, operation),
            ToClient::Cancel { call } => runner.cancel(call),
            ToClient::Ack { call } => runner.forget(call),
        }
    }
}

async fn send_one(tx: &mut (impl Sink<Message, Error = Error> + Unpin), message: Message) -> Result<()> {
    Ok(timeout(SILENCE, tx.send(message)).await.context("sending timed out")??)
}

/// 下一条，心跳跳过。
async fn receive_one<T: DeserializeOwned>(rx: &mut (impl Stream<Item = Result<Message, Error>> + Unpin)) -> Result<T> {
    loop {
        let message = timeout(SILENCE, rx.next()).await.context("the server went silent")?;
        match message.context("the server closed the connection")?? {
            Message::Text(text) => return serde_json::from_str(&text).context("unreadable message from the server"),
            Message::Ping(_) | Message::Pong(_) => {}
            Message::Close(frame) => bail!("the server closed the connection: {frame:?}"),
            Message::Binary(_) | Message::Frame(_) => bail!("unexpected binary message"),
        }
    }
}

fn encode(message: &impl Serialize) -> Result<Message> {
    Ok(Message::text(serde_json::to_string(message)?))
}
