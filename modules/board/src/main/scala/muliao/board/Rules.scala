package muliao.board

import muliao.contract.*
import muliao.contract.WorkState

import java.time.{Instant, ZoneId}
import java.time.format.DateTimeFormatter

/** 看板的规则，都是纯函数：谁在处理、投给谁、停滞、改动成哪些动态、交给用户、用户的话回到谁、依赖成环。 */
object Rules:

  /** 还没结束的上游。`statusOf` 缺的（理论上不会：删 issue 时一并去掉依赖）当作已结束。 */
  def waitingOn(i: Issue, statusOf: IssueId => Option[IssueStatus]): List[IssueId] =
    i.dependsOn.filter(d => statusOf(d).exists(!_.finished))

  /** 现在由谁处理：已结束的不管指派；指派给 agent 且 in_progress 时，上游都结束了就是它在处理，否则在等上游。 */
  def handling(i: Issue, statusOf: IssueId => Option[IssueStatus]): Handling =
    if i.status.finished then Handling.Closed(i.status)
    else i.assignee match
      case None                => Handling.Unassigned
      case Some(Assignee.User) => Handling.WithUser
      case Some(Assignee.Agent(a)) =>
        if i.status != IssueStatus.InProgress then Handling.Parked(a, i.status)
        else
          waitingOn(i, statusOf) match
            case Nil  => Handling.Worked(a)
            case ups  => Handling.Waiting(a, ups.flatMap(u => statusOf(u).map(u -> _)))

  /** 该有人处理却没人在处理：它的 issue 会话空闲或还没有。 */
  def stalled(h: Handling, session: Option[WorkState]): Boolean =
    h.worker.isDefined && session.forall(_ == WorkState.Idle)

  /** 一批动态投给谁：有 agent 在处理就投给它（它在自己的 issue 会话里做的不投回）。没人处理时：带留言的叫停投给指派的 agent
    * （让它照留言收尾），用户的评论按 [[returnTo]] 投。`history`：这个 issue 的全部动态（含这一批）。
    */
  def recipients(h: Handling, i: Issue, by: By, activities: List[Activity], history: List[IssueEvent]): List[AgentId] =
    val commented = activities.exists {
      case Activity.Commented(_, _) => true
      case _                        => false
    }
    h.worker match
      case Some(a) => if by.isOwnWork(a, i.id) then Nil else List(a)
      case None =>
        val toAssignee = Option.when(commented && activities.contains(Activity.Stopped))(i.assignedAgent).flatten
        val toReturn   = Option.when(commented && by.actor == Actor.User)(returnTo(i, history)).flatten
        (toAssignee.toList ++ toReturn).distinct

  /** 按补丁改，得到改后的 issue 与每个字段一条动态（没变的字段不记）。 */
  def diff(i: Issue, p: Patch): (Issue, List[Activity]) =
    val after = i.copy(
      title = p.title.getOrElse(i.title),
      description = p.description.getOrElse(i.description),
      status = p.status.getOrElse(i.status),
      priority = p.priority.getOrElse(i.priority),
      owner = p.owner.orElse(i.owner),
      assignee = p.assignee.getOrElse(i.assignee),
      dependsOn = p.dependsOn.map(_.distinct.sortBy(_.value)).getOrElse(i.dependsOn)
    )
    def changed[A](get: Issue => A)(make: (A, A) => Activity): Option[Activity] =
      Option.when(get(i) != get(after))(make(get(i), get(after)))
    val activities = List(
      changed(_.title)(Activity.TitleChanged(_, _)),
      changed(_.description)((_, _) => Activity.DescriptionChanged),
      changed(_.status)(Activity.StatusChanged(_, _)),
      changed(_.priority)(Activity.PriorityChanged(_, _)),
      changed(_.owner)(Activity.OwnerChanged(_, _)),
      changed(_.assignee)(Activity.AssigneeChanged(_, _)),
      changed(_.dependsOn.toSet)((_, _) => Activity.DependsChanged(i.dependsOn, after.dependsOn))
    ).flatten
    (after, activities)

  /** 这次改动（`before` 为 None 是新建）带的说明 `said` 记成哪条动态：把 issue 交给了用户（不是用户自己改的、改后指派给用户且没结束，
    * 并且指派或状态变了）就是一条交接 [[Activity.HandedOver]]，没带说明为 Left；不是交接就是普通评论，没带为空。
    */
  def remark(before: Option[Issue], after: Issue, by: By, said: Option[String]): Either[String, Option[Activity]] =
    val note   = said.filter(_.trim.nonEmpty)
    val handed = by.actor != Actor.User && after.assignee.contains(Assignee.User) && !after.status.finished &&
      before.forall(b => !b.assignee.contains(Assignee.User) || b.status != after.status)
    if handed then
      note.map(Activity.HandedOver(_)).toRight(
        s"把 #${after.id.value} 交给用户要写明要他做什么（改动或叫停时给 message，建 issue 时写在 description），它就是推给用户的通知正文；这次什么都没改"
      ).map(Some(_))
    else Right(note.map(Activity.Commented(_)))

  /** 交给用户的通知标题：交审是「待你审核」，其余（blocked、backlog 等）是「等你处理」。 */
  def handoverTitle(i: Issue): String =
    val ask = i.status match
      case IssueStatus.InReview => "待你审核"
      case _                    => "等你处理"
    s"#${i.id.value} $ask：${i.title}"

  /** 用户的话（评论、打回）回到哪个 agent：issue 在用户手上时给最近一次交接的 agent；不在用户手上，或没有交接记录，给 owner。 */
  def returnTo(i: Issue, history: List[IssueEvent]): Option[AgentId] =
    val handedBy = i.assignee match
      case Some(Assignee.User) =>
        history.reverseIterator.collectFirst { case IssueEvent(_, _, _, Actor.Agent(a, _), Activity.HandedOver(_)) => a }
      case _ => None
    handedBy.orElse(i.owner)

  /** 审核（通过、打回）只对当前指派给用户、还没结束的 issue 有效，防过时的操作覆盖。 */
  def reviewable(i: Issue): Either[String, Unit] =
    if !i.assignee.contains(Assignee.User) then Left(s"#${i.id.value} 现在没有指派给你（可能已被别人处理），没有改")
    else if i.status.finished then Left(s"#${i.id.value} 已经是 ${i.status.label}，没有改")
    else Right(())

  /** 依赖图里的一个环（首尾相同的路径），没有为 None。`edges`：每个点依赖哪些点。 */
  def cycle[A](edges: Map[A, Seq[A]]): Option[List[A]] =
    // 深度优先：`path` 是当前路径（逆序），`done` 是已查完、确认不在环上的点
    def visit(a: A, path: List[A], onPath: Set[A], done: Set[A]): Either[List[A], Set[A]] =
      if onPath(a) then Left((a :: path.takeWhile(_ != a) ::: List(a)).reverse)
      else if done(a) then Right(done)
      else
        edges.getOrElse(a, Nil).foldLeft[Either[List[A], Set[A]]](Right(done)) { (acc, b) =>
          acc.flatMap(d => visit(b, a :: path, onPath + a, d))
        }.map(_ + a)
    edges.keys.foldLeft[Either[List[A], Set[A]]](Right(Set.empty))((acc, a) => acc.flatMap(d => visit(a, Nil, Set.empty, d))).left.toOption

/** 动态、issue 摘要的文字写法（时间线、投给 agent 的信、issue_show 共用）。 */
final class Render(names: AgentId => String, zone: ZoneId):
  private val fmt = DateTimeFormatter.ofPattern("yyyy-MM-dd HH:mm").withZone(zone)

  def time(at: Long): String = fmt.format(Instant.ofEpochMilli(at))

  def actor(a: Actor): String = a match
    case Actor.User         => "用户"
    case Actor.System(_)    => "平台"
    case Actor.Agent(id, _) => names(id)

  def assignee(a: Option[Assignee]): String = a match
    case None                    => "无"
    case Some(Assignee.User)     => Assignee.UserKey
    case Some(Assignee.Agent(i)) => names(i)

  def owner(o: Option[AgentId]): String = o.fold("无")(names)

  private def ids(xs: List[IssueId]): String = if xs.isEmpty then "无" else xs.map(i => s"#${i.value}").mkString(", ")

  /** 一条动态：一句话与正文（评论、打回理由、错误）。 */
  def activity(a: Activity): (String, Option[String]) = a match
    case Activity.Created(_)               => ("建了这个 issue", None)
    case Activity.Commented(t, _)          => ("评论", Some(t).filter(_.trim.nonEmpty))
    case Activity.HandedOver(n)            => ("交给用户", Some(n))
    case Activity.StatusChanged(f, t)      => (s"把状态从 ${f.label} 改成 ${t.label}", None)
    case Activity.AssigneeChanged(f, t)    => (s"把指派从 ${assignee(f)} 改成 ${assignee(t)}", None)
    case Activity.PriorityChanged(f, t)    => (s"把优先级从 ${f.label} 改成 ${t.label}", None)
    case Activity.TitleChanged(f, t)       => (s"把标题从「$f」改成「$t」", None)
    case Activity.DescriptionChanged       => ("改了描述", None)
    case Activity.OwnerChanged(f, t)       => (s"把 owner 从 ${owner(f)} 改成 ${owner(t)}", None)
    case Activity.DependsChanged(f, t)     => (s"把依赖从 ${ids(f)} 改成 ${ids(t)}", None)
    case Activity.UpstreamChanged(u, f, t) => (s"把依赖 #${u.value} 的状态从 ${f.label} 改成 ${t.label}", None)
    case Activity.UpstreamDeleted(u)       => (s"删除了依赖 #${u.value}，对它的依赖随之去掉", None)
    case Activity.Approved                 => ("审核通过", None)
    case Activity.SentBack(r)              => ("打回", Some(r))
    case Activity.Started                  => ("点了开始", None)
    case Activity.Stopped                  => ("叫停了处理它的会话", None)
    case Activity.SessionReplaced(a, old) =>
      (
        s"让 ${names(a)} 换新会话接手",
        Some(s"新会话不带旧会话的上下文，从 issue 的描述和时间线接着做；旧会话 ${old.value.take(8)} 保留，要查细节用 session_read。")
      )
    case Activity.SessionFailed(e)         => ("记下：issue 会话最终失败，不自动重投（会话页可重试）", Some(e))
    case Activity.DeliveryFailed(a, r)     => (s"没能投给 ${names(a)}：$r", None)

  /** 投给 agent 的信里的一条动态（正文缩进跟在下面）；带的附件随信附上，这里只注明个数。 */
  def line(e: IssueEvent): String =
    val (text, body) = activity(e.activity)
    val n            = e.activity.attached.size
    val head         = s"- [${time(e.at)}] ${actor(e.actor)} $text" + (if n > 0 then s"（附 $n 个文件，见本条消息的附件）" else "")
    body.fold(head)(b => head + "：\n" + b.linesIterator.map("  " + _).mkString("\n"))

  /** 一个 issue 的去向：由谁处理（不处理的说平时的动态要满足什么才投），这次记了动态时投给了谁、投不进谁。 */
  def reach(r: Reach): String =
    val state = r.handling match
      case Handling.Closed(s)  => s"已 ${s.label}"
      case Handling.Worked(a)  => s"${names(a)} 在处理"
      case Handling.Waiting(a, ups) =>
        s"指派给 ${names(a)}，等上游 ${ups.map((u, s) => s"#${u.value}（${s.label}）").mkString("、")}都结束（done 或 cancelled）才会把动态投给它"
      case Handling.Parked(a, s) => s"指派给 ${names(a)}，状态 ${s.label}：改成 in_progress 才会把平时的动态投给它"
      case Handling.WithUser     => "在用户手上"
      case Handling.Unassigned   => "没有指派，没人处理"
    val sent = r.sent.toList.flatMap { to =>
      val ok     = to.collect { case (a, Delivery.Delivered) => names(a) }
      val failed = to.collect { case (a, Delivery.Failed(why)) => s"没能投给 ${names(a)}：$why" }
      val head = (ok, r.handling.worker) match
        case (Nil, None) if failed.isEmpty => List("这次的动态没投给任何 agent，只留在时间线上")
        case (Nil, _)                      => Nil
        case (as, _)                       => List(s"这次的动态已投进 ${as.mkString("、")} 处理它的会话")
      head ++ failed
    }
    (state :: sent).mkString("；")

  /** 一次改动的后果：什么都没改时先说明；本 issue 的去向、是否通知了用户，状态变了时每个下游一行。 */
  def aftermath(a: Aftermath): String =
    val unchanged = if a.reach.sent.isEmpty then "没有改动（给的值和现在一样），什么都没记。现在：" else ""
    val self      = unchanged + reach(a.reach) + (if a.notifiedUser then "；已推送通知给用户" else "")
    (self :: a.downstream.map(d => s"下游 #${d.issue.value}：${reach(d)}")).mkString("\n")

  /** 叫停的后果：停下了哪些会话，再是改状态的后果。 */
  def halted(h: Halted): String =
    val stopped =
      if h.stopped.isEmpty then "没有在跑的会话，什么都没停"
      else s"停下了 ${h.stopped.size} 个会话（含开出的 thread）：${h.stopped.map(_.value).mkString("、")}"
    s"$stopped。现在：${aftermath(h.aftermath)}"

  /** 一行摘要：标题、状态、指派、依赖。 */
  def summary(i: Issue, statusOf: IssueId => Option[IssueStatus]): String =
    val deps = if i.dependsOn.isEmpty then "无" else i.dependsOn.map(d => s"#${d.value} (${statusOf(d).fold("?")(_.label)})").mkString(", ")
    s"${i.title} | 状态 ${i.status.label} | 指派 ${assignee(i.assignee)} | 依赖 $deps"

  /** 投给 agent 的信：一行摘要与本次动态。 */
  def letter(i: Issue, statusOf: IssueId => Option[IssueStatus], events: List[IssueEvent]): String =
    s"""issue #${i.id.value} 有新动态：${summary(i, statusOf)}
       |${events.map(line).mkString("\n")}
       |
       |全文（描述、依赖、完整时间线）用 issue_show(${i.id.value}) 看。""".stripMargin

  /** issue 会话一次运行结束后变成停滞时，请 agent 表态。 */
  def nudge(i: Issue): String =
    s"""issue #${i.id.value}（${i.title}）还是 in_progress、指派给你，但这个会话已经空闲，也没有在等的事（后台任务、委派回报、唤醒）。请表态：
       |- 做完了：issue_update 设 in_review、指派 user，message 写结果和要他审什么（有下游依赖它时设 done，下游才会开始，结果先 issue_comment 记下）；
       |- 只有用户能处理：issue_update 设 blocked、指派 user，message 写清要用户做什么；
       |- 还要等别的事：等别的 issue 结束就 issue_update 给本 issue 设 depends_on（上游 done 或 cancelled 时自动投到这里）；等后台任务、report_back 的委派，结果自己会回来；其余要隔段时间再看的用 wake_me。
       |这条只提醒一次；之后有新动态才会再投到这里。""".stripMargin
