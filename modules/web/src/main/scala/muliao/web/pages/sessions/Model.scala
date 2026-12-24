package muliao.web.pages.sessions

import muliao.contract.*
import muliao.web.core.Format

import scala.scalajs.js
import scala.util.Try

/** 会话时间线到展示块的整理：纯函数，与渲染分开。 */
object Model:

  /** 会话来源在列表上的标签。 */
  def originTag(o: OriginKind): String = o match
    case OriginKind.User    => "对话"
    case OriginKind.Trigger => "触发"
    case OriginKind.Thread  => "委派"
    case OriginKind.Issue   => "Issue"

  /** 会话列表的分类：每个来源恰好属于一类；「全部」不筛。 */
  enum Filter(val label: String, val origins: List[OriginKind]) extends muliao.web.core.Shown.Self:
    case All  extends Filter("全部", Nil)
    case Chat extends Filter("对话", List(OriginKind.User, OriginKind.Thread))
    case Iss  extends Filter("issue", List(OriginKind.Issue))
    case Auto extends Filter("自动任务", List(OriginKind.Trigger))


  /** 头像网格的一格：agent 与它在已取到的会话里的统计。`work` 是它的会话里最忙的状态（有运行中的就是运行中）。 */
  final case class AgentTile(agent: AgentSummary, work: WorkState, unread: Int, lastActive: Option[Long]):
    /** 要用户注意（运行、等待或有未读）的排在前面。 */
    def notable: Boolean = work != WorkState.Idle || unread > 0

  private def busier(a: WorkState, b: WorkState): WorkState = (a, b) match
    case (WorkState.Running, _) | (_, WorkState.Running) => WorkState.Running
    case (WorkState.Waiting, _) | (_, WorkState.Waiting) => WorkState.Waiting
    case _                                               => WorkState.Idle

  /** 网格里的格子：没归档的 agent 都在（找人用），归档的只在有会话时出现。要注意的在前，其余按最近活动；都没会话的保持 agent 列表的顺序。 */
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

  /** 进行中（运行或等待）的会话：置顶显示。 */
  def active(list: List[SessionSummary]): List[SessionSummary] = list.filter(_.state != WorkState.Idle)

  // ---- 工具调用 ----

  /** 工具调用的状态（展示用的唯一判定）。 */
  enum ToolStatus(val label: String):
    case Running    extends ToolStatus("运行中")
    case Unfinished extends ToolStatus("未完成")
    /** 参数不合法或工具报了可纠正的错误，模型会据此修正（不是故障） */
    case Rejected   extends ToolStatus("被退回")
    case Done       extends ToolStatus("完成")

  /** live：调用来自正在生成的回复。没有结果的调用只有在当前运行里才在执行；历史里的是没做完。 */
  def toolStatus(c: CallView, live: Boolean, runActive: Boolean): ToolStatus = c.result match
    case Some(r) if r.isError => ToolStatus.Rejected
    case Some(_)              => ToolStatus.Done
    case None =>
      c.state match
        case CallState.Running | CallState.Approved | CallState.ApprovedAlways | CallState.Pending if live || runActive => ToolStatus.Running
        case _                                                                                                       => ToolStatus.Unfinished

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
    Option.when(c.display == Display.SharedFile)(c.result).flatten.filterNot(_.isError).flatMap(_.text.fromJson[FileView].toOption)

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
    /** 在等用户回答的提问，或已回答的 */
    case Ask(call: CallView, entry: Long)
    /** 要用户批准的调用 */
    case Approval(call: CallView, entry: Long)
    case Compaction(summary: String, at: Long)
    case Notice(kind: NoticeKind, text: String, at: Long)
    case Interrupted

  private def isAsk(c: CallView): Boolean = c.display == Display.Question && c.pending.forall(_.isInstanceOf[PendingView.Question])
  private def isApproval(c: CallView): Boolean =
    c.pending.exists(_.isInstanceOf[PendingView.Approval]) || c.state == CallState.Approved || c.state == CallState.ApprovedAlways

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
      case PartView.Call(c) if isAsk(c)      => Some(Block.Ask(c, entry))
      case PartView.Call(c) if isApproval(c) => Some(Block.Approval(c, entry))
      case PartView.Call(c)                  => Some(Block.Process(List(Step(c, entry))))
      case PartView.Text(t)                  => Option.when(t.trim.nonEmpty)(Block.Assistant(t))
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
    val arr = bs.toVector
    arr.indices
      .foldLeft((Vector.empty[Block], false)) { case ((out, inRun), i) =>
        arr(i) match
          case Block.CheckIns(k, cs) =>
            out.lastIndexWhere { case Block.CheckIns(k2, _) => k2 == k; case _ => false } match
              case j if inRun && j >= 0 =>
                val Block.CheckIns(_, prev) = out(j).asInstanceOf[Block.CheckIns]
                (out.updated(j, Block.CheckIns(k, prev ++ cs)), true)
              case _ => (out :+ Block.CheckIns(k, cs), true)
          case b if inRun && isFiller(b) => (out, true)
          case b                         => (out :+ b, false)
      }
      ._1
      .toList

  /** 一组步骤的标题：如「8 次工具调用」。 */
  def stepsLabel(steps: List[Step]): String = s"${steps.size} 次工具调用"

  /** 一组步骤的状态一句话。 */
  def stepsStatus(steps: List[Step], live: Boolean, runActive: Boolean): (Option[String], String) =
    val calls    = steps.map(_.call)
    val statuses = calls.map(c => c -> toolStatus(c, live, runActive))
    val running  = statuses.collectFirst { case (c, ToolStatus.Running) => c.name }
    val unfinished = statuses.count(_._2 == ToolStatus.Unfinished)
    val rejected   = statuses.count(_._2 == ToolStatus.Rejected)
    val text = running match
      case Some(n) => s"运行中：$n"
      case None    => ((if unfinished > 0 then s"$unfinished 次未完成" else "完成") :: Option.when(rejected > 0)(s"$rejected 次被退回").toList).mkString(" · ")
    (running, text)

  // ---- 时间 ----

  /** 一次调用或一组调用的时间：运行中「已运行 1m23s」，结束后「13:05:12 · 4.2s」（组的耗时是各调用耗时之和）。 */
  def spanLabel(calls: List[CallView], running: CallView => Boolean, now: Double): Option[String] =
    val started = calls.flatMap(c => c.startedAt.map(c -> _))
    started.map(_._2).minOption.map { start =>
      val spent = started.map { (c, s) => c.finishedAt.map(f => (f - s).max(0L).toDouble).getOrElse(if running(c) then (now - s).max(0) else 0.0) }.sum
      if started.exists((c, _) => running(c)) then s"已运行 ${Format.duration(spent, whole = true)}"
      else if started.exists((c, _) => c.finishedAt.isEmpty) then Format.clock(start.toDouble, now)
      else s"${Format.clock(start.toDouble, now)} · ${Format.duration(spent)}"
    }

  /** 把转写出的文字接到已经输入的内容后面。 */
  def appendTranscript(draft: String, text: String): String =
    val head = draft.reverse.dropWhile(_.isWhitespace).reverse
    if text.isEmpty then draft else if head.isEmpty then text else s"$head $text"
