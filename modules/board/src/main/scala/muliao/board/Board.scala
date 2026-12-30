package muliao.board

import muliao.board.store.Repo
import muliao.contract.*
import muliao.notifications.{Notice, Notifications, Target}
import muliao.platform.{AppError, GeneralSettings}
import muliao.platform.db.{Database, Tx}
import muliao.platform.events.ChangeBus
import muliao.resources.agents.Agents
import muliao.sessions.*
import muliao.sessions.store.UploadRow
import zio.*

import java.time.ZoneId

/** issue 看板：issue 与时间线、依赖、投递到 issue 会话、停滞、审核、叫停。
  *
  * 投递：每次改动在同一个写事务里记下动态、按 [[Rules.recipients]] 投进 agent 处理这个 issue 的会话（[[Sessions.deliverIn]]），
  * 提交后会话才开始跑；投不进（如 agent 已归档）记一条「没能投给」的动态，改动照常提交。上游结束时在下游记一条动态并按同一规则投递，
  * 所以下游在最后一个上游结束时收到第一封信。
  */
trait Board:
  def list(f: Filter): IO[AppError, List[IssueSummary]]
  def show(id: IssueId): IO[AppError, IssueDetail]

  /** 建一批（可以互相依赖，任一项不合法整批不建）。返回按输入顺序每项的后果（编号在 `reach.issue`）。 */
  def create(by: By, drafts: List[Draft]): IO[AppError, List[Aftermath]]

  /** 按补丁改；`message` 记成发起方的评论，与改动同一事务记下。这次改动把 issue 交给用户时必须给，它就是通知正文（见 [[Rules.remark]]）。 */
  def update(by: By, id: IssueId, p: Patch, message: Option[String] = None): IO[AppError, Aftermath]

  /** 评论（正文与附件至少有一样；附件是附件库里已有的编号，随评论投给 agent）。后果里写着投给了谁（见 [[Rules.recipients]]）。 */
  def comment(by: By, id: IssueId, text: String, fileIds: List[FileId] = Nil): IO[AppError, Aftermath]

  /** 审核通过：改成 done。 */
  def approve(id: IssueId): IO[AppError, Unit]

  /** 打回：回到 in_progress，指派给 [[Rules.returnTo]] 的 agent，理由投给它。 */
  def sendBack(id: IssueId, reason: String): IO[AppError, Unit]

  /** 叫停：停掉处理它的全部会话（不管现在指派给谁，连同开出的 thread），再改状态；有留言时记成评论并投给指派的 agent。不能在这个 issue 自己的会话里叫停。返回停下了哪些会话与改状态的后果。 */
  def stop(by: By, id: IssueId, halt: Halt): IO[AppError, Halted]

  /** 用户点「开始」：改成 in_progress 并投给指派的 agent（已在做就重新投一次）。 */
  def start(id: IssueId): IO[AppError, Unit]

  /** 用户点「换新会话」：把 `agent` 处理它的会话换下（[[Sessions.replaceIssueSession]]，要求空闲），同一事务里记一条动态并照 [[Rules.recipients]] 投递：
    * 由它在做时这条动态开出新会话，否则下一条投给它的动态再开。
    */
  def replaceSession(id: IssueId, agent: AgentId): IO[AppError, Unit]

  def delete(id: IssueId): IO[AppError, Unit]

  /** [from, to) 里对 issue 的操作（活动回顾用），按时间排：`agent` 给出时是它做的，加上用户在它负责或被指派的 issue 上做的；
    * 不给是用户与全部 agent 做的。平台自己记的不算。
    */
  def activity(agent: Option[AgentId], from: Long, to: Long): IO[AppError, List[IssueActivity]]

  /** 会话事件（在会话发事件的写事务里）：issue 会话最终失败记一条动态；一次运行结束后停滞时请 agent 表态（一次）。 */
  def onSession(e: SessionEvent): Tx[Unit]

  /** 删除 agent：它负责、被指派的 issue 置空（可重复执行）。 */
  def forgetAgent(agent: AgentId): IO[AppError, Unit]

object Board:
  /** issue 页的前端路由（交给用户的通知点开去这里）。 */
  def pageOf(id: IssueId): String = s"/issues/${id.value}"

  val layer: ZLayer[Database & ChangeBus & Sessions & Files & Notifications & Agents & GeneralSettings, Nothing, Board] =
    ZLayer {
      for
        db <- ZIO.service[Database]
        bus <- ZIO.service[ChangeBus]
        s   <- ZIO.service[Sessions]
        f   <- ZIO.service[Files]
        n   <- ZIO.service[Notifications]
        a   <- ZIO.service[Agents]
        g   <- ZIO.service[GeneralSettings]
      yield Live(db, bus, s, f, n, a, g.timezone)
    }

  private final case class Live(db: Database, bus: ChangeBus, sessions: Sessions, files: Files, notifications: Notifications, agents: Agents, zone: ZoneId)
      extends Board:

    private val now: UIO[Long] = Clock.currentTime(java.util.concurrent.TimeUnit.MILLISECONDS)

    // ---- 名字与文字 ----

    private def agentsIn(issues: List[Issue], events: List[IssueEvent]): Set[AgentId] =
      val fromIssues = issues.flatMap(i => i.owner.toList ++ i.assignedAgent.toList ++ i.createdBy.agent.toList)
      val fromEvents = events.flatMap { e =>
        e.actor.agent.toList ++ (e.activity match
          case Activity.AssigneeChanged(f, t) => (f ++ t).flatMap(_.agent).toList
          case Activity.OwnerChanged(f, t)    => (f ++ t).toList
          case Activity.DeliveryFailed(a, _)  => List(a)
          case Activity.SessionReplaced(a, _) => List(a)
          case _                              => Nil
        )
      }
      (fromIssues ++ fromEvents).toSet

    private def render(issues: List[Issue], events: List[IssueEvent]): UIO[Render] =
      agents.names(agentsIn(issues, events)).map(ns => Render(ns, zone))

    // ---- 校验 ----

    private def checkTitle(t: String): IO[AppError, Unit] =
      ZIO.fail(AppError.invalid("标题不能为空")).when(t.trim.isEmpty).unit

    private def checkOwner(o: AgentId): IO[AppError, Unit] =
      agents.get(o).filterOrFail(_.live)(AppError.invalid(s"owner ${o.value} 已删除")).unit

    /** 指派给 agent 时它得能接新工作（归档、删除的说明原因）。 */
    private def checkAssignee(a: Option[Assignee]): IO[AppError, Unit] =
      ZIO.foreachDiscard(a.flatMap(_.agent))(agents.requireActive)

    private def checkUpstream(id: IssueId, ups: List[IssueId]): Tx[Unit] =
      for
        _      <- ZIO.fail(AppError.invalid(s"#${id.value} 不能依赖自己")).when(ups.contains(id))
        found  <- Repo.statuses(ups)
        missing = ups.filterNot(found.contains)
        _      <- ZIO.fail(AppError.invalid(s"依赖的 issue 不存在：${missing.map(m => s"#${m.value}").mkString(", ")}")).when(missing.nonEmpty)
        edges  <- Repo.edges
        _ <- ZIO.foreachDiscard(Rules.cycle(edges.updated(id, ups))) { c =>
               ZIO.fail(AppError.invalid(s"依赖成环：${c.map(i => s"#${i.value}").mkString(" → ")}"))
             }
      yield ()

    // ---- 记动态、投递、通知 ----

    /** 记动态。看板上一切可见的改动都伴随动态，所以「看板变了」的广播就在这里登记（删除 issue 除外，见 [[delete]]）。 */
    private def record(issue: IssueId, actor: Actor, activities: List[Activity]): Tx[List[IssueEvent]] =
      now.flatMap(t => ZIO.foreach(activities)(Repo.addEvent(issue, t, actor, _))) <* bus.publishAfterCommit(Topic.Issues)

    /** 上游变了（结束与否变了、被删了）：下游记一条动态并按同一规则投递，返回下游的去向。 */
    private def upstreamChanged(by: By, downstream: IssueId, activity: Activity): Tx[Reach] =
      for
        down <- Repo.require(downstream)
        t    <- now
        _    <- Repo.save(down.copy(updatedAt = t))
        evs  <- record(downstream, by.actor, List(activity))
        to   <- dispatch(by, down, evs)
      yield to

    /** 不投递时一个 issue 的去向（按事务里当时的状态）。 */
    private def reachOf(i: Issue): Tx[Reach] =
      Repo.statuses(i.dependsOn).map(st => Reach(i.id, Rules.handling(i, st.get), None))

    /** 把这批动态投给该收的 agent（[[Rules.recipients]]；`attached`：这批动态带的附件，已在事务外查到），
      * 返回去向：由谁处理、投给了谁、各自投没投进（投不进的时间线上也有记）。附件跟着整批投：带附件的（建 issue、评论）每批只有这一条动态。
      */
    private def dispatch(by: By, issue: Issue, events: List[IssueEvent], attached: List[UploadRow] = Nil): Tx[Reach] =
      for
        st     <- Repo.statuses(issue.dependsOn)
        all    <- Repo.eventsOf(issue.id)
        h       = Rules.handling(issue, st.get)
        targets = Rules.recipients(h, issue, by, events.map(_.activity), all)
        r      <- render(List(issue), events)
        sent   <- ZIO.foreach(targets) { a =>
                    sessions
                      .deliverIn(Address.IssueOf(a, issue.id, s"#${issue.id.value} ${issue.title}"), Source.Issue(issue.id), r.letter(issue, st.get, events), attached)
                      .zipRight(Repo.clearNudge(issue.id, a))
                      .as(a -> (Delivery.Delivered: Delivery))
                      .catchSome { case AppError.Domain(_, why) =>
                        record(issue.id, Actor.System(None), List(Activity.DeliveryFailed(a, why))).as(a -> Delivery.Failed(why))
                      }
                  }
      yield Reach(issue.id, h, Some(sent))

    /** 状态变了时各下游的去向。「结束与否」变了的，在每个下游记一条动态并投递（最后一个上游结束时下游收到第一封信）；
      * 没变的（如 in_progress → in_review）下游不受影响，只算去向。状态没变不涉及下游。
      */
    private def downstreamAfter(by: By, before: IssueStatus, after: Issue): Tx[List[Reach]] =
      if before == after.status then ZIO.succeed(Nil)
      else
        Repo.downstream(after.id).flatMap(ZIO.foreach(_) { d =>
          if before.finished != after.status.finished then upstreamChanged(by, d, Activity.UpstreamChanged(after.id, before, after.status))
          else Repo.require(d).flatMap(reachOf)
        })

    /** 这次改动带的说明记成哪条动态（见 [[Rules.remark]]；交接没带说明就拒绝）。 */
    private def remark(by: By, before: Option[Issue], after: Issue, said: Option[String]): IO[AppError, Option[Activity]] =
      ZIO.fromEither(Rules.remark(before, after, by, said)).mapError(AppError.invalid)

    /** 这一批里有交接就通知用户：正文是交接带的说明，点开去 issue 页（可直接通过、打回）。返回通知了没有。 */
    private def announce(after: Issue, activities: List[Activity]): Tx[Boolean] =
      ZIO.foreach(activities.collectFirst { case Activity.HandedOver(note) => note }) { note =>
        notifications.notifyIn(Notice(Rules.handoverTitle(after), note, Target.Page(pageOf(after.id))))
      }.map(_.isDefined)

    /** 改一个 issue 的通用流程：发起方的说明 `said` 记成交接或评论（交接没带说明就拒绝，什么都不写）、写回、记动态、下游、
      * 交接的通知、投递。返回这次改动的后果（什么都没变时只有当前的去向）。
      */
    private def apply(
        by: By,
        before: Issue,
        after0: Issue,
        changes: List[Activity],
        said: Option[String] = None,
        attached: List[UploadRow] = Nil
    ): Tx[Aftermath] =
      for
        t    <- now
        after = after0.copy(updatedAt = t)
        note <- remark(by, Some(before), after, said)
        all   = changes ++ note
        out <- if all.isEmpty then reachOf(before).map(Aftermath(_, notifiedUser = false, Nil))
               else
                 for
                   _     <- Repo.save(after)
                   evs   <- record(after.id, by.actor, all)
                   downs <- downstreamAfter(by, before.status, after)
                   told  <- announce(after, all)
                   reach <- dispatch(by, after, evs, attached)
                 yield Aftermath(reach, told, downs)
      yield out

    // ---- 读 ----

    private def summaries(issues: List[Issue], statusOf: IssueId => Option[IssueStatus], ns: AgentId => String): IO[AppError, List[IssueSummary]] =
      for
        links  <- sessions.issueSessions(issues.filter(_.assignedAgent.isDefined).map(_.id))
        byPair  = links.map(l => (l.issue, l.agent) -> l.session).toMap
        states <- sessions.states(links.map(_.session))
      yield issues.map { i =>
        val state = i.assignedAgent.flatMap(a => byPair.get((i.id, a))).flatMap(states.get)
        IssueSummary(
          id = i.id,
          title = i.title,
          status = i.status,
          priority = i.priority,
          owner = i.owner,
          ownerName = i.owner.map(o => ns(o)),
          assignee = i.assignee,
          assigneeName = i.assignee.map {
            case Assignee.User     => Assignee.UserKey
            case Assignee.Agent(a) => ns(a)
          },
          assigneeState = state,
          stalled = Rules.stalled(Rules.handling(i, statusOf), state),
          dependsOn = i.dependsOn,
          waitingOn = Rules.waitingOn(i, statusOf),
          updatedAt = i.updatedAt
        )
      }

    def list(f: Filter): IO[AppError, List[IssueSummary]] =
      for
        all <- db.read(Repo.all)
        st   = all.map(i => i.id -> i.status).toMap
        sel  = all.filter(f.accepts)
        ns  <- agents.names(agentsIn(sel, Nil))
        out <- summaries(sel, st.get, ns)
      yield out

    def show(id: IssueId): IO[AppError, IssueDetail] =
      for
        (issue, events, downs) <- db.read(Repo.require(id).zip(Repo.eventsOf(id)).zip(Repo.downstream(id)))
        ups   <- db.read(Repo.links(issue.dependsOn))
        blk   <- db.read(Repo.links(downs))
        st     = ups.map(l => l.id -> l.status).toMap
        ns    <- agents.names(agentsIn(List(issue), events))
        r      = Render(ns, zone)
        sum   <- summaries(List(issue), st.get, ns).map(_.head)
        links <- sessions.sessionsOfIssue(id)
        lns   <- agents.names(links.map(_.agent).toSet)
        uploads  <- files.lookup(events.flatMap(_.activity.attached))
      yield
        IssueDetail(
          summary = sum,
          description = issue.description,
          createdBy = r.actor(issue.createdBy),
          createdAt = issue.createdAt,
          dependsOn = ups,
          blocks = blk,
          events = events.map { e =>
            val (text, body) = r.activity(e.activity)
            IssueEventView(e.id, e.at, r.actor(e.actor), e.actor.where, text, body, e.activity.attached.flatMap(uploads.get).map(Timeline.file))
          },
          sessions = links.map(l => IssueSessionView(l.agent, lns(l.agent), l.session, l.role, l.state, l.contextTokens, l.lastActive))
        )

    def activity(agent: Option[AgentId], from: Long, to: Long): IO[AppError, List[IssueActivity]] =
      for
        events <- db.read(Repo.eventsBetween(from, to))
        mine   <- ZIO.foreach(agent)(a => db.read(Repo.ofAgent(a))).map(_.map(_.toSet))
        picked  = events.filter { e =>
                    (e.actor, agent) match
                      case (Actor.System(_), _)           => false
                      case (_, None)                      => true
                      case (Actor.Agent(id, _), Some(a))  => id == a
                      case (Actor.User, Some(_))          => mine.exists(_(e.issue))
                  }
        order   = picked.map(_.issue).distinct
        titles <- db.read(Repo.links(order)).map(_.map(l => l.id -> l.title).toMap)
        r      <- render(Nil, picked)
      yield
        val byIssue = picked.groupBy(_.issue)
        order.map { id =>
          val es = byIssue(id)
          IssueActivity(
            issue = id,
            title = titles.getOrElse(id, ""),
            count = es.size,
            first = es.head.at,
            last = es.last.at,
            statuses = IssueActivity.path(es.collect { case IssueEvent(_, _, _, _, Activity.StatusChanged(f, t)) => (f, t) }),
            assignees = IssueActivity.path(es.collect { case IssueEvent(_, _, _, _, Activity.AssigneeChanged(f, t)) => (r.assignee(f), r.assignee(t)) }),
            events = es.flatMap { e =>
              e.activity match
                case Activity.StatusChanged(_, _) | Activity.AssigneeChanged(_, _) if e.actor != Actor.User => None
                case a =>
                  val (text, body) = r.activity(a)
                  Some(IssueActivity.Event(e.at, e.actor, r.actor(e.actor), text, body))
            }
          )
        }

    // ---- 写 ----

    def create(by: By, drafts: List[Draft]): IO[AppError, List[Aftermath]] =
      val keys = drafts.flatMap(_.key)
      for
        _ <- ZIO.fail(AppError.invalid("至少要有一项")).when(drafts.isEmpty)
        _ <- ZIO.fail(AppError.invalid(s"键重复：${keys.diff(keys.distinct).distinct.mkString(", ")}")).when(keys.distinct.size != keys.size)
        _ <- ZIO.foreachDiscard(drafts) { d =>
               val unknown = d.dependsOn.collect { case Upstream.Key(k) if !keys.contains(k) => k }
               checkTitle(d.title) *> checkOwner(d.owner) *> checkAssignee(d.assignee) *>
                 ZIO.fail(AppError.invalid(s"「${d.title}」依赖的键不在这一批里：${unknown.mkString(", ")}")).when(unknown.nonEmpty)
             }
        keyGraph = drafts.flatMap(d => d.key.map(k => k -> d.dependsOn.collect { case Upstream.Key(u) => u })).toMap
        _ <- ZIO.foreachDiscard(Rules.cycle(keyGraph))(c => ZIO.fail(AppError.invalid(s"这一批的依赖成环：${c.mkString(" → ")}")))
        attached <- ZIO.foreach(drafts)(d => files.find(d.files.distinct))
        out <- db.write(
                 for
                   t   <- now
                   ids <- ZIO.foreach(drafts)(d =>
                            Repo.insert(Issue(IssueId.wrap(1L), d.title.trim, d.description, d.status, d.priority, Some(d.owner), d.assignee, Nil, by.actor, t, t))
                          )
                   byKey = drafts.zip(ids).flatMap((d, id) => d.key.map(_ -> id)).toMap
                   issues <- ZIO.foreach(drafts.zip(ids)) { (d, id) =>
                               val ups = d.dependsOn.map {
                                 case Upstream.Existing(i) => i
                                 case Upstream.Key(k)      => byKey(k)
                               }.distinct.sortBy(_.value)
                               val issue = Issue(id, d.title.trim, d.description, d.status, d.priority, Some(d.owner), d.assignee, ups, by.actor, t, t)
                               checkUpstream(id, ups.filterNot(ids.contains)).as(issue)
                             }
                   _ <- ZIO.foreachDiscard(issues)(Repo.save)
                   out <- ZIO.foreach(issues.zip(attached)) { (i, rows) =>
                            for
                              // 建时直接交给用户：描述就是交接的说明；不是交接时描述不另记成评论
                              note  <- remark(by, None, i, Some(i.description))
                              all    = Activity.Created(rows.map(_.id)) :: note.collect { case h: Activity.HandedOver => h }.toList
                              evs   <- record(i.id, by.actor, all)
                              told  <- announce(i, all)
                              reach <- dispatch(by, i, evs, attached = rows)
                            yield Aftermath(reach, told, Nil)
                          }
                 yield out
               )
      yield out

    def update(by: By, id: IssueId, p: Patch, message: Option[String]): IO[AppError, Aftermath] =
      db.write(
        for
          before          <- Repo.require(id)
          (after, changes) = Rules.diff(before, p)
          _               <- ZIO.foreachDiscard(p.title)(checkTitle)
          _               <- ZIO.foreachDiscard(p.owner.filterNot(before.owner.contains))(checkOwner)
          _               <- checkAssignee(after.assignee).when(after.assignee != before.assignee)
          _               <- checkUpstream(id, after.dependsOn).when(after.dependsOn != before.dependsOn)
          out             <- apply(by, before, after.copy(title = after.title.trim), changes, said = message)
        yield out
      )

    def comment(by: By, id: IssueId, text: String, fileIds: List[FileId]): IO[AppError, Aftermath] =
      for
        _    <- ZIO.fail(AppError.invalid("评论不能为空：正文和附件至少要有一样")).when(text.trim.isEmpty && fileIds.isEmpty)
        rows <- files.find(fileIds.distinct)
        to   <- db.write(Repo.require(id).flatMap(i => apply(by, i, i, List(Activity.Commented(text, rows.map(_.id))), attached = rows)))
      yield to

    private def reviewed(i: Issue): IO[AppError, Unit] = ZIO.fromEither(Rules.reviewable(i)).mapError(AppError.conflict)

    def approve(id: IssueId): IO[AppError, Unit] =
      db.write(
        for
          i <- Repo.require(id)
          _ <- reviewed(i)
          after = i.copy(status = IssueStatus.Done)
          _ <- apply(By.user, i, after, List(Activity.Approved, Activity.StatusChanged(i.status, after.status)))
        yield ()
      )

    def sendBack(id: IssueId, reason: String): IO[AppError, Unit] =
      for
        _ <- ZIO.fail(AppError.invalid("打回要写理由")).when(reason.trim.isEmpty)
        _ <- db.write(
               for
                 i      <- Repo.require(id)
                 _      <- reviewed(i)
                 events <- Repo.eventsOf(id)
                 to     <- ZIO.fromOption(Rules.returnTo(i, events)).orElseFail(AppError.conflict(s"#${id.value} 找不到可以交回的 agent（没有 owner）"))
                 _      <- agents.requireActive(to)
                 after   = i.copy(status = IssueStatus.InProgress, assignee = Some(Assignee.Agent(to)))
                 _ <- apply(
                        By.user,
                        i,
                        after,
                        List(Activity.SentBack(reason), Activity.StatusChanged(i.status, after.status), Activity.AssigneeChanged(i.assignee, after.assignee))
                      )
               yield ()
             )
      yield ()

    def stop(by: By, id: IssueId, halt: Halt): IO[AppError, Halted] =
      for
        _      <- ZIO.fail(AppError.invalid("不能在这个 issue 自己的会话里叫停它：要改状态用 issue_update")).when(by.inIssue.contains(id))
        i      <- db.read(Repo.require(id))
        // 交接没带说明在停会话之前就拒绝（事务里会再按当时的 issue 判一次）
        _      <- remark(by, Some(i), i.copy(status = halt.status), halt.message)
        links  <- sessions.issueSessions(List(id))
        // 停这个 issue 的全部会话（连同开出的 thread），不只现在指派的 agent 的：改过指派、指派给用户后，原先的会话开出的 thread 可能还在跑（#2486）。
        // 停会话与改 issue、投叫停留言同一事务提交；留言写在停止之后，不会被停止丢弃
        (stopped, out) <- sessions.stopWith(links.map(_.session), halted(by, id, halt))
      yield Halted(stopped, out)

    /** 叫停后 issue 的改动：记叫停、改状态、留言（投给指派的 agent，见 [[Rules.recipients]]）。 */
    private def halted(by: By, id: IssueId, halt: Halt): Tx[Aftermath] =
      for
        i      <- Repo.require(id)
        after   = i.copy(status = halt.status)
        changes = List(Some(Activity.Stopped), Option.when(i.status != after.status)(Activity.StatusChanged(i.status, after.status))).flatten
        out    <- apply(by, i, after, changes, said = halt.message)
      yield out

    def start(id: IssueId): IO[AppError, Unit] =
      db.write(
        for
          i  <- Repo.require(id)
          _  <- ZIO.fromOption(i.assignedAgent).orElseFail(AppError.invalid(s"#${id.value} 没有指派给 agent，先指派再开始"))
          _  <- checkAssignee(i.assignee)
          st <- Repo.statuses(i.dependsOn)
          waiting = Rules.waitingOn(i, st.get)
          _  <- ZIO.fail(AppError.invalid(s"#${id.value} 还在等上游 ${waiting.map(w => s"#${w.value}").mkString(", ")} 结束")).when(waiting.nonEmpty)
          after = i.copy(status = IssueStatus.InProgress)
          _  <- apply(By.user, i, after, List(Some(Activity.Started), Option.when(i.status != after.status)(Activity.StatusChanged(i.status, after.status))).flatten)
        yield ()
      )

    def replaceSession(id: IssueId, agent: AgentId): IO[AppError, Unit] =
      db.read(Repo.require(id)) *>
        sessions.replaceIssueSession(agent, id, old => Repo.require(id).flatMap(i => apply(By.user, i, i, List(Activity.SessionReplaced(agent, old))))).unit

    /** 删掉的 issue 连同动态一起没了，不经 [[record]]，自己广播。 */
    def delete(id: IssueId): IO[AppError, Unit] =
      db.write(
        for
          _     <- Repo.require(id)
          downs <- Repo.downstream(id)
          _     <- Repo.delete(id)
          _     <- ZIO.foreachDiscard(downs)(d => upstreamChanged(By.user, d, Activity.UpstreamDeleted(id)))
          _     <- bus.publishAfterCommit(Topic.Issues)
        yield ()
      )

    // ---- 会话事件 ----

    /** 在会话发事件的写事务里处理（与会话的收尾一起提交）。 */
    def onSession(e: SessionEvent): Tx[Unit] = e match
      case SessionEvent.Settled(_, agent, Origin.Issue(i), Outcome.Answered(_), _) => nudge(i, agent)
      case SessionEvent.Settled(s, _, Origin.Issue(i), Outcome.Failed(err), _) =>
        Repo.get(i).flatMap(ZIO.foreachDiscard(_) { _ =>
          record(i, Actor.System(Some(s)), List(Activity.SessionFailed(err)))
        })
      case _ => ZIO.unit

    /** issue 会话做完一段工作（回到空闲、没有在等的事）后，issue 还该它处理：请它表态，直到下次有动态投给它之前只请一次。
      * 「空闲」就是这个事件本身（事件发出时驱动还没退出，不再另查工作状态）。投不进（agent 已归档等）只记日志：
      * 投信失败时还没写任何东西，会话的收尾照常提交。
      */
    private def nudge(id: IssueId, agent: AgentId): Tx[Unit] =
      Repo.get(id).flatMap(ZIO.foreachDiscard(_) { i =>
        for
          st    <- Repo.statuses(i.dependsOn)
          asked <- Repo.nudged(id, agent)
          r     <- render(List(i), Nil)
          _ <- ZIO.when(Rules.handling(i, st.get).worker.contains(agent) && !asked) {
                 (sessions.deliverIn(Address.IssueOf(agent, id, s"#${id.value} ${i.title}"), Source.Issue(id), r.nudge(i)) *> Repo.markNudged(id, agent))
                   .catchSome { case e: AppError.Domain => ZIO.logWarning(s"#${id.value} 没能请它表态：${e.message}") }
               }
        yield ()
      })

    def forgetAgent(agent: AgentId): IO[AppError, Unit] =
      db.write(
        for
          ids <- Repo.ofAgent(agent)
          _ <- ZIO.foreachDiscard(ids) { id =>
                 for
                   i    <- Repo.require(id)
                   after = i.copy(owner = i.owner.filterNot(_ == agent), assignee = i.assignee.filterNot(_.agent.contains(agent)))
                   (_, changes) = Rules.diff(i, Patch(assignee = Some(after.assignee)))
                   ownerChange  = Option.when(after.owner != i.owner)(Activity.OwnerChanged(i.owner, after.owner))
                   t    <- now
                   _    <- Repo.save(after.copy(updatedAt = t))
                   _    <- record(id, Actor.System(None), ownerChange.toList ++ changes)
                 yield ()
               }
          _ <- Repo.clearNudgesOf(agent)
        yield ()
      )
