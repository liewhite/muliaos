package muliao.contract

import sttp.model.StatusCode
import sttp.tapir.*
import sttp.tapir.json.zio.*
import zio.json.*

// ---- 状态与种类 ----

/** 会话的工作状态：[[SessionStatus]] 的粗分。会话列表、看板、触发器防重叠、thread 列表都用它。 */
enum WorkState(val label: String) extends Labeled:
  case Running extends WorkState("running")
  case Waiting extends WorkState("waiting")
  case Idle    extends WorkState("idle")

  /** 给人看的说法。 */
  def text: String = this match
    case Running => "运行中"
    case Waiting => "等待中"
    case Idle    => "空闲"

object WorkState extends Labels[WorkState]("工作状态", WorkState.values)

/** 运行的状态（库里存的标签；会话领域读成带数据的 RunStatus）。 */
enum RunState(val label: String) extends Labeled:
  case Running   extends RunState("running")
  /** 有工具调用挂起（等用户回答、批准，或等别的 agent 回答） */
  case Suspended extends RunState("suspended")
  case Finished  extends RunState("finished")
  /** 最终失败，可重试 */
  case Failed    extends RunState("failed")
  case Stopped   extends RunState("stopped")

  /** 还没结束（运行中或挂起）。 */
  def active: Boolean = this match
    case Running | Suspended          => true
    case Finished | Failed | Stopped  => false

object RunState extends Labels[RunState]("运行状态", RunState.values):
  val activeOnes: List[RunState] = values.toList.filter(_.active)

/** 工具调用的状态（库里存的标签；会话领域读成带数据的 CallStatus，界面看到的是 [[CallPhase]]）。 */
enum CallState(val label: String) extends Labeled:
  /** 还没开始 */
  case Pending   extends CallState("pending")
  case Running   extends CallState("running")
  /** 挂起：等用户回答、批准，或等别的 agent 回答 */
  case Suspended extends CallState("suspended")
  /** 用户批准了，等接着执行 */
  case Approved  extends CallState("approved")
  /** 用户批准了并选了以后不再问，等接着执行 */
  case ApprovedAlways extends CallState("approved-always")
  case Done      extends CallState("done")

object CallState extends Labels[CallState]("调用状态", CallState.values)

/** 会话来源的种类（谁开的）。 */
enum OriginKind(val label: String) extends Labeled:
  /** 用户在界面上新建 */
  case User    extends OriginKind("user")
  case Trigger extends OriginKind("trigger")
  /** 某 agent 处理某 issue 的专属会话 */
  case Issue   extends OriginKind("issue")
  /** 曾处理某 issue、已换成新会话接手的会话 */
  case ReplacedIssue extends OriginKind("replaced_issue")
  /** 委派开出的 thread */
  case Thread  extends OriginKind("thread")

object OriginKind extends Labels[OriginKind]("会话来源", OriginKind.values)

/** 会话的来源：谁开的。JSON 里 `kind` 是分支名。库里按种类、引用、发起会话三列存（见 sessions 的 SessionInfo）。 */
@jsonDiscriminator("kind")
enum Origin derives JsonCodec:
  /** 用户在界面上新建 */
  case User
  case Trigger(name: TriggerName)
  /** 某 agent 处理某 issue 的专属会话（每个 issue + agent 一个）：issue 的动态投到这里 */
  case Issue(id: IssueId)
  /** 曾处理某 issue、已换成新会话接手的会话（换下时由 [[Issue]] 改成这个）：issue 的动态不再投进来，用户仍能续写 */
  case ReplacedIssue(id: IssueId)
  /** 委派开出的 thread：挂在发起会话下（发起会话删了就是 None），同名续聊 */
  case Thread(parent: Option[SessionId], name: ThreadName)

  def kind: OriginKind = this match
    case User             => OriginKind.User
    case Trigger(_)       => OriginKind.Trigger
    case Issue(_)         => OriginKind.Issue
    case ReplacedIssue(_) => OriginKind.ReplacedIssue
    case Thread(_, _)     => OriginKind.Thread

object Origin:
  given Schema[Origin] =
    import Tagged.config
    Schema.derived

/** 界面怎么展示一次工具调用：种类由工具声明，要用到的参数（命令、路径、委派对象）由后端从参数里取好，前端不按字段名去挖。
  * 参数还没生成完或解不开时是 [[Plain]]。JSON 里 `kind` 是分支名。
  */
@jsonDiscriminator("kind")
enum Display derives JsonCodec:
  /** 原文 */
  case Plain
  /** 终端输出；`command` 没有时（skill 脚本）参数按字段显示 */
  case Terminal(command: Option[String])
  /** 带行号的文件内容 */
  case Code(path: Option[String])
  /** 改动对比 */
  case Diff(path: Option[String])
  /** 一段 JSON（列表、详情） */
  case JsonData
  /** Markdown 文本 */
  case Markdown
  /** 发给用户的文件：结果是附件的 JSON（id、name、mediaType、size），界面显示成附件 */
  case SharedFile
  /** 问用户的选择题（待回答时显示成表单） */
  case Question
  /** 交给别的 agent 的 thread：界面据此对上开出的 thread 会话 */
  case Delegate(agent: AgentName, thread: ThreadName)

object Display:
  given Schema[Display] =
    given sttp.tapir.generic.Configuration = sttp.tapir.generic.Configuration.default.withDiscriminator("kind")
    Schema.derived

// ---- 会话列表 ----

/** 会话列表里的一行。 */
final case class SessionSummary(
    id: SessionId,
    agent: AgentId,
    agentName: String,
    title: String,
    origin: Origin,
    state: WorkState,
    unread: Boolean,
    createdAt: Long,
    updatedAt: Long,
    /** 建会话时指定的模型 `<服务商>:<模型名>`；没指定（跟 agent 配置走）为空 */
    model: Option[String] = None
) derives JsonCodec, Schema

/** 一页会话；`next` 是取下一页时的 `before`。运行中、等待中的总在第一页最前。 */
final case class SessionPage(items: List[SessionSummary], next: Option[Long]) derives JsonCodec, Schema

final case class FileView(id: FileId, name: String, mediaType: String, size: Long) derives JsonCodec, Schema

/** `model`：这个会话用的模型 `<服务商>:<模型名>`，建好后不变；不给就跟 agent 配置走。 */
final case class NewSession(agent: AgentId, text: String, files: List[FileId] = Nil, model: Option[String] = None) derives JsonCodec, Schema

final case class MessageIn(text: String, files: List[FileId] = Nil) derives JsonCodec, Schema

final case class Created(id: SessionId) derives JsonCodec, Schema

// ---- 时间线 ----

/** 工具结果里的图片：`sha256` 用 `/api/blobs/{sha256}` 取。 */
final case class ImageRef(mediaType: String, sha256: String) derives JsonCodec, Schema

final case class ResultView(text: String, images: List[ImageRef], isError: Boolean) derives JsonCodec, Schema

final case class OptionView(label: String, description: String) derives JsonCodec, Schema

final case class QuestionView(question: String, header: String, options: List[OptionView], multiSelect: Boolean) derives JsonCodec, Schema

/** 挂起的调用在等用户做的事。JSON 里 `kind` 是分支名。 */
@jsonDiscriminator("kind")
enum UserAsk derives JsonCodec:
  /** 回答选择题 */
  case Question(questions: List[QuestionView])
  /** 批准 */
  case Approval(summary: String)
  /** 填写一个 secret 的值（`request_secret`，#2803）：`key` 与 agent 写的 `description`，明文能交给谁 `scope`，`replaces`：已有同名的，填了就替换它的值。
    * 值经答复接口直接存进 vault，不进会话记录。
    */
  case Secret(key: String, description: String, scope: RevealScope, replaces: Boolean)

object UserAsk:
  given Schema[UserAsk] =
    import Tagged.config
    Schema.derived

/** 挂起的调用在等谁。JSON 里 `kind` 是分支名。 */
@jsonDiscriminator("kind")
enum PendingView derives JsonCodec:
  /** 等用户回答或批准 */
  case User(ask: UserAsk)
  /** 等别的 agent 的 thread 回答 */
  case Agent(thread: ThreadName, agent: AgentName)

object PendingView:
  given Schema[PendingView] =
    import Tagged.config
    Schema.derived

/** 一次工具调用走到哪一步：后端按调用记录、vault 里在等授权的请求算好，界面照着画。JSON 里 `kind` 是分支名。 */
@jsonDiscriminator("kind")
enum CallPhase derives JsonCodec:
  /** 模型还在写参数（正在生成的回复里，还没存下） */
  case Writing
  /** 参数写完了，排着等执行（同一回复里前面的调用还在跑） */
  case Queued
  case Running(startedAt: Long)
  /** 执行到一半，在等用户用 passkey 授权 secret（命令还没开始） */
  case Authorizing(startedAt: Long)
  /** 挂起：等用户回答、批准，或等别的 agent 的 thread 回答 */
  case Suspended(on: PendingView, startedAt: Long)
  /** 用户批准了，等接着执行；`always`：以后同样的调用不再问 */
  case Approved(always: Boolean, startedAt: Long)
  /** 有了结果；没开始就收尾的（被打断、跳过）没有开始时间 */
  case Done(result: ResultView, startedAt: Option[Long], finishedAt: Long)

  /** 开始执行的时间（还没开始、没开始就收尾的没有）。 */
  def started: Option[Long] = this match
    case Writing | Queued       => None
    case Running(t)             => Some(t)
    case Authorizing(t)         => Some(t)
    case Suspended(_, t)        => Some(t)
    case Approved(_, t)         => Some(t)
    case Done(_, t, _)          => t

  def finished: Option[Long] = this match
    case Done(_, _, t) => Some(t)
    case _             => None

  def outcome: Option[ResultView] = this match
    case Done(r, _, _) => Some(r)
    case _             => None

object CallPhase:
  given Schema[CallPhase] =
    import Tagged.config
    Schema.derived

/** 一次工具调用。 */
final case class CallView(id: CallId, name: String, args: String, display: Display, phase: CallPhase) derives JsonCodec, Schema

/** JSON 里 `kind` 是分支名的 ADT 的 tapir 描述（与 zio-json 的 `@jsonDiscriminator("kind")` 一致）。 */
private object Tagged:
  given config: sttp.tapir.generic.Configuration = sttp.tapir.generic.Configuration.default.withDiscriminator("kind")

/** 回复的一段。 */
@jsonDiscriminator("kind")
enum PartView derives JsonCodec:
  case Text(text: String)
  case Call(call: CallView)

object PartView:
  given Schema[PartView] =
    import Tagged.config
    Schema.derived

final case class UsageView(input: Long, output: Long, cacheRead: Long, cacheWrite: Long) derives JsonCodec, Schema

/** 平台事件的种类。写法存在库里的来信中，不能改（改了旧来信解不出来）。 */
enum EventKind(val label: String) extends Labeled:
  /** 约的唤醒到点 */
  case Wake       extends EventKind("wake")
  /** 异步工作的心跳检查 */
  case CheckIn    extends EventKind("check-in")
  /** 后台任务结束 */
  case Job        extends EventKind("job")
  /** 委派回报 */
  case Delegation extends EventKind("delegation")

object EventKind extends Labels[EventKind]("事件种类", EventKind.values)

/** 来信的来源。JSON 里 `kind` 是分支名。 */
@jsonDiscriminator("kind")
enum SourceView derives JsonCodec:
  case User
  case Trigger(name: TriggerName)
  case Issue(id: IssueId)
  /** 委派：发起会话与发起方 agent 名 */
  case Delegation(from: SessionId, agent: AgentName)
  /** 平台事件：后台任务结束、委派回报、唤醒、心跳检查 */
  case Event(event: EventKind)

object SourceView:
  given Schema[SourceView] =
    import Tagged.config
    Schema.derived

/** 时间线里提示的种类。 */
enum NoticeKind(val label: String) extends Labeled:
  case Failed  extends NoticeKind("Failed")
  case Stopped extends NoticeKind("Stopped")
  case Info    extends NoticeKind("Info")

object NoticeKind extends Labels[NoticeKind]("提示种类", NoticeKind.values)

/** 时间线里一条的内容。 */
@jsonDiscriminator("kind")
enum EntryView derives JsonCodec:
  /** 本次运行上下文 */
  case Context(text: String)
  /** 来信 */
  case Letter(source: SourceView, text: String, files: List[FileView], checkIn: Boolean)
  /** 模型回复；`interrupted`：生成到一半被停止 */
  case Reply(parts: List[PartView], model: String, usage: UsageView, interrupted: Boolean)
  /** 压缩点：它之前的部分已由摘要代替（原文仍在） */
  case Compaction(summary: String)
  /** 失败、停止等提示 */
  case Notice(notice: NoticeKind, text: String)

object EntryView:
  given Schema[EntryView] =
    import Tagged.config
    Schema.derived

/** 时间线里的一条。 */
final case class TimelineItem(id: Long, run: Option[Long], startedAt: Long, finishedAt: Long, entry: EntryView) derives JsonCodec, Schema

// ---- 会话详情 ----

final case class QueuedView(id: Long, source: SourceView, text: String, files: List[FileView], checkIn: Boolean, at: Long) derives JsonCodec, Schema

/** 进行中的异步工作在等什么。JSON 里 `kind` 是分支名。 */
@jsonDiscriminator("kind")
enum WaitTarget derives JsonCodec:
  /** 后台任务 */
  case Job(job: JobId)
  /** 约好的唤醒 */
  case Wake(dueAt: Long)
  /** 带回报的委派：`thread` 是做它的 thread 会话 */
  case Delegation(thread: Option[SessionId])

object WaitTarget:
  given Schema[WaitTarget] =
    given sttp.tapir.generic.Configuration = sttp.tapir.generic.Configuration.default.withDiscriminator("kind")
    Schema.derived

/** 进行中的异步工作。 */
final case class WaitItem(id: Long, target: WaitTarget, label: String, heartbeatSeconds: Option[Int], createdAt: Long) derives JsonCodec, Schema

final case class PendingCall(entry: Long, call: CallId, name: String, pending: PendingView) derives JsonCodec, Schema

/** 会话现在在做什么：全系统唯一的判断（会话领域从最近一次运行、没结果的调用、排队的信、等待项与 passkey 授权请求算出），
  * [[WorkState]] 是它的粗分（[[work]]）。JSON 里 `kind` 是分支名。
  */
@jsonDiscriminator("kind")
enum SessionStatus derives JsonCodec:
  case Idle
  /** 空闲，最近一次运行最终失败（可重试） */
  case Failed(error: String, at: Long)
  /** 收到信了，在开运行（读资源、连 MCP） */
  case Preparing
  /** 在请求模型或执行工具；`retrying`：请求模型暂时失败、正在退避重试的原因 */
  case Running(retrying: Option[String])
  /** 在等用户：回答提问、批准，或用 passkey 授权 secret */
  case NeedsUser
  /** 在等 thread 回答、后台任务或到点唤醒；这期间来的信排队到它们结束 */
  case Waiting

  def work: WorkState = this match
    case Idle | Failed(_, _)    => WorkState.Idle
    case Preparing | Running(_) => WorkState.Running
    case NeedsUser | Waiting    => WorkState.Waiting

object SessionStatus:
  given Schema[SessionStatus] =
    import Tagged.config
    Schema.derived

final case class SessionDetail(
    summary: SessionSummary,
    /** 现在在做什么（`summary.state` 是它的粗分） */
    status: SessionStatus,
    queued: List[QueuedView],
    waits: List[WaitItem],
    pending: List[PendingCall],
    /** 当前上下文大小（最近一次请求的输入 token） */
    contextTokens: Long,
    compactionThreshold: Long,
    usage: UsageView,
    /** 这个会话开出的 thread（委派），按开出的先后 */
    threads: List[SessionSummary] = Nil
) derives JsonCodec, Schema

/** 一个在等用户的调用（ask_user 的提问、等批准的调用），跨会话列出（通知页「待你处理」，#1097）：哪个会话、
  * 哪个 agent、哪条回复里的哪次调用，在等用户做什么（`ask`）、从什么时候起（`since`）。答复走 [[SessionsApi.answer]]。
  */
final case class AwaitingCall(session: SessionId, agent: AgentId, entry: Long, call: CallView, ask: UserAsk, since: Long) derives JsonCodec, Schema

/** 用户对挂起调用的答复，按调用在等的 [[UserAsk]] 给。JSON 里 `kind` 是分支名。 */
@jsonDiscriminator("kind")
enum AnswerIn derives JsonCodec:
  /** 选择题的回答：每题一个（多选时用顿号连起来），「其他」时是用户自己写的话 */
  case Answers(answers: List[String])
  /** 批准与否；`always`：以后同样的调用不再问。对填写 secret 的请求，不批准就是不提供 */
  case Decision(approved: Boolean, always: Boolean)
  /** 填好的 secret：服务端加密的交明文，passkey 的在浏览器里加密好（#2803） */
  case Secret(value: SecretValue)

object AnswerIn:
  given Schema[AnswerIn] =
    import Tagged.config
    Schema.derived

/** 回复的一段长了哪种内容。 */
enum Growth(val label: String) extends Labeled:
  case Text     extends Growth("Text")
  case ToolArgs extends Growth("ToolArgs")

object Growth extends Labels[Growth]("增长种类", Growth.values)

/** 会话页的实时事件（SSE 的 data）。 */
@jsonDiscriminator("kind")
enum LiveView derives JsonCodec:
  /** 打开时正在生成的回复 */
  case Snapshot(parts: List[PartView])
  /** 开始生成新的一条回复 */
  case Begin
  /** 第 `index` 段开始或整段替换 */
  case Part(index: Int, part: PartView)
  /** 第 `index` 段长了 `text` */
  case Grew(index: Int, growth: Growth, text: String)
  /** 库里变了，重新拉取详情与时间线 */
  case Changed

object LiveView:
  given Schema[LiveView] =
    import Tagged.config
    Schema.derived

// ---- 用量 ----

/** 一天、一个 agent、一个模型的用量。`input` 含缓存读、写。 */
final case class UsageLine(day: String, agent: AgentId, agentName: String, model: String, requests: Long, input: Long, output: Long, cacheRead: Long, cacheWrite: Long)
    derives JsonCodec, Schema

/** 会话列表的查询条件（各字段含义见 [[SessionsApi.list]]）。 */
final case class SessionQuery(
    agent: Option[AgentId] = None,
    q: Option[String] = None,
    before: Option[Long] = None,
    limit: Option[Int] = None
)

/** 答复会话里 `entry` 那条回复中的调用 `call`。 */
final case class CallAnswer(session: SessionId, entry: Long, call: CallId, answer: AnswerIn)

/** 上传的一个附件：文件名、类型与内容。 */
final case class Upload(name: String, mediaType: String, bytes: Array[Byte])

/** [from, to)，epoch 毫秒。 */
final case class TimeRange(from: Long, to: Long)

object SessionsApi:
  private val sessions = Api.secure.in("sessions")
  /** 一个会话下的接口。 */
  val one = sessions.in(path[SessionId]("id"))

  /** 会话页的实时事件：先给正在生成的部分，再给之后的事件。 */
  val live: Feed[SessionId, LiveView] =
    Feed(one.get.in("live").name("sessionLive").description("会话页的实时事件（SSE），`live` 事件的 data 为 LiveView 的 JSON。"), "live")

  val list: Endpoint[Option[String], SessionQuery, ApiError, SessionPage, Any] =
    sessions.get
      .in(
        query[Option[AgentId]]("agent")
          .and(query[Option[String]]("q"))
          .and(query[Option[Long]]("before"))
          .and(query[Option[Int]]("limit"))
          .mapTo[SessionQuery]
      )
      .out(jsonBody[SessionPage])
      .name("listSessions")
      // 工作状态还看 vault 里在等 passkey 授权的请求
      .refreshedBy(Topic.Sessions, Topic.Notifications, Topic.Vault)
      .description("会话列表：按最近活动倒序，运行中/等待中的置顶（第一页）。`agent` 筛选；`q` 搜来信、回复与工具调用参数（不搜工具结果）。")

  val create: Endpoint[Option[String], NewSession, ApiError, Created, Any] =
    sessions.post.in(jsonBody[NewSession]).out(jsonBody[Created]).name("createSession").description("新建会话并发出第一条消息。")

  val get: Endpoint[Option[String], SessionId, ApiError, SessionDetail, Any] =
    one.get.out(jsonBody[SessionDetail]).name("getSession")

  /** 路径不放在 `sessions/` 下：那里的第二段是会话编号。 */
  val awaiting: Endpoint[Option[String], Unit, ApiError, List[AwaitingCall], Any] =
    Api.secure.get
      .in("calls" / "awaiting")
      .out(jsonBody[List[AwaitingCall]])
      .name("awaitingCalls")
      .refreshedBy(Topic.Sessions)
      .description("所有会话里在等用户的调用（ask_user 的提问、等批准的调用），先等的在前。答复用 answerCall。")

  val timeline: Endpoint[Option[String], SessionId, ApiError, List[TimelineItem], Any] =
    one.get.in("timeline").out(jsonBody[List[TimelineItem]]).name("sessionTimeline").description("会话的完整时间线（含压缩点之前的原文）。")

  val send: Endpoint[Option[String], (SessionId, MessageIn), ApiError, Unit, Any] =
    one.post.in("messages").in(jsonBody[MessageIn]).out(statusCode(StatusCode.NoContent)).name("sendMessage")
      .description("给会话发消息；运行中发的会在下一次请求模型前一起交给它。")

  private def action(name: String, op: String, doc: String): Endpoint[Option[String], SessionId, ApiError, Unit, Any] =
    one.post.in(name).out(statusCode(StatusCode.NoContent)).name(op).description(doc)

  val stop    = action("stop", "stopSession", "停止：保存已产生的部分，丢弃排队的消息，放弃等待中的工作，逐层停下它开出的 thread。")
  val retry   = action("retry", "retrySession", "最终失败的运行从失败处接着跑。")
  val compact = action("compact", "compactSession", "空闲时手动压缩上下文。")
  val read    = action("read", "markSessionRead", "标为已读。")

  val delete: Endpoint[Option[String], SessionId, ApiError, Unit, Any] =
    one.delete.out(statusCode(StatusCode.NoContent)).name("deleteSession").description("删除会话：忙时拒绝；它开出的 thread 保留。")

  val answer: Endpoint[Option[String], CallAnswer, ApiError, Unit, Any] =
    one.post
      .in("calls" / path[Long]("entry") / path[CallId]("call") / "answer")
      .in(jsonBody[AnswerIn])
      .mapInTo[CallAnswer]
      .out(statusCode(StatusCode.NoContent))
      .name("answerCall")
      .description("回答 ask_user 的提问，批准/拒绝等批准的调用，或填写/不提供 request_secret 要的 secret（值直接存进 vault，不进会话记录）。")

  val upload: Endpoint[Option[String], Upload, ApiError, FileView, Any] =
    Api.secure.post
      .in("files")
      .in(query[String]("name"))
      .in(header[String]("Content-Type"))
      .in(byteArrayBody)
      .mapInTo[Upload]
      .out(jsonBody[FileView])
      .name("uploadFile")
      .description("上传一个附件（请求体是文件内容），返回的 id 在发消息时引用。内容相同只存一份。")

  /** 下载：附件按不可信内容处理，只有常见图片、视频、音频、PDF 内联（见 [[Media]]），其余一律作为下载；支持 Range。 */
  val download: Endpoint[Option[String], (FileId, Option[String]), ApiError, FileOut, Any] =
    Api.secure.get
      .in("files" / path[FileId]("id"))
      .in(FileOut.range)
      .out(FileOut.output)
      .name("downloadFile")

  val blob: Endpoint[Option[String], (String, Option[String]), ApiError, FileOut, Any] =
    Api.secure.get
      .in("blobs" / path[String]("sha256"))
      .in(FileOut.range)
      .out(FileOut.output)
      .name("downloadBlob")
      .description("按内容摘要取工具结果里的图片。")

  val usage: Endpoint[Option[String], TimeRange, ApiError, List[UsageLine], Any] =
    Api.secure.get
      .in("usage")
      .in(query[Long]("from").and(query[Long]("to")).mapTo[TimeRange])
      .out(jsonBody[List[UsageLine]])
      .name("usage")
      .description("[from, to)（毫秒）之间按天（配置时区）、agent、模型汇总的 token 用量。")

  val all = List(list, create, get, awaiting, timeline, send, stop, retry, compact, read, delete, answer, upload, download, blob, usage)
