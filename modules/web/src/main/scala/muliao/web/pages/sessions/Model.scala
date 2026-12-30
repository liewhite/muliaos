package muliao.web.pages.sessions

import muliao.contract.*
import muliao.web.core.Format

import scala.scalajs.js
import scala.util.Try

/** 会话时间线到展示块的整理：纯函数，与渲染分开。 */
object Model:

  /** 会话来源在列表上的标签。 */
  def originTag(o: OriginKind): String = o match
    case OriginKind.User          => "对话"
    case OriginKind.Trigger       => "触发"
    case OriginKind.Thread        => "委派"
    case OriginKind.Issue         => "Issue"
    case OriginKind.ReplacedIssue => "Issue·已换下"

  /** agent 竖栏的一项：agent 与它在已取到的会话里的统计。`work` 是它的会话里最忙的状态（有运行中的就是运行中）。 */
  final case class AgentTile(agent: AgentSummary, work: WorkState, unread: Int, lastActive: Option[Long]):
    /** 要用户注意（运行、等待或有未读）的排在前面。 */
    def notable: Boolean = work != WorkState.Idle || unread > 0

  private def busier(a: WorkState, b: WorkState): WorkState = (a, b) match
    case (WorkState.Running, _) | (_, WorkState.Running) => WorkState.Running
    case (WorkState.Waiting, _) | (_, WorkState.Waiting) => WorkState.Waiting
    case _                                               => WorkState.Idle

  /** 竖栏里的 agent：没归档的 agent 都在（找人用），归档的只在有会话时出现。要注意的在前，其余按最近活动；都没会话的保持 agent 列表的顺序。 */
  def tiles(agents: List[AgentSummary], sessions: List[SessionSummary]): List[AgentTile] =
    val byAgent = sessions.groupBy(_.agent)
    agents
      .flatMap { a =>
        val ss = byAgent.getOrElse(a.id, Nil)
        Option.when(ss.nonEmpty || a.state != AgentState.Archived)(
          AgentTile(a, ss.map(_.state).foldLeft(WorkState.Idle)(busier), ss.count(_.unread), ss.map(_.updatedAt).maxOption)
        )
      }
      .zipWithIndex
      // 同一档里按最近活动；没有会话的按列表顺序
      .sortBy((t, i) => (!t.notable, t.lastActive.fold(Long.MaxValue)(-_), i))
      .map(_._1)

  // ---- 工具调用 ----

  /** 工具调用在界面上的说法：由后端给的阶段（[[CallPhase]]）一一对应，不再自己判断。 */
  enum ToolStatus(val label: String):
    /** 模型还在写参数 */
    case Writing     extends ToolStatus("写参数中")
    /** 参数写完了（或批准了），等着执行 */
    case Queued      extends ToolStatus("待执行")
    case Running     extends ToolStatus("运行中")
    /** 在等用户用 passkey 授权 secret，命令还没开始（#2593） */
    case Authorizing extends ToolStatus("等你授权")
    /** 挂起：在等 thread 回答（等用户的提问与批准另画成待办卡片） */
    case Waiting     extends ToolStatus("等待中")
    /** 参数不合法或工具报了可纠正的错误，模型会据此修正（不是故障） */
    case Rejected    extends ToolStatus("被退回")
    case Done        extends ToolStatus("完成")

    /** 正在动（转圈、计时）：模型在写参数或工具在执行。 */
    def moving: Boolean = this match
      case Writing | Running                                => true
      case Queued | Authorizing | Waiting | Rejected | Done => false

  def toolStatus(c: CallView): ToolStatus = c.phase match
    case CallPhase.Writing                           => ToolStatus.Writing
    case CallPhase.Queued | CallPhase.Approved(_, _) => ToolStatus.Queued
    case CallPhase.Running(_)                        => ToolStatus.Running
    case CallPhase.Authorizing(_)                    => ToolStatus.Authorizing
    case CallPhase.Suspended(_, _)                   => ToolStatus.Waiting
    case CallPhase.Done(r, _, _)                     => if r.isError then ToolStatus.Rejected else ToolStatus.Done

  /** 参数原文里值得显示的：没有参数（空串、空对象）时为 None；是 JSON 的按缩进排版。 */
  def argsShown(args: String): Option[String] =
    if args.trim.isEmpty then None
    else
      Try(js.JSON.parse(args)).toOption match
        case Some(v) if js.typeOf(v) == "object" && v != null && !js.Array.isArray(v) && js.Object.keys(v.asInstanceOf[js.Object]).isEmpty => None
        case Some(v) => Some(js.JSON.stringify(v, null: js.Array[js.Any], 2))
        case None    => Some(args)

  def prettyJson(text: String): String = Try(js.JSON.stringify(js.JSON.parse(text), null: js.Array[js.Any], 2)).getOrElse(text)

  /** share_file 一类工具的结果：交给用户的文件。 */
  def sharedFile(c: CallView): Option[FileView] =
    import zio.json.*
    Option.when(c.display == Display.SharedFile)(c.phase.outcome).flatten.filterNot(_.isError).flatMap(_.text.fromJson[FileView].toOption)

  // ---- 展示块 ----

  /** 过程步骤：一次工具调用。连续的步骤收进一个折叠组。 */
  final case class Step(call: CallView, entry: Long)

  enum Block:
    case Context(text: String, at: Long)
    case Letter(from: SourceView, text: String, files: List[FileView], at: Long)
    /** 运行中检查（同一来源连续的合成一条） */
    case CheckIns(kind: EventKind, checks: List[(String, Long)])
    case Event(kind: EventKind, text: String, at: Long)
    case Assistant(text: String)
    case Process(steps: List[Step])
    /** 在等用户的调用（提问或批准）：待办卡片 */
    case Asking(call: CallView, entry: Long, ask: UserAsk, since: Long)
    /** 不在等用户的提问（还在写、已回答或取消） */
    case Question(call: CallView)
    /** 用户批准了、等接着执行的调用 */
    case Approved(call: CallView, always: Boolean)
    case Compaction(summary: String, at: Long)
    case Notice(kind: NoticeKind, text: String, at: Long)
    case Interrupted

  /** 一条时间线到展示块（工具调用与结果已由后端合在一起）。 */
  def blocks(item: TimelineItem): List[Block] = item.entry match
    case EntryView.Context(text) => List(Block.Context(text, item.startedAt))
    case EntryView.Letter(source, text, files, checkIn) =>
      source match
        case SourceView.Event(k) if checkIn => List(Block.CheckIns(k, List(text -> item.startedAt)))
        case SourceView.Event(k)            => List(Block.Event(k, text, item.startedAt))
        case s                              => List(Block.Letter(s, text, files, item.startedAt))
    case EntryView.Reply(parts, _, _, interrupted) => replyBlocks(parts, item.id) ++ Option.when(interrupted)(Block.Interrupted)
    case EntryView.Compaction(summary)             => List(Block.Compaction(summary, item.startedAt))
    case EntryView.Notice(kind, text)              => List(Block.Notice(kind, text, item.startedAt))

  def replyBlocks(parts: List[PartView], entry: Long): List[Block] =
    parts.flatMap {
      case PartView.Call(c) =>
        Some(c.phase match
          case CallPhase.Suspended(PendingView.User(ask), since) => Block.Asking(c, entry, ask, since)
          case CallPhase.Approved(always, _)                     => Block.Approved(c, always)
          case _ if c.display == Display.Question                => Block.Question(c)
          case _                                                 => Block.Process(List(Step(c, entry))))
      case PartView.Text(t) => Option.when(t.trim.nonEmpty)(Block.Assistant(t))
    }

  /** 一步有没有不随过程折叠的成果（交给用户的文件、开出的 thread）。 */
  private def hasOutputs(s: Step, threads: CallView => Option[SessionSummary]): Boolean =
    sharedFile(s.call).isDefined || threads(s.call).isDefined

  /** 连续的步骤合成一个过程组；有成果的组到此为止（成果显示在组下方，之后的步骤另起一组，否则看起来像发生在成果之前）。 */
  def groupSteps(bs: List[Block], threads: CallView => Option[SessionSummary]): List[Block] =
    bs.foldLeft(Vector.empty[(Block, Boolean)]) { (acc, b) =>
      b match
        case Block.Process(List(step)) =>
          val out = hasOutputs(step, threads)
          acc.lastOption match
            case Some((Block.Process(prev), closed)) if !(closed && !out) => acc.init :+ (Block.Process(prev :+ step) -> (closed || out))
            case _                                                     => acc :+ (Block.Process(List(step)) -> out)
        case other => acc :+ (other -> false)
    }.map(_._1).toList

  /** agent 对检查只回的占位答复（「…」），合并检查时一起收起。 */
  private def isFiller(b: Block): Boolean = b match
    case Block.Assistant(t) => t.trim == "…" || t.trim == "..."
    case _                  => false

  /** 连续的运行中检查（夹在中间的占位答复一并收起）按来源合成一条。 */
  def foldCheckIns(bs: List[Block]): List[Block] =
    bs
      .foldLeft((Vector.empty[Block], false)) { case ((out, inRun), b) =>
        b match
          case Block.CheckIns(k, cs) =>
            // 同一来源、还在这一串里的上一条
            val prev = out.zipWithIndex.reverseIterator.collectFirst { case (Block.CheckIns(`k`, earlier), j) => (earlier, j) }.filter(_ => inRun)
            prev match
              case Some((earlier, j)) => (out.updated(j, Block.CheckIns(k, earlier ++ cs)), true)
              case None               => (out :+ Block.CheckIns(k, cs), true)
          case b if inRun && isFiller(b) => (out, true)
          case b                         => (out :+ b, false)
      }
      ._1
      .toList

  /** 一组步骤的标题：如「8 次工具调用」。 */
  def stepsLabel(steps: List[Step]): String = s"${steps.size} 次工具调用"

  /** 还没做完的状态里哪个先说：在动的在前，其次是等你的。 */
  private val urgency: List[ToolStatus] = List(ToolStatus.Running, ToolStatus.Writing, ToolStatus.Authorizing, ToolStatus.Waiting, ToolStatus.Queued)

  /** 一组步骤的状态一句话，与要不要转圈：有没做完的就说最要紧的那个（「运行中：read_file」），都做完了说完成与被退回几次。 */
  def stepsStatus(steps: List[Step]): (Boolean, String) =
    val statuses = steps.map(s => s.call -> toolStatus(s.call))
    val pressing = urgency.iterator.flatMap(st => statuses.collectFirst { case (c, `st`) => st -> c.name }).nextOption()
    pressing match
      case Some((st, name)) => (st.moving, s"${st.label}：$name")
      case None =>
        val rejected = statuses.count(_._2 == ToolStatus.Rejected)
        (false, ("完成" :: Option.when(rejected > 0)(s"$rejected 次被退回").toList).mkString(" · "))

  // ---- 时间 ----

  /** 一次调用或一组调用的时间：运行中「已运行 1m23s」，结束后「13:05:12 · 4.2s」（组的耗时是各调用耗时之和）。 */
  def spanLabel(calls: List[CallView], now: Double): Option[String] =
    def running(c: CallView) = toolStatus(c) == ToolStatus.Running
    val started = calls.flatMap(c => c.phase.started.map(c -> _))
    started.map(_._2).minOption.map { start =>
      val spent = started.map { (c, s) => c.phase.finished.map(f => (f - s).max(0L).toDouble).getOrElse(if running(c) then (now - s).max(0) else 0.0) }.sum
      if started.exists((c, _) => running(c)) then s"已运行 ${Format.duration(spent, whole = true)}"
      else if started.exists((c, _) => c.phase.finished.isEmpty) then Format.clock(start.toDouble, now)
      else s"${Format.clock(start.toDouble, now)} · ${Format.duration(spent)}"
    }

  /** 把转写出的文字接到已经输入的内容后面。 */
  def appendTranscript(draft: String, text: String): String =
    val head = draft.reverse.dropWhile(_.isWhitespace).reverse
    if text.isEmpty then draft else if head.isEmpty then text else s"$head $text"
