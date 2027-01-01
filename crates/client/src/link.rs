//! 到服务端的连接：断了就重连，一直到客户端退出。

use std::collections::HashSet;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use muliao_protocol::{MAX_MESSAGE, Machine, PING, SILENCE, ToClient, ToServer};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::{interval, sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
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
        let welcomed = Notify::new();
        let connection = async {
            let (tx, rx) = connect(config).await?.split();
            // 收和发各走各的，收永远不等发：两边都在发大消息、又都不收，就会互相卡死
            tokio::select! {
                end = send(tx, runner.hello(machine.clone()), runner, &welcomed) => end,
                end = receive(rx, runner, &welcomed, &mut wait) => end,
            }
        };
        let Err(e) = connection.await;
        tracing::warn!("disconnected: {e:#}; retrying in {wait:?}");
        sleep(wait).await;
        wait = (wait * 2).min(RETRY_MAX);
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

async fn send(
    mut tx: SplitSink<Socket, Message>,
    hello: ToServer,
    runner: &Runner,
    welcomed: &Notify,
) -> Result<Infallible> {
    send_one(&mut tx, encode(&hello)?).await?;
    welcomed.notified().await;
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

async fn send_one(tx: &mut SplitSink<Socket, Message>, message: Message) -> Result<()> {
    Ok(timeout(SILENCE, tx.send(message)).await.context("sending timed out")??)
}

/// 被接纳后把 `wait` 恢复成最短。
async fn receive(
    mut rx: SplitStream<Socket>,
    runner: &Arc<Runner>,
    welcomed: &Notify,
    wait: &mut Duration,
) -> Result<Infallible> {
    let mut accepted = false;
    loop {
        let message = timeout(SILENCE, rx.next()).await.context("the server went silent")?;
        let text = match message.context("the server closed the connection")?? {
            Message::Text(text) => text,
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(frame) => bail!("the server closed the connection: {frame:?}"),
            Message::Binary(_) | Message::Frame(_) => bail!("unexpected binary message"),
        };
        match (serde_json::from_str(&text).context("unreadable message from the server")?, accepted) {
            (ToClient::Welcome { epoch }, false) => {
                runner.accept(epoch)?;
                accepted = true;
                *wait = RETRY_FIRST;
                welcomed.notify_one();
                tracing::info!("connected");
            }
            (ToClient::Start { call, seq, cwd, secrets, operation }, true) => {
                runner.start(call, seq, cwd, secrets, operation)
            }
            (ToClient::Cancel { call }, true) => runner.cancel(call),
            (ToClient::Ack { call }, true) => runner.forget(call),
            (message, _) => bail!("the server sent {message:?} out of order"),
        }
    }
}

fn encode(message: &ToServer) -> Result<Message> {
    Ok(Message::text(serde_json::to_string(message)?))
}
