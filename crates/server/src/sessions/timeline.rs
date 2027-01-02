//! 从时间线推出下一步做什么、给模型看什么。纯函数。

use super::store::{Situation, Stored};
use super::{Body, End, Entry, Mail, Progress, Reply, Source};
use crate::files::{File, Pictures};
use crate::models::{Message, Part, Stop, ToolCall, UserPart};
use crate::tools::{Order, Output};

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// 没事做
    Rest,
    /// 开始一次运行
    Begin,
    /// 执行没做完的工具调用
    Call,
    /// 请求模型
    Ask,
    /// 没在运行，只压缩
    Compact,
    /// 上级停了，它也停下
    Stop,
}

pub fn next(Situation { state, open_calls, asking, queued, compact, stopping }: &Situation) -> Step {
    if *stopping {
        return Step::Stop;
    }
    match state {
        Stored::Idle if *queued => Step::Begin,
        Stored::Idle if *compact => Step::Compact,
        // 失败了等人：重试或来了新消息，会先把状态改回去
        Stored::Idle | Stored::Failed(_) => Step::Rest,
        Stored::Running if *open_calls => Step::Call,
        // 等答复
        Stored::Running if *asking => Step::Rest,
        Stored::Running => Step::Ask,
    }
}

/// 一条回复里的工具调用。
pub fn calls(reply: &Reply) -> impl Iterator<Item = &ToolCall> {
    reply.turn.parts.iter().filter_map(|part| match part {
        Part::ToolCall(call) => Some(call),
        Part::Text { .. } | Part::Opaque { .. } => None,
    })
}

/// 刚收到的回复里，各个工具调用从哪一步开始。只有模型停在「要调工具」时，参数才是完整的。
pub fn first_progress(reply: &Reply) -> Vec<Progress> {
    let begin = match &reply.end {
        End::Model { stop: Stop::ToolUse, .. } => Progress::Waiting,
        End::Model { stop: Stop::Finished | Stop::Cut(_), .. } | End::Halted => Progress::Done {
            output: Output::interrupted("[没有执行：这条回复没有写完就断了，参数可能不完整。需要的话重新调用。]"),
        },
    };
    calls(reply).map(|_| begin.clone()).collect()
}

/// 一个没做完的工具调用。
#[derive(Debug, Clone, PartialEq)]
pub struct Open {
    pub entry: i64,
    pub position: usize,
    pub call: ToolCall,
    pub progress: Progress,
}

/// 接下来可以一起做的调用：最前面没做完的那个，它能并行的话再加上紧接着的、也能并行的。在等答复的做不了，
/// 它要讲先后的话，后面的也得等。
/// 没做完的只会在最近一条回复里：都做完了才会再请求模型。
pub fn next_calls(visible: &[Entry], order: impl Fn(&str) -> Order) -> Vec<Open> {
    let mut open = visible.iter().flat_map(|entry| match &entry.body {
        Body::Reply(reply) => open_calls(entry, reply),
        Body::Context { .. } | Body::Mail(_) | Body::Summary { .. } | Body::Notice { .. } => Vec::new(),
    });
    let Some(first) = open.next() else { return Vec::new() };
    let concurrent = |open: &Open| order(&open.call.name) == Order::Concurrent;
    let together = if concurrent(&first) { open.take_while(concurrent).collect() } else { Vec::new() };
    let batch = std::iter::once(first).chain(together);
    batch.filter(|open| !matches!(open.progress, Progress::Asking { .. })).collect()
}

fn open_calls(entry: &Entry, reply: &Reply) -> Vec<Open> {
    let calls = calls(reply).zip(&entry.calls).enumerate();
    let open = calls.filter(|(_, (_, progress))| progress.open() > 0);
    open.map(|(position, (call, progress))| Open {
        entry: entry.id,
        position,
        call: call.clone(),
        progress: progress.clone(),
    })
    .collect()
}

/// 给模型看的图片。
pub fn pictures(visible: &[Entry]) -> impl Iterator<Item = &File> {
    visible.iter().flat_map(|entry| {
        let mail = match &entry.body {
            Body::Mail(Mail { attachments, .. }) => attachments.as_slice(),
            Body::Context { .. } | Body::Reply(_) | Body::Summary { .. } | Body::Notice { .. } => &[],
        };
        let results = entry.calls.iter().flat_map(|progress| match progress {
            Progress::Done { output } => output.pictures.as_slice(),
            Progress::Waiting | Progress::Asking { .. } | Progress::Answered { .. } | Progress::Acting { .. } => &[],
        });
        mail.iter().filter(|f| f.is_image()).chain(results)
    })
}

/// 给模型的消息。时间线只在末尾加，所以同一段时间线得到的总是同样的开头。`ready`：处理好的 [`pictures`]。
pub fn messages(visible: &[Entry], ready: &Pictures) -> Vec<Message> {
    let see = |file: &File| ready.get(&file.hash).filter(|p| !p.is_empty()).cloned();
    let mut messages = Vec::new();
    for Entry { body, calls: progress, .. } in visible {
        match body {
            Body::Reply(reply) => {
                messages.push(Message::Assistant(reply.turn.clone()));
                let results = calls(reply).zip(progress).filter_map(|(call, progress)| match progress {
                    Progress::Done { output: Output { text, ending, pictures, .. } } => Some(UserPart::ToolResult {
                        call: call.id.clone(),
                        text: text.clone(),
                        is_error: ending.is_error(),
                        pictures: pictures.iter().filter_map(see).collect(),
                    }),
                    Progress::Waiting
                    | Progress::Asking { .. }
                    | Progress::Answered { .. }
                    | Progress::Acting { .. } => None,
                });
                say(&mut messages, results);
            }
            Body::Context { text } | Body::Summary { text, .. } => {
                say(&mut messages, [UserPart::Text(text.clone())]);
            }
            Body::Mail(Mail { source, text, attachments }) => {
                let text = match source {
                    Source::User => text.clone(),
                    Source::Other { label, .. } => format!("[来自{label}]\n{text}"),
                };
                let files = attachments.iter().flat_map(|file| {
                    let picture = Some(file).filter(|f| f.is_image()).and_then(see);
                    std::iter::once(UserPart::Text(attached(file, picture.is_some())))
                        .chain(picture.map(UserPart::Picture))
                });
                say(&mut messages, std::iter::once(UserPart::Text(text)).chain(files));
            }
            Body::Notice { text } => say(&mut messages, [UserPart::Text(format!("[平台] {text}"))]),
        }
    }
    messages
}

/// 附件怎么说给模型。
fn attached(File { hash, name, size, mime }: &File, seen: bool) -> String {
    let what = if seen { "图片如下" } else { "要看内容先用 save_attachment 存进工作目录" };
    format!("[附件「{name}」，{mime}，{size} 字节，编号 {hash}；{what}]")
}

/// 接在用户这一方的最后一条里；没有就另起一条。
fn say(messages: &mut Vec<Message>, parts: impl IntoIterator<Item = UserPart>) {
    let mut parts = parts.into_iter().peekable();
    if parts.peek().is_none() {
        return;
    }
    match messages.last_mut() {
        Some(Message::User(last)) => last.extend(parts),
        Some(Message::Assistant(_)) | None => messages.push(Message::User(parts.collect())),
    }
}

/// 上下文是不是超了、该压缩。压缩后要先走两步再说，免得摘要本身就很长时压个没完。
/// 图片太多时不看 token：各服务商限制的是请求的大小和张数。
pub fn should_compact(visible: &[Entry], ready: &Pictures, above: u64) -> bool {
    if too_many_pictures(visible, ready, 1.0) {
        return true;
    }
    let sizes: Vec<u64> = visible
        .iter()
        .filter_map(|e| match &e.body {
            Body::Reply(Reply { end: End::Model { usage, .. }, .. }) => Some(usage.input + usage.output),
            Body::Reply(Reply { end: End::Halted, .. })
            | Body::Context { .. }
            | Body::Mail(_)
            | Body::Summary { .. }
            | Body::Notice { .. } => None,
        })
        .collect();
    sizes.len() >= 2 && sizes.last().is_some_and(|size| *size > above)
}

fn too_many_pictures(visible: &[Entry], ready: &Pictures, times: f64) -> bool {
    let seen = || pictures(visible).filter_map(|f| ready.get(&f.hash)).flat_map(|p| p.iter());
    let size: usize = seen().map(|p| p.base64.len()).sum();
    seen().count() as f64 > MOST_PICTURES as f64 * times || size as f64 > MOST_PICTURE_BYTES as f64 * times
}

/// 压缩那次请求用的图片。一次进来太多，连压缩的请求都装不下的，就一张也不带。
pub fn affordable(visible: &[Entry], ready: Pictures) -> Option<Pictures> {
    (!too_many_pictures(visible, &ready, 1.2)).then_some(ready)
}

/// 一次请求 Anthropic 最多收 100 张图、32 MB；压缩那次请求还要带着它们，所以早些压。
const MOST_PICTURES: usize = 80;
const MOST_PICTURE_BYTES: usize = 20 << 20;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Turn, Usage};
    use crate::tools::Ending;

    fn entry(body: Body, calls: Vec<Progress>) -> Entry {
        Entry { id: 0, at: 0, body, calls }
    }

    fn user(text: &str) -> Entry {
        entry(Body::Mail(Mail::user(text)), vec![])
    }

    fn reply(calls: &[&str], stop: Stop, input: u64) -> Reply {
        let call = |id: &&str| {
            Part::ToolCall(ToolCall { id: id.to_string(), name: "t".into(), args: "{}".into(), seal: None })
        };
        let parts = calls.iter().map(call).collect();
        let usage = Usage { input, ..Usage::default() };
        Reply { turn: Turn { parts, sealed: None }, model: "p:m".parse().unwrap(), end: End::Model { stop, usage } }
    }

    #[test]
    fn decides_the_next_step() {
        let step = |state, open_calls, queued| {
            next(&Situation { state, open_calls, asking: false, queued, compact: false, stopping: false })
        };
        let failed = || Stored::Failed("e".into());
        assert_eq!(step(Stored::Idle, false, false), Step::Rest);
        assert_eq!(step(Stored::Idle, false, true), Step::Begin);
        assert_eq!(step(failed(), true, false), Step::Rest, "only a retry or new mail continues");
        assert_eq!(step(failed(), true, true), Step::Rest, "it could not even begin");
        assert_eq!(step(Stored::Running, true, true), Step::Call);
        assert_eq!(step(Stored::Running, false, false), Step::Ask);
    }

    #[test]
    fn results_directly_follow_their_calls() {
        let done = |text: &str| Progress::Done { output: Output::ok(text) };
        let visible = [
            user("q"),
            entry(Body::Reply(reply(&["a", "b"], Stop::ToolUse, 1)), vec![done("1"), done("2")]),
            user("meanwhile"),
            entry(Body::Notice { text: "n".into() }, vec![]),
        ];
        let messages = messages(&visible, &Pictures::new());
        assert_eq!(messages.len(), 3);
        let Message::User(last) = &messages[2] else { panic!("{messages:?}") };
        let result = |call: &str, text: &str| UserPart::ToolResult {
            call: call.into(),
            text: text.into(),
            is_error: false,
            pictures: vec![],
        };
        let text = |t: &str| UserPart::Text(t.into());
        assert_eq!(*last, [result("a", "1"), result("b", "2"), text("meanwhile"), text("[平台] n")]);
    }

    #[test]
    fn calls_of_an_unfinished_reply_never_run() {
        assert_eq!(first_progress(&reply(&["a"], Stop::ToolUse, 1)), [Progress::Waiting]);
        for stop in [Stop::Cut("max_tokens".into()), Stop::Finished] {
            let progress = first_progress(&reply(&["a", "b"], stop, 1));
            assert!(
                progress.len() == 2
                    && progress
                        .iter()
                        .all(|p| matches!(p, Progress::Done { output } if output.ending == Ending::Interrupted))
            );
        }
    }

    #[test]
    fn only_neighbours_run_together() {
        let order = |name: &str| if name == "t" { Order::Concurrent } else { Order::InTurn };
        let mut said = reply(&["a", "b", "c", "d"], Stop::ToolUse, 1);
        let Part::ToolCall(third) = &mut said.turn.parts[2] else { unreachable!() };
        third.name = "edit".into();
        let done = || Progress::Done { output: Output::ok("") };
        let batch = |progress: [Progress; 4]| -> Vec<usize> {
            let visible = [entry(Body::Reply(said.clone()), progress.to_vec())];
            next_calls(&visible, order).iter().map(|open| open.position).collect()
        };
        use Progress::Waiting;
        assert_eq!(batch([Waiting, Waiting, Waiting, Waiting]), [0, 1]);
        assert_eq!(batch([done(), done(), Waiting, Waiting]), [2]);
        assert_eq!(batch([done(), done(), done(), Waiting]), [3]);
        assert!(batch([done(), done(), done(), done()]).is_empty());
    }

    #[test]
    fn compacts_only_after_some_progress() {
        let said = |input| entry(Body::Reply(reply(&[], Stop::Finished, input)), vec![]);
        assert!(!should_compact(&[said(100)], &Pictures::new(), 10));
        assert!(should_compact(&[said(1), said(100)], &Pictures::new(), 10));
        assert!(!should_compact(&[said(100), said(10)], &Pictures::new(), 10));
    }
}
