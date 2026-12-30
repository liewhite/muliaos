package muliao.sessions

import muliao.contract.{CallId, CallState, FileId, RunId, RunState}
import muliao.models.llm.{Message, ReplyPart, UserPart}
import muliao.platform.AppError
import muliao.sessions.store.{EntryRow, RunRow, ToolCallRow, UploadRow}
import muliao.toolkit.ToolContent
import zio.*
import zio.json.*

import java.nio.file.Path

/** 时间线里的一条（解码后）。 */
final case class Entry(id: Long, run: Option[RunId], body: EntryBody, startedAt: Long, finishedAt: Long)

/** 一次工具调用（解码后）。 */
final case class Call(entryId: Long, callId: CallId, seq: Int, name: String, args: String, status: CallStatus):
  def key: CallKey = CallKey(entryId, callId)

private[sessions] object Decode:
  private def json[A: JsonDecoder](what: String, s: String): IO[AppError, A] =
    ZIO.fromEither(s.fromJson[A]).mapError(e => AppError.Internal(s"库里的$what 解不开：$e"))

  def entry(r: EntryRow): IO[AppError, Entry] =
    json[EntryBody]("时间线", r.body).map(Entry(r.id, r.runId, _, r.startedAt, r.finishedAt))

  def entries(rs: List[EntryRow]): IO[AppError, List[Entry]] = ZIO.foreach(rs)(entry)

  def call(r: ToolCallRow): IO[AppError, Call] =
    status(r).map(Call(r.entryId, r.callId, r.seq, r.name, r.args, _))

  /** 库里平铺的状态列还原成 [[CallStatus]]（写入只经 [[CallTx.save]]，对不上的组合只可能来自库被外部改过）。 */
  private def status(r: ToolCallRow): IO[AppError, CallStatus] =
    def pause = ZIO.fromOption(r.pause).orElseFail(broken(r)).flatMap(json[Pause]("挂起", _))
    def started = ZIO.fromOption(r.startedAt).orElseFail(broken(r))
    (r.state, r.result, r.finishedAt) match
      case (CallState.Pending, _, _)   => ZIO.succeed(CallStatus.Pending)
      case (CallState.Running, _, _)   => started.map(CallStatus.Running(_))
      case (CallState.Suspended, _, _) => pause.zipWith(started)(CallStatus.Suspended(_, _))
      case (CallState.Approved | CallState.ApprovedAlways, _, _) =>
        pause.flatMap {
          case a: Pause.Approval => started.map(CallStatus.Approved(a, r.state == CallState.ApprovedAlways, _))
          case _                 => ZIO.fail(broken(r))
        }
      case (CallState.Done, Some(res), Some(t)) => callResult(res).map(CallStatus.Done(_, r.startedAt, t))
      case (CallState.Done, _, _)               => ZIO.fail(broken(r))

  def callResult(s: String): IO[AppError, CallResult] = json[CallResult]("工具结果", s)

  /** 库里平铺的运行列还原成 [[RunStatus]]（写入只经 [[RunTx.save]]）。失败但没记下原因、结束了却没有结束时间的只可能来自库被外部改过。 */
  def run(r: RunRow): IO[AppError, Run] =
    def need[A](v: Option[A]) = ZIO.fromOption(v).orElseFail(AppError.Internal(s"库里的运行 ${r.id.value} 状态不完整（${r.state.label}）"))
    val status: IO[AppError, RunStatus] = r.state match
      case RunState.Running   => ZIO.succeed(RunStatus.Running(r.retryNote))
      case RunState.Suspended => ZIO.succeed(RunStatus.Suspended)
      case RunState.Finished  => need(r.finishedAt).map(RunStatus.Finished(_))
      case RunState.Failed    => need(r.error).zipWith(need(r.finishedAt))(RunStatus.Failed(_, _))
      case RunState.Stopped   => need(r.finishedAt).map(RunStatus.Stopped(_))
    status.map(Run(r.id, r.sessionId, _, r.startedAt))

  def runs(rs: List[RunRow]): IO[AppError, List[Run]] = ZIO.foreach(rs)(run)

  private def broken(r: ToolCallRow): AppError =
    AppError.Internal(s"库里的工具调用 ${r.callId.value} 状态不完整（${r.state.label}）")

  def calls(rs: List[ToolCallRow]): IO[AppError, List[Call]] = ZIO.foreach(rs)(call)

  def letter(s: String): IO[AppError, Letter] = json[Letter]("来信", s)

  def replyTos(s: String): IO[AppError, List[ReplyTo]] = json[List[ReplyTo]]("回答去向", s)

/** 时间线 → 给模型的消息。纯函数：附件内容由调用方事先取好。 */
private[sessions] object ModelView:

  /** 压缩点切出的窗口：最近一个压缩点的摘要，和它之后的各条（不含压缩点本身）。 */
  final case class Cut(summary: Option[Summary], entries: List[Entry])

  /** 压缩点的摘要，连同压缩点之前用户亲手发的消息原文（由代码原样带上，不经模型转述，免得连压几次后用户的话走样）。
    * `said` 按时间先后，只留最近的若干条（见 [[recentSaid]]）；`omitted` 是更早而没带上的条数。
    */
  final case class Summary(text: String, said: List[String], omitted: Int)

  /** 带上的用户原话：单条超过这么多字截断。 */
  val saidCharsEach: Int = 1200

  /** 带上的用户原话：总共不超过这么多字，从最近的往前取。 */
  val saidCharsTotal: Int = 12000

  /** `entries`：最近压缩点及之后的各条；`earlier`：压缩点之前的来信（按先后），其中用户亲手发的原样附在摘要后。 */
  def window(entries: List[Entry], earlier: List[Letter]): Cut =
    entries.reverseIterator.collectFirst { case Entry(_, _, c: EntryBody.Compaction, _, _) => c } match
      case Some(c) =>
        val said = earlier.collect { case l if l.source == Source.User && l.text.trim.nonEmpty => l.text }
        val kept = recentSaid(said)
        Cut(Some(Summary(c.summary, kept, said.size - kept.size)), entries.filter(e => e.id >= c.from && !e.body.isInstanceOf[EntryBody.Compaction]))
      case None => Cut(None, entries.filterNot(_.body.isInstanceOf[EntryBody.Compaction]))

  /** 从最近的往前取，单条截到 [[saidCharsEach]]，累计不超过 [[saidCharsTotal]]；结果按时间先后。 */
  def recentSaid(texts: List[String]): List[String] =
    val newest = texts.reverse.map(t =>
      if t.codePointCount(0, t.length) <= saidCharsEach then t else t.substring(0, t.offsetByCodePoints(0, saidCharsEach)) + "…（后略）"
    )
    val totals = newest.scanLeft(0)((n, t) => n + t.codePointCount(0, t.length)).tail
    newest.zip(totals).takeWhile(_._2 <= saidCharsTotal).map(_._1).reverse

  /** 附件：上传记录与内容。 */
  final case class Attachments(uploads: Map[FileId, UploadRow], bytes: Map[String, Chunk[Byte]], path: String => Path):
    def shas: Set[String] = uploads.values.map(_.sha256).toSet

  def summaryText(s: Summary): String =
    val head = s"[之前的对话已压缩，下面是摘要；原文仍保存在会话里，需要细节可用 session_read 读本会话。]\n${s.text}"
    if s.said.isEmpty then head
    else
      val more  = if s.omitted > 0 then s"（更早的 ${s.omitted} 条没带上，要看用 session_read）" else ""
      val quote = s.said.zipWithIndex.map((t, i) => s"【用户原话 ${i + 1}】\n$t").mkString("\n\n")
      s"$head\n\n[压缩点之前用户亲手发的消息，平台按时间先后原样附上$more：]\n$quote"

  /** 来信给模型看的文字：非用户来源的标明来源。 */
  def letterText(l: Letter): String =
    val head = l.source match
      case Source.User                => ""
      case Source.Trigger(n)          => s"[触发器 $n]\n"
      case Source.Issue(i)            => s"[issue #$i]\n"
      case Source.Delegation(from, a) => s"[委派：来自 agent $a（会话 $from）]\n"
      case Source.Event(_)            => ""
    head + l.text

  private val imageTypes = Set("image/png", "image/jpeg", "image/gif", "image/webp")

  /** 把内容直接交给模型的附件类型；其余附件只给一行说明（本机位置）。 */
  enum Inline:
    case Image(mediaType: String)
    case Pdf

  /** 一个附件怎么给模型看：组请求读不读它的内容、怎么展示都只看这里。 */
  def shownAs(u: UploadRow): Option[Inline] =
    if imageTypes(u.mediaType) then Some(Inline.Image(u.mediaType))
    else if u.mediaType == "application/pdf" then Some(Inline.Pdf)
    else None

  /** 组请求要读内容的 sha256：直接交给模型的附件与工具结果里的图片（视频、压缩包等只给说明，不读）。 */
  def contentShas(uploads: List[UploadRow], resultImages: List[String]): List[String] =
    (uploads.filter(shownAs(_).isDefined).map(_.sha256) ++ resultImages).distinct

  private def attachmentParts(id: FileId, a: Attachments): Chunk[UserPart] =
    a.uploads.get(id) match
      case None => Chunk(UserPart.Text(s"[附件 ${id.value} 不存在]"))
      case Some(u) =>
        val where = Files.describe(u, a.path(u.sha256))
        (shownAs(u), a.bytes.get(u.sha256)) match
          case (Some(Inline.Image(t)), Some(b)) => Chunk(UserPart.Text(where), UserPart.Image(t, b))
          case (Some(Inline.Pdf), Some(b))      => Chunk(UserPart.Text(where), UserPart.Pdf(b))
          case _                                => Chunk(UserPart.Text(where))

  private def resultParts(r: CallResult, a: Attachments): Chunk[ToolContent] =
    r.content.map {
      case StoredPart.Text(t) => ToolContent.Text(t)
      case StoredPart.Image(m, sha) =>
        a.bytes.get(sha).fold[ToolContent](ToolContent.Text(s"[图片 $sha 已丢失]"))(ToolContent.Image(m, _))
    }

  /** 一条消息的各段：先工具结果（协议要求紧跟在调用之后），再其他内容。 */
  private sealed trait Side
  private final case class U(parts: Chunk[UserPart])   extends Side
  private final case class A(parts: Chunk[ReplyPart])  extends Side

  def messages(summary: Option[Summary], entries: List[Entry], calls: Map[Long, List[Call]], a: Attachments): Chunk[Message] =
    val sides: List[Side] = summary.map(s => U(Chunk(UserPart.Text(summaryText(s))))).toList ++ entries.flatMap { e =>
      e.body match
        case EntryBody.Context(t) => List(U(Chunk(UserPart.Text(t))))
        case EntryBody.Mail(l)    => List(U(Chunk(UserPart.Text(letterText(l))) ++ Chunk.fromIterable(l.files).flatMap(attachmentParts(_, a))))
        case EntryBody.Reply(parts, _, _, _, _) =>
          val cs      = calls.getOrElse(e.id, Nil)
          val known   = cs.map(_.callId.value).toSet
          // 没落库成调用的（被打断的半截）不发；有调用的必须带结果
          val visible = parts.filter {
            case c: ReplyPart.ToolCall => known(c.id)
            case _                     => true
          }
          val results = cs.sortBy(_.seq).map { c =>
            val r = c.status.outcome.getOrElse(CallResult.error(Interrupted.restartedBeforeStart))
            UserPart.ToolResult(c.callId.value, resultParts(r, a), r.isError)
          }
          List(A(visible)).filter(_.parts.nonEmpty) ++ Option.when(results.nonEmpty)(U(Chunk.fromIterable(results))).toList
        case _: EntryBody.Compaction | _: EntryBody.Notice => Nil
    }
    // 相邻同一方的合并成一条
    val merged = sides.foldLeft(List.empty[Side]) {
      case (U(p) :: rest, U(q)) => U(p ++ q) :: rest
      case (A(p) :: rest, A(q)) => A(p ++ q) :: rest
      case (acc, s)             => s :: acc
    }.reverse
    Chunk.fromIterable(merged.map {
      case U(p) => Message.User(p)
      case A(p) => Message.Assistant(p)
    })

  /** 一条回复里可搜的文字：正文与工具调用（名字和参数）。 */
  def searchText(parts: Chunk[ReplyPart]): String =
    parts.collect {
      case ReplyPart.Text(t, _)            => t
      case ReplyPart.ToolCall(_, n, a, _)  => s"$n $a"
    }.mkString("\n")

  /** 回复的正文（交回给委派方、通知用户）。 */
  def answerText(parts: Chunk[ReplyPart]): String =
    parts.collect { case ReplyPart.Text(t, _) => t }.mkString("\n\n").trim
