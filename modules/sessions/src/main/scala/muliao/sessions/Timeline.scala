package muliao.sessions

import muliao.contract.*
import muliao.models.llm.{ReplyPart, ShownPart}
import muliao.sessions.store.UploadRow

/** 时间线投影：界面的会话页与 `session_read` 共用。纯函数。 */
object Timeline:

  /** 一次调用怎么展示：按工具名与参数原文（JSON）。 */
  type Shows = (tool: String, args: String) => Display

  def file(u: UploadRow): FileView = FileView(u.id, u.name, u.mediaType, u.size)

  def result(r: CallResult): ResultView =
    ResultView(r.text, r.content.collect { case StoredPart.Image(m, s) => ImageRef(m, s) }.toList, r.isError)

  /** 挂起的调用在等谁：等用户的（提问、批准）与等 thread 的在类型上分开。 */
  def pending(p: Pause): PendingView = p match
    case Pause.AskUser(qs) =>
      PendingView.User(UserAsk.Question(qs.map(q => QuestionView(q.question, q.header, q.options.map(o => OptionView(o.label, o.description)), q.multiSelect))))
    case Pause.Approval(summary, _)   => PendingView.User(UserAsk.Approval(summary))
    case Pause.Secret(k, d, s, r)     => PendingView.User(UserAsk.Secret(k, d, s, r))
    case Pause.AwaitThread(_, th, ag) => PendingView.Agent(th, ag)

  /** 调用走到哪一步。`authorizing`：在等 passkey 授权的调用（执行中、命令还没开始）。 */
  def phase(s: CallStatus, id: CallId, authorizing: Set[CallId]): CallPhase = s match
    case CallStatus.Pending                       => CallPhase.Queued
    case CallStatus.Running(t) if authorizing(id) => CallPhase.Authorizing(t)
    case CallStatus.Running(t)                    => CallPhase.Running(t)
    case CallStatus.Suspended(p, t)               => CallPhase.Suspended(pending(p), t)
    case CallStatus.Approved(_, always, t)        => CallPhase.Approved(always, t)
    case CallStatus.Done(r, started, finished)    => CallPhase.Done(result(r), started, finished)

  def call(c: Call, display: Timeline.Shows, authorizing: Set[CallId]): CallView =
    CallView(c.callId, c.name, c.args, display(c.name, c.args), phase(c.status, c.callId, authorizing))

  /** 一段回复。工具调用有记录时带上它的阶段；还没存下的（正在生成）是模型还在写参数。 */
  def part(p: ShownPart, calls: Map[CallId, Call], display: Timeline.Shows, authorizing: Set[CallId]): PartView = p match
    case ReplyPart.Text(t, _) => PartView.Text(t)
    case ReplyPart.ToolCall(id, name, args, _) =>
      val cid = CallId.wrap(id)
      PartView.Call(calls.get(cid).fold(CallView(cid, name, args, display(name, args), CallPhase.Writing))(call(_, display, authorizing)))

  /** 正在生成的回复的一段（还没有调用记录）。 */
  def live(p: ShownPart, display: Timeline.Shows): PartView = part(p, Map.empty, display, Set.empty)

  def usage(u: muliao.models.llm.Usage): UsageView = UsageView(u.input, u.output, u.cacheRead, u.cacheWrite)

  def items(entries: List[Entry], calls: Map[Long, List[Call]], uploads: Map[FileId, UploadRow], display: Timeline.Shows, authorizing: Set[CallId]): List[TimelineItem] =
    entries.map { e =>
      val view = e.body match
        case EntryBody.Context(t) => EntryView.Context(t)
        case EntryBody.Mail(l) =>
          EntryView.Letter(l.source.view, l.text, l.files.toList.flatMap(uploads.get).map(file), l.checkIn)
        case EntryBody.Reply(parts, model, u, _, interrupted) =>
          val byId = calls.getOrElse(e.id, Nil).map(c => c.callId -> c).toMap
          EntryView.Reply(ShownPart.of(parts).toList.map(part(_, byId, display, authorizing)), model, usage(u), interrupted)
        case EntryBody.Compaction(s, _) => EntryView.Compaction(s)
        case EntryBody.Notice(k, t)     => EntryView.Notice(k, t)
      TimelineItem(e.id, e.run.map(_.value), e.startedAt, e.finishedAt, view)
    }
