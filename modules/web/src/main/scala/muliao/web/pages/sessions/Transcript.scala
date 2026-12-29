package muliao.web.pages.sessions

import com.raquo.laminar.api.L.*
import muliao.contract.*
import muliao.web.core.*
import muliao.web.ui.*

import scala.collection.mutable
import scala.concurrent.Future

import Model.*

/** 画会话条目要用到的会话信息。
  * @param runActive 最近一次运行还在进行（没有结果的调用是在执行，而不是没做完）
  * @param threads   这个会话开出的 thread（委派），按调用参数里的 agent 与 thread 名对上
  * @param authorizing 在等 passkey 授权的调用（命令还没开始，#2593）
  */
final case class TranscriptCtx(session: SessionId, runActive: Boolean, threads: List[SessionSummary], authorizing: Set[CallId]):
  def statusOf(c: CallView, live: Boolean): ToolStatus = toolStatus(c, live, runActive, authorizing)

  /** 委派调用开出（或续写）的 thread。 */
  def threadOf(c: CallView): Option[SessionSummary] = c.display match
    case Display.Delegate(agent, thread) => threads.find(t => t.origin == Origin.Thread(Some(session), thread) && t.agentName == agent.value)
    case _                               => None

/** 会话时间线怎么画。展开状态按条目的键记在页面里：数据刷新、条目重画都不会把展开的收起来。
  * @param answer 答复在等用户的调用（条目号、调用、答复）
  */
final class TranscriptView(answer: (Long, CallId, AnswerIn) => Future[Unit]):
  private val expanded = mutable.Map.empty[String, Var[Boolean]]
  private def open(key: String): Var[Boolean] = expanded.getOrElseUpdate(key, Var(false))

  /** 每秒一跳的当前时间（运行中步骤的计时）。 */
  private val now: Signal[Double] = Clock.every(1000)

  /** 虚线折叠块，展开状态按条目的键记在页面里。 */
  private def collapsible(key: String, title: Modifier[HtmlElement], lead: Modifier[HtmlElement] = emptyMod, extra: String = "max-w-[88%] self-start")(body: => Modifier[HtmlElement]): HtmlElement =
    Fold.dashed(open(key), title, lead, extra)(body)

  // ---- 工具调用 ----
  // 运行中的数据变得很频繁（流式参数每个字一跳、每秒计时、详情重拉）：外壳按调用编号只建一次，变了的只改文字或只重画详情，
  // 不然转圈的动画每跳都从头开始、展开的详情不停重建（#2162）。

  /** 一次调用。详情只在这次调用的数据变了（参数长了、有了结果）时重画，「原文」切换记在页面里。 */
  private def toolBlock(first: CallView, call: Signal[CallView], live: Boolean, ctx: Signal[TranscriptCtx]): HtmlElement =
    val id     = first.id
    val status = call.combineWith(ctx).map((c, x) => x.statusOf(c, live)).distinct
    collapsible(
      s"tool:$id",
      Seq[Modifier[HtmlElement]](
        span(cls := "font-mono text-foreground", first.name),
        span(
          cls := "ml-auto flex gap-2 whitespace-nowrap text-xs",
          span(cls := "tabular-nums", child.text <-- now.combineWith(call, status).map((n, c, st) => spanLabel(List(c), _ => st == ToolStatus.Running, n).getOrElse("")).distinct),
          span(child.text <-- status.map(_.label))
        )
      ),
      extra = "self-stretch"
    )(child <-- call.distinct.map(ToolDetail.view(_, open(s"raw:$id"))))

  /** 开出的 thread：一行小卡片，状态、thread 名、agent、模型（指定的高亮，没指定的是 agent 现在配置的）、时间；窄屏只留状态、名字和模型。
    * 卡片按会话编号只建一次，各项随数据单独更新（运行中的 thread 更新时间一直在变，整张重建会让转圈从头开始）。
    */
  private def threadLink(first: SessionSummary, t: Signal[SessionSummary]): HtmlElement =
    Ui.appLink(Route.session(first.id).url)(
      cls := "flex max-w-full min-w-0 items-center gap-2 self-start rounded-lg border border-separator px-2.5 py-1 text-sm hover:bg-surface-hover",
      child <-- t.map(_.state).distinct.map {
        case WorkState.Running => Ui.spinner("spinner--sm spinner--accent")
        case WorkState.Waiting => span(aria.label := "等待中", Icon("Hourglass", "size-3.5 shrink-0 text-muted"))
        case WorkState.Idle    => Icon("GitBranch", "size-3.5 shrink-0 text-muted")
      },
      // 名字、agent、模型在同一个会话里不变
      span(cls := "min-w-12 truncate font-medium", first.origin match
        case Origin.Thread(_, name) => name.value
        case _                      => "thread"),
      span(cls := "hidden min-w-0 truncate text-muted sm:inline", first.agentName),
      ModelTag.of(first),
      child.maybe <-- t.map(_.unread).distinct.map(u => Option.when(u)(span(cls := "size-2 shrink-0 rounded-full bg-accent", aria.label := "未读"))),
      span(cls := "ml-auto hidden shrink-0 pl-2 text-xs text-muted sm:inline", child.text <-- t.map(x => Format.time(x.updatedAt)).distinct)
    )

  private def threadLinks(threads: Signal[List[SessionSummary]]): Modifier[HtmlElement] =
    children <-- threads.splitSeq(_.id)(t => threadLink(t.now(), t))

  /** 连续的工具调用收成一组，默认折叠；标题汇总步骤数与状态。交给用户的文件、开出的 thread 是成果，显示在组下方。
    * 组内的调用按编号复用（新步骤只加一行），转圈只在「有没有在跑」变了时加上或去掉。
    */
  private def process(key: String, steps: Signal[List[Step]], live: Boolean, ctx: Signal[TranscriptCtx]): HtmlElement =
    val calls     = steps.map(_.map(_.call))
    val status    = steps.combineWith(ctx).map((s, x) => stepsStatus(s, live, x.runActive, x.authorizing)).distinct
    val isRunning = (x: TranscriptCtx) => (c: CallView) => x.statusOf(c, live) == ToolStatus.Running
    div(
      cls := "flex flex-col gap-1.5 self-stretch",
      collapsible(
        key,
        Seq[Modifier[HtmlElement]](
          child.maybe <-- status.map(_._1.isDefined).distinct.map(r => Option.when(r)(Ui.spinner("spinner--sm spinner--accent"))),
          span(cls := "text-foreground", child.text <-- steps.map(stepsLabel).distinct),
          span(
            cls := "ml-auto flex gap-2 whitespace-nowrap text-xs",
            span(cls := "tabular-nums", child.text <-- now.combineWith(calls, ctx).map((n, cs, x) => spanLabel(cs, isRunning(x), n).getOrElse("")).distinct),
            span(child.text <-- status.map(_._2))
          )
        )
      )(
        div(
          cls := "flex flex-col gap-2",
          children <-- calls.splitSeq(_.id)(c => toolBlock(c.now(), c, live, ctx))
        )
      ),
      child.maybe <-- calls.map(_.flatMap(sharedFile)).distinct.map(Attachments.list(_)),
      threadLinks(calls.combineWith(ctx).map((cs, x) => cs.flatMap(x.threadOf).distinctBy(_.id)))
    )

  // ---- 提问与批准 ----

  /** 在等用户的调用是待办卡片（[[CallAsks]]，与通知页同一个）；答复过的留下结果。 */
  private def waiting(entry: Long, c: CallView): Option[HtmlElement] =
    CallAsks.card(c, Todo.Place.InSession, answer(entry, c.id, _))

  private def note(icon: String, text: String): HtmlElement =
    div(cls := "flex items-center gap-1.5 self-start text-xs text-muted", Icon(icon, "size-3.5"), text)

  private def askBlock(entry: Long, c: CallView): HtmlElement =
    waiting(entry, c).getOrElse(
      c.result match
        case Some(r) if !r.isError => div(cls := "flex max-w-[88%] flex-col gap-1.5 self-start rounded-2xl border border-dashed border-separator px-3.5 py-2.5 text-sm whitespace-pre-wrap", r.text)
        case Some(r)               => note("CircleHelp", r.text.linesIterator.nextOption().getOrElse("没有回答这些问题"))
        case None                  => note("CircleHelp", "提问中…")
    )

  /** 要批准的调用：在等时是待办卡片；批准或拒绝后显示决定、工具与参数。 */
  private def approvalBlock(entry: Long, c: CallView): HtmlElement =
    waiting(entry, c).getOrElse {
      val stateText = c.state match
        case CallState.Approved              => "已批准"
        case CallState.ApprovedAlways        => "已始终允许"
        case _ if c.result.exists(_.isError) => "已拒绝或没执行"
        case _                               => "已提交决定"
      div(
        cls := "flex flex-col gap-2 self-stretch rounded-xl border border-separator bg-surface p-3",
        div(cls := "flex items-center gap-1.5 text-sm", Icon("ShieldCheck", "size-4 shrink-0 text-muted"), span(stateText), span(cls := "font-mono text-muted", c.name)),
        ToolDetail.view(c, open(s"raw:${c.id}"))
      )
    }

  // ---- 来信与事件 ----

  private def userBubble(text: String, files: List[FileView], label: Option[Modifier[HtmlElement]], pending: Boolean = false): HtmlElement =
    div(
      cls := "flex flex-col items-end gap-1.5 self-stretch" + (if pending then " opacity-70" else ""),
      label.map(l => div(cls := "flex items-center gap-1 text-xs text-muted", l)),
      Attachments.list(files, alignEnd = true),
      Option.when(text.nonEmpty)(div(cls := "max-w-[88%] whitespace-pre-wrap break-words rounded-2xl rounded-br-md bg-accent px-3.5 py-2.5 text-accent-foreground", text))
    )

  private def fromLabel(src: SourceView): Option[Modifier[HtmlElement]] = src match
    case SourceView.User          => None
    case SourceView.Trigger(name) => Some(Seq[Modifier[HtmlElement]](Icon("Zap", "size-3.5"), s"触发器 ${name.value}"))
    case SourceView.Issue(n) =>
      Some(Seq[Modifier[HtmlElement]](Icon("KanbanSquare", "size-3.5"), Ui.appLink(Route.issue(n).url)(cls := "text-accent hover:underline", s"issue #${n.value}")))
    case SourceView.Delegation(from, agent) =>
      Some(Seq[Modifier[HtmlElement]](Icon("GitBranch", "size-3.5"), "来自 ", Ui.appLink(Route.session(from).url)(cls := "text-accent hover:underline", agent.value), " 的委派"))
    case SourceView.Event(k) => Some(Seq[Modifier[HtmlElement]](Icon("BellDot", "size-3.5"), eventKind(k)))

  private def eventKind(k: EventKind): String = k match
    case EventKind.Job        => "后台任务"
    case EventKind.Delegation => "委派"
    case EventKind.Wake       => "到点唤醒"
    case EventKind.CheckIn    => "进度检查"

  // ---- 一块 ----

  /** 一块的样子。只有工具调用组要随会话信息（thread、运行状态）变，所以只有它拿 ctx。 */
  private def block(key: String, b: Block, live: Boolean, ctx: Signal[TranscriptCtx]): HtmlElement = b match
    case Block.Context(text, _) =>
      collapsible(key, span(cls := "truncate", "本次运行的上下文"), lead = Icon("Info", "size-3.5 shrink-0"))(pre(cls := Ui.CodeBlock, text))
    case Block.Letter(f, text, files, _) => userBubble(text, files, fromLabel(f))
    case Block.Event(k, text, _) =>
      collapsible(key, span(cls := "truncate", text.linesIterator.nextOption().getOrElse("")), lead = Seq(Icon("BellDot", "size-3.5 shrink-0"), span(cls := "shrink-0 text-foreground", eventKind(k))))(pre(cls := Ui.CodeBlock, text))
    case Block.CheckIns(k, checks) =>
      collapsible(
        key,
        span(cls := "truncate", s"仍在进行 · 已检查 ${checks.size} 次 · 最近 ${Format.time(checks.last._2)}"),
        lead = Seq(Icon("BellDot", "size-3.5 shrink-0"), span(cls := "shrink-0 text-foreground", eventKind(k)))
      )(div(cls := "flex flex-col gap-2", checks.map((t, at) => div(cls := "flex flex-col gap-1", span(cls := "text-xs", Format.time(at)), pre(cls := Ui.CodeBlock, t)))))
    case Block.Assistant(text) =>
      div(cls := "max-w-[88%] self-start rounded-2xl rounded-bl-md bg-surface px-3.5 py-2.5 shadow-sm", Markdown.view(text))
    case Block.Process(steps)        => process(key, Val(steps), live, ctx)
    case Block.Ask(c, entry)         => askBlock(entry, c)
    case Block.Approval(c, entry)    => approvalBlock(entry, c)
    case Block.Compaction(summary, at) =>
      val o = open(key)
      div(
        cls := "self-stretch border-y border-dashed border-separator py-1.5 text-sm text-muted",
        button(
          tpe := "button",
          cls := "flex w-full items-center justify-center gap-2",
          onClick --> (_ => o.update(!_)),
          s"以上内容已压缩 · ${Format.time(at)}",
          Fold.chevron(o.signal)
        ),
        child.maybe <-- o.signal.map(x => Option.when(x)(div(cls := "pt-2 text-foreground", Markdown.view(summary))))
      )
    case Block.Notice(kind, text, at) =>
      kind match
        case NoticeKind.Stopped => note("CircleStop", if text.isEmpty then "已停止" else text)
        case NoticeKind.Failed  => div(cls := "flex flex-col gap-1 self-stretch rounded-xl bg-danger-soft p-3 text-sm text-danger-soft-foreground", div(s"运行失败了（${Format.time(at)}）"), pre(cls := Ui.CodeBlock, text))
        case NoticeKind.Info    => note("Info", text)
    case Block.Interrupted => note("CircleStop", "已停止（生成到一半）")

  /** 时间线条目 → 带键的展示块（键在数据刷新间稳定，用来复用 DOM 与记住展开状态）。 */
  def keyed(items: List[TimelineItem], ctx: TranscriptCtx, keyPrefix: String = ""): List[(String, Block)] =
    val raw = foldCheckIns(groupSteps(items.flatMap(blocks), ctx.threadOf))
    val seen = mutable.Map.empty[String, Int]
    raw.map { b =>
      val base = b match
        case Block.Process(Step(c, _) :: _)      => s"p:${c.id}"
        case Block.Ask(c, _)                     => s"ask:${c.id}"
        case Block.Approval(c, _)                => s"appr:${c.id}"
        case Block.Letter(_, _, _, at)           => s"l:$at"
        case Block.Event(_, _, at)               => s"e:$at"
        case Block.CheckIns(k, cs)               => s"c:${k.label}:${cs.head._2}"
        case Block.Compaction(_, at)             => s"cp:$at"
        case Block.Notice(_, _, at)              => s"n:$at"
        case Block.Context(_, at)                => s"ctx:$at"
        case Block.Assistant(t)                  => s"a:${t.take(60).hashCode}"
        case other                               => other.productPrefix
      val n = seen.updateWith(base)(c => Some(c.fold(0)(_ + 1))).get
      (s"$keyPrefix$base#$n", b)
    }

  /** 一串块：每块按键和种类复用（展开状态记在页面里，不丢）。工具调用组接着按调用复用，其余块只在块本身变了时重画。 */
  def view(blocks: Signal[List[(String, Block)]], live: Boolean, ctx: Signal[TranscriptCtx]): HtmlElement =
    div(
      cls := "flex flex-col gap-3",
      children <-- blocks.splitSeq((k, b) => (k, b.ordinal)) { s =>
        val (key, first) = s.now()
        div(
          cls := "flex flex-col",
          first match
            // 切分的键里带了块的种类，这里的块始终是 Process
            case Block.Process(_) => process(key, s.map { case (_, Block.Process(st)) => st; case _ => Nil }, live, ctx)
            case _                => child <-- s.map(_._2).distinct.map(block(key, _, live, ctx))
        )
      }
    )

  /** 没有被任何委派调用对上的 thread（如调用在压缩前、或参数对不上），列在最后。 */
  def unlinkedThreads(items: Signal[List[TimelineItem]], ctx: Signal[TranscriptCtx]): Modifier[HtmlElement] =
    val rest = items.combineWith(ctx).map { (its, x) =>
      val calls  = its.flatMap(_.entry match
        case EntryView.Reply(parts, _, _, _) => parts.collect { case PartView.Call(c) => c }
        case _                               => Nil
      )
      val linked = calls.flatMap(x.threadOf).map(_.id).toSet
      x.threads.filterNot(t => linked(t.id))
    }
    child.maybe <-- rest.map(_.nonEmpty).distinct.map(shown =>
      Option.when(shown)(
        div(
          cls := "flex flex-col gap-1 rounded-xl border border-dashed border-separator p-3 text-sm",
          div(cls := "flex items-center gap-1.5 text-muted", Icon("GitBranch", "size-3.5"), "开出的 thread"),
          threadLinks(rest)
        )
      )
    )

  /** 排队中的消息（运行中发来的，下一次请求模型前一起交给它）。 */
  def queued(q: QueuedView): HtmlElement =
    q.source match
      case SourceView.Event(k) => collapsible(s"q:${q.id}", span(cls := "truncate", q.text.linesIterator.nextOption().getOrElse("")), lead = Seq(Icon("BellDot", "size-3.5 shrink-0"), span(cls := "shrink-0", eventKind(k))))(pre(cls := Ui.CodeBlock, q.text))
      case src                 => userBubble(q.text, q.files, fromLabel(src), pending = true)
