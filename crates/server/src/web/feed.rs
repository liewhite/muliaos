//! 推给一个页面的事件：列表变了、在看的会话有了什么。一个页面只开一条连接。

use std::convert::Infallible;
use std::time::Duration;

use axum::response::sse;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep};

use super::ApiError;
use super::view::{self, Event, Grown, Running, Saved};
use crate::board::Board;
use crate::db::Db;
use crate::models::{Part, ToolCall};
use crate::sessions::{self, Changed, News, Progress, SessionError, SessionId, Sessions};
use crate::tools::shown_args;

/// 两次推送至少隔多久：生成得再快，也攒一攒。
const PACE: Duration = Duration::from_millis(80);
/// 多久看一次在跑的命令的输出。
const LOOK: Duration = Duration::from_secs(1);
/// 列表变了，两次之间至少隔多久说：页面每次都要整个重新取，agent 忙时库每秒变好几次。
const LISTS: Duration = Duration::from_secs(2);

pub type Sent = mpsc::Sender<Result<sse::Event, Infallible>>;

/// 在看的会话，连同已经推过什么。
struct Watched {
    id: SessionId,
    /// 下次从哪条起取
    from: i64,
    /// 推过的最后一条
    last: i64,
    /// 推过的各段：工具名、文字
    parts: Vec<Option<(Option<String>, String)>>,
    acting: Vec<(i64, usize, crate::tools::Running)>,
    outputs: Vec<Running>,
}

/// 该断开了：页面走了，或者读不出来。
struct Left;

/// 一直推到页面走了。`watch`：在看哪个会话，编号从几起的还没有。
pub async fn run(
    sessions: Sessions,
    board: Board,
    db: Db,
    mut commits: watch::Receiver<u64>,
    watch: Option<(SessionId, i64)>,
    page: Sent,
) {
    let mut news = sessions.news();
    let new = |(id, from)| Watched { id, from, last: 0, parts: Vec::new(), acting: Vec::new(), outputs: Vec::new() };
    let mut feed = Feed { sessions, board, db, page, watched: watch.map(new) };
    // 订阅之后先整个推一次，取快照到订阅之间的变化才不会漏
    let mut pending = Pending::all();
    let mut told = None::<Instant>;
    let mut look = interval(LOOK);
    look.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        while let Some(next) = news.try_recv().map_or_else(lagged, |news| Some(Heard::News(news))) {
            pending.add(next, feed.watched.as_ref().map(|w| w.id));
        }
        // 刚说过就先记着，下一次看输出时再说
        let held = pending.overview && told.is_some_and(|at| at.elapsed() < LISTS);
        if pending.overview && !held {
            told = Some(Instant::now());
        }
        let now = Pending { overview: pending.overview && !held, ..pending };
        pending = Pending { overview: held, ..Pending::default() };
        if feed.push(now).await.is_err() {
            return;
        }
        tokio::select! {
            next = news.recv() => match next {
                Ok(next) => pending.add(Heard::News(next), feed.watched.as_ref().map(|w| w.id)),
                Err(broadcast::error::RecvError::Lagged(_)) => pending = Pending::all(),
                Err(broadcast::error::RecvError::Closed) => return,
            },
            Ok(()) = commits.changed(), if !pending.overview => pending.overview = true,
            _ = look.tick() => if feed.outputs().await.is_err() { return },
            () = feed.page.closed() => return,
        }
        sleep(PACE).await;
    }
}

enum Heard {
    News(News),
    /// 落后太多，漏了一些
    Missed,
}

fn lagged(e: broadcast::error::TryRecvError) -> Option<Heard> {
    match e {
        broadcast::error::TryRecvError::Lagged(_) => Some(Heard::Missed),
        broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed => None,
    }
}

/// 还没推的变化。
#[derive(Default)]
struct Pending {
    overview: bool,
    saved: bool,
    live: bool,
}

impl Pending {
    fn all() -> Self {
        Self { overview: true, saved: true, live: true }
    }

    fn add(&mut self, heard: Heard, watched: Option<SessionId>) {
        match heard {
            Heard::Missed => *self = Self::all(),
            Heard::News(News { session, what }) => {
                let mine = Some(session) == watched;
                match what {
                    Changed::Saved => self.saved |= mine,
                    Changed::Live => self.live |= mine,
                }
            }
        }
    }
}

struct Feed {
    sessions: Sessions,
    board: Board,
    db: Db,
    page: Sent,
    watched: Option<Watched>,
}

impl Feed {
    async fn push(&mut self, Pending { overview, saved, live }: Pending) -> Result<(), Left> {
        if overview {
            self.send(None, &Event::Overview).await?;
        }
        let Some(watched) = &mut self.watched else { return Ok(()) };
        let event = if saved {
            match self.sessions.watch(watched.id, watched.from).await {
                Ok((snapshot, live)) => {
                    let (board, id) = (self.board.clone(), watched.id);
                    let issue = match self.db.read(move |tx| board.issue_of(tx, id)).await {
                        Ok(issue) => issue,
                        Err(e) => return self.broken(e).await,
                    };
                    watched.acting = acting(&snapshot);
                    watched.outputs.clear();
                    watched.last = snapshot.last;
                    let saved = Saved::new(snapshot, issue, watched.from, self.sessions.compact_above());
                    watched.from = saved.next;
                    if live.is_none() {
                        watched.parts.clear();
                    }
                    Event::Saved { saved, live: live.map(|live| watched.grown(live)) }
                }
                Err(SessionError::NoSuchSession) => return self.gone().await,
                Err(e) => return self.broken(e.into()).await,
            }
        } else if live {
            // 接在还没推的条目后面，或者已经收起了：那一步存下的通知马上就到，一起推
            match self.sessions.live(watched.id).filter(|live| live.after == watched.last) {
                Some(live) => Event::Live { live: watched.grown(live) },
                None => return Ok(()),
            }
        } else if overview {
            // 别处有了变化，可能是它被删了
            return match self.sessions.exists(watched.id).await {
                Ok(true) => Ok(()),
                Ok(false) => self.gone().await,
                Err(e) => self.broken(e).await,
            };
        } else {
            return Ok(());
        };
        let from = watched.from;
        self.send(Some(from), &event).await
    }

    async fn gone(&mut self) -> Result<(), Left> {
        self.watched = None;
        self.send(None, &Event::Gone).await
    }

    /// 说一声就断开。页面会重连，那时从头推。
    async fn broken(&mut self, e: anyhow::Error) -> Result<(), Left> {
        let error = ApiError::from(e).message;
        self.send(Some(0), &Event::Broken { error }).await?;
        Err(Left)
    }

    /// 在跑的命令有了新的输出就推。
    async fn outputs(&mut self) -> Result<(), Left> {
        let Some(watched) = &mut self.watched else { return Ok(()) };
        let recent = |(item, position, running): &(i64, usize, crate::tools::Running)| {
            let output = self.sessions.recent_output(running)?;
            Some(Running { item: *item, position: *position, output })
        };
        let outputs: Vec<_> = watched.acting.iter().filter_map(recent).collect();
        if outputs == watched.outputs {
            return Ok(());
        }
        watched.outputs = outputs.clone();
        self.send(None, &Event::Outputs { outputs }).await
    }

    /// `from` 作为事件编号：断线重连时浏览器会带回来，从那里接着推。
    async fn send(&self, from: Option<i64>, event: &Event) -> Result<(), Left> {
        let data = serde_json::to_string(event).expect("plain data always serializes");
        let event = sse::Event::default().data(data);
        let event = match from {
            Some(from) => event.id(from.to_string()),
            None => event,
        };
        self.page.send(Ok(event)).await.map_err(|_| Left)
    }
}

fn acting(snapshot: &sessions::Snapshot) -> Vec<(i64, usize, crate::tools::Running)> {
    let calls = snapshot.entries.iter().flat_map(|e| e.calls.iter().enumerate().map(|(i, call)| (e.id, i, call)));
    calls
        .filter_map(|(id, position, progress)| match progress {
            Progress::Acting { running } => Some((id, position, running.clone())),
            Progress::Waiting | Progress::Asking { .. } | Progress::Answered { .. } | Progress::Done { .. } => None,
        })
        .collect()
}

/// 页面看得到的：工具名和文字。
fn shown(part: Part) -> Option<(Option<String>, String)> {
    match part {
        Part::Text { text, .. } => Some((None, text)),
        Part::ToolCall(ToolCall { name, args, .. }) => {
            let args = shown_args(&name, args);
            Some((Some(name), args))
        }
        Part::Opaque { .. } => None,
    }
}

impl Watched {
    /// 和推过的比，只说变了的。
    fn grown(&mut self, sessions::Live { doing, retrying, .. }: sessions::Live) -> view::Live {
        let parts = match doing {
            sessions::Doing::Compacting => {
                self.parts.clear();
                return view::Live { doing: view::Doing::Compacting, retrying };
            }
            sessions::Doing::Replying { parts, .. } => parts,
        };
        let parts: Vec<_> = parts.into_iter().map(shown).collect();
        // 换了一条回复，或者重试从头说起：推过的哪一段没了，就叫页面把旧的都收掉
        let goes_on = |(i, sent): (usize, &Option<_>)| sent.is_none() || parts.get(i).is_some_and(Option::is_some);
        if !self.parts.iter().enumerate().all(goes_on) {
            self.parts.clear();
        }
        let restarted = self.parts.is_empty();
        let sent = std::mem::replace(&mut self.parts, parts.clone()).into_iter().chain(std::iter::repeat(None));
        let grown = parts.into_iter().zip(sent).enumerate().filter_map(|(index, (now, sent))| {
            let (call, text) = now.filter(|now| sent.as_ref() != Some(now))?;
            let rest = sent
                .filter(|(name, _)| *name == call)
                .and_then(|(_, old)| text.strip_prefix(old.as_str()).map(str::to_owned));
            let append = rest.is_some();
            Some(Grown { index, call, append, text: rest.unwrap_or(text) })
        });
        let grown = grown.collect();
        view::Live { doing: view::Doing::Replying { restarted, grown }, retrying }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Seal;

    fn text(text: &str) -> Part {
        Part::Text { text: text.into(), seal: None }
    }

    /// 推了什么：是否从头，以及各段的（第几段，接在后面，文字）。
    fn push(watched: &mut Watched, parts: Vec<Part>) -> (bool, Vec<(usize, bool, String)>) {
        let doing = sessions::Doing::Replying { model: "a:b".parse().unwrap(), parts };
        let view::Live { doing: view::Doing::Replying { restarted, grown }, .. } =
            watched.grown(sessions::Live { after: 0, doing, retrying: None })
        else {
            panic!("it is replying")
        };
        (restarted, grown.into_iter().map(|g| (g.index, g.append, g.text)).collect())
    }

    #[test]
    fn only_what_is_new_is_pushed() {
        let hidden = || Part::Opaque { seal: serde_json::from_value::<Seal>(serde_json::json!({})).unwrap() };
        let id = "00000000-0000-0000-0000-000000000000".parse().unwrap();
        let w = &mut Watched { id, from: 0, last: 0, parts: vec![], acting: vec![], outputs: vec![] };
        assert_eq!(push(w, vec![hidden(), text("一")]), (true, vec![(1, false, "一".into())]));
        assert_eq!(
            push(w, vec![hidden(), text("一二"), text("三")]),
            (false, vec![(1, true, "二".into()), (2, false, "三".into())])
        );
        assert_eq!(push(w, vec![hidden(), text("一二"), text("三")]), (false, vec![]));
        // 同样多段，但原来是正文的地方成了思考
        assert!(push(w, vec![text("新"), hidden(), text("的")]).0);
    }
}
