package muliao.board

import muliao.contract.*
import zio.test.*

/** 看板规则（纯函数）：谁在处理、投给谁、停滞、改动成动态、交给用户、用户的话回到谁、审核条件、依赖成环。 */
object RulesSpec extends ZIOSpecDefault:
  private val bob   = AgentId.wrap("bob")
  private val carol = AgentId.wrap("carol")
  private val one   = IssueId.wrap(1L)
  private val two   = IssueId.wrap(2L)

  private val base = Issue(one, "t", "", IssueStatus.InProgress, Priority.Unset, Some(carol), Some(Assignee.Agent(bob)), Nil, Actor.User, 0L, 0L)

  private def ev(actor: Actor, a: Activity) = IssueEvent(0L, one, 0L, actor, a)

  /** 上游 #2 还在做时的状态表。 */
  private val twoOpen: IssueId => Option[IssueStatus] = Map(two -> IssueStatus.InReview).get
  private def h(i: Issue, statusOf: IssueId => Option[IssueStatus] = _ => None) = Rules.handling(i, statusOf)

  def spec = suite("看板规则")(
    test("谁处理：指派、状态、上游推出来") {
      val waiting = base.copy(dependsOn = List(two))
      assertTrue(
        h(base) == Handling.Worked(bob),
        h(waiting, twoOpen) == Handling.Waiting(bob, List(two -> IssueStatus.InReview)),
        h(waiting, Map(two -> IssueStatus.Done).get) == Handling.Worked(bob),
        h(base.copy(status = IssueStatus.Blocked)) == Handling.Parked(bob, IssueStatus.Blocked),
        h(base.copy(assignee = Some(Assignee.User))) == Handling.WithUser,
        h(base.copy(assignee = None)) == Handling.Unassigned,
        h(base.copy(status = IssueStatus.Done, assignee = Some(Assignee.User))) == Handling.Closed(IssueStatus.Done)
      )
    },
    test("投给谁：在做且不等上游投给指派的 agent；它在自己的 issue 会话里做的不投回；在别的会话里做的照投") {
      val inOwn   = By(Actor.Agent(bob, None), Some(one))
      val inOther = By(Actor.Agent(bob, None), Some(two))
      assertTrue(
        Rules.recipients(h(base), base, By.user, List(Activity.Commented("x")), Nil) == List(bob),
        Rules.recipients(h(base), base, inOwn, List(Activity.Commented("x")), Nil).isEmpty,
        Rules.recipients(h(base), base, inOther, List(Activity.Commented("x")), Nil) == List(bob),
        Rules.recipients(h(base), base, By(Actor.Agent(carol, None)), List(Activity.StatusChanged(IssueStatus.Backlog, IssueStatus.InProgress)), Nil) == List(bob)
      )
    },
    test("没人处理（不在做、等上游、指派给用户）：只有用户的评论投出去，在用户手上的给交给用户的 agent，其余给 owner") {
      val backlog = base.copy(status = IssueStatus.Backlog)
      val toUser  = base.copy(assignee = Some(Assignee.User))
      val waiting = base.copy(dependsOn = List(two))
      val handed  = List(ev(Actor.Agent(bob, None), Activity.HandedOver("请定")))
      assertTrue(
        Rules.recipients(h(backlog), backlog, By.user, List(Activity.Commented("x")), handed) == List(carol),
        Rules.recipients(h(waiting, twoOpen), waiting, By.user, List(Activity.Commented("x")), Nil) == List(carol),
        Rules.recipients(h(toUser), toUser, By.user, List(Activity.Commented("x")), handed) == List(bob),
        Rules.recipients(h(toUser), toUser, By.user, List(Activity.Commented("x")), Nil) == List(carol),
        Rules.recipients(h(backlog), backlog, By.user, List(Activity.PriorityChanged(Priority.Unset, Priority.High)), Nil).isEmpty,
        Rules.recipients(h(backlog), backlog, By(Actor.Agent(bob, None)), List(Activity.Commented("x")), Nil).isEmpty,
        // 带留言的叫停投给指派的 agent，不带留言的不投
        Rules.recipients(h(backlog), backlog, By(Actor.Agent(carol, None)), List(Activity.Stopped, Activity.Commented("收尾")), Nil) == List(bob),
        Rules.recipients(h(backlog), backlog, By(Actor.Agent(carol, None)), List(Activity.Stopped), Nil).isEmpty,
        // 用户带留言叫停：留言也是用户的评论，照常回到 returnTo，与投给指派的 agent 合并
        Rules.recipients(h(toUser), toUser, By.user, List(Activity.Stopped, Activity.Commented("收尾")), handed) == List(bob),
        Rules.recipients(h(backlog), backlog, By.user, List(Activity.Stopped, Activity.Commented("收尾")), Nil) == List(bob, carol)
      )
    },
    test("停滞：该有人处理、会话空闲或还没有") {
      assertTrue(
        Rules.stalled(h(base), None),
        Rules.stalled(h(base), Some(WorkState.Idle)),
        !Rules.stalled(h(base), Some(WorkState.Waiting)),
        !Rules.stalled(h(base), Some(WorkState.Running)),
        !Rules.stalled(h(base.copy(dependsOn = List(two)), twoOpen), None),
        !Rules.stalled(h(base.copy(status = IssueStatus.Blocked)), None),
        !Rules.stalled(h(base.copy(assignee = Some(Assignee.User))), None)
      )
    },
    test("改动：每个变了的字段一条动态，没变的不记；依赖按集合比较") {
      val (after, acts) = Rules.diff(
        base.copy(dependsOn = List(two)),
        Patch(title = Some("t"), status = Some(IssueStatus.InReview), assignee = Some(Some(Assignee.User)), dependsOn = Some(List(two, two)))
      )
      val (_, none) = Rules.diff(base, Patch(assignee = Some(base.assignee), priority = Some(Priority.Unset)))
      val (unassigned, un) = Rules.diff(base, Patch(assignee = Some(None)))
      assertTrue(
        acts == List(Activity.StatusChanged(IssueStatus.InProgress, IssueStatus.InReview), Activity.AssigneeChanged(Some(Assignee.Agent(bob)), Some(Assignee.User))),
        after.dependsOn == List(two),
        none.isEmpty,
        unassigned.assignee.isEmpty,
        un == List(Activity.AssigneeChanged(Some(Assignee.Agent(bob)), None))
      )
    },
    test("交给用户：agent 把指派或状态改到用户名下才算，要带说明、它就是正文，标题按状态；用户自己改的、已结束的不算") {
      val review = base.copy(status = IssueStatus.InReview, assignee = Some(Assignee.User))
      val agent  = By(Actor.Agent(bob, None))
      val say    = Some("请审报告")
      val handed = Right(Some(Activity.HandedOver("请审报告")))
      val noted  = Right(Some(Activity.Commented("请审报告")))
      assertTrue(
        Rules.remark(Some(base), review, agent, say) == handed,
        Rules.remark(None, review, agent, say) == handed,
        Rules.remark(Some(review.copy(status = IssueStatus.InProgress)), review.copy(status = IssueStatus.Blocked), agent, say) == handed,
        Rules.remark(Some(review), review.copy(priority = Priority.High), agent, say) == noted,
        Rules.remark(Some(base), review, By.user, say) == noted,
        Rules.remark(Some(base), review.copy(status = IssueStatus.Done), agent, say) == noted,
        Rules.remark(Some(base), review, agent, None).left.exists(_.contains("message")),
        Rules.remark(Some(base), review, agent, Some("  ")).isLeft,
        Rules.remark(Some(base), base.copy(priority = Priority.High), agent, None) == Right(None),
        Rules.handoverTitle(review) == "#1 待你审核：t",
        Rules.handoverTitle(review.copy(status = IssueStatus.Blocked)) == "#1 等你处理：t"
      )
    },
    test("审核：只对指派给用户、没结束的有效；用户的话回到最近把它交给用户的 agent，没有或不在用户手上就给 owner") {
      val review = base.copy(status = IssueStatus.InReview, assignee = Some(Assignee.User))
      val events = List(
        ev(Actor.Agent(carol, None), Activity.HandedOver("先看")),
        ev(Actor.User, Activity.AssigneeChanged(Some(Assignee.User), Some(Assignee.Agent(bob)))),
        ev(Actor.Agent(bob, None), Activity.HandedOver("再看")),
        // 别人只改了指派、没交接，不算
        ev(Actor.Agent(carol, None), Activity.AssigneeChanged(Some(Assignee.Agent(bob)), Some(Assignee.User)))
      )
      assertTrue(
        Rules.reviewable(review).isRight,
        Rules.reviewable(base).isLeft,
        Rules.reviewable(review.copy(status = IssueStatus.Done)).isLeft,
        Rules.returnTo(review, events).contains(bob),
        Rules.returnTo(review, Nil).contains(carol),
        Rules.returnTo(review.copy(owner = None), Nil).isEmpty,
        Rules.returnTo(base, events).contains(carol)
      )
    },
    test("依赖成环：给出首尾相同的环；无环为 None") {
      val c = Rules.cycle(Map(1 -> List(2), 2 -> List(3), 3 -> List(1), 4 -> List(1)))
      assertTrue(
        Rules.cycle(Map(1 -> List(2, 3), 2 -> List(3), 3 -> Nil)).isEmpty,
        c.exists(p => p.head == p.last && p.size == 4 && p.toSet == Set(1, 2, 3)),
        Rules.cycle(Map(1 -> List(1))).contains(List(1, 1))
      )
    },
    test("叫停去向：不能交审或完成；改方向要留言") {
      assertTrue(
        Halt.make(IssueStatus.Blocked, None).isRight,
        Halt.make(IssueStatus.InProgress, Some("  ")).isLeft,
        Halt.make(IssueStatus.InProgress, Some("改做 X")).map(_.message).contains(Some("改做 X")),
        Halt.make(IssueStatus.Done, Some("x")).isLeft,
        Halt.make(IssueStatus.InReview, None).isLeft
      )
    },
    test("后果的文字：由去向写出；没改动、已结束、叫停留言、投不进、通知用户、下游各一种说法") {
      val r = Render(a => a.value, java.time.ZoneId.of("UTC"))
      def am(reach: Reach, told: Boolean = false, downs: List[Reach] = Nil) = r.aftermath(Aftermath(reach, told, downs))
      assertTrue(
        am(Reach(one, Handling.Worked(bob), None)) == "没有改动（给的值和现在一样），什么都没记。现在：bob 在处理",
        am(Reach(one, Handling.Closed(IssueStatus.Done), Some(Nil))) == "已 done；这次的动态没投给任何 agent，只留在时间线上",
        am(Reach(one, Handling.Parked(bob, IssueStatus.Blocked), Some(List(bob -> Delivery.Delivered)))) ==
          "指派给 bob，状态 blocked：改成 in_progress 才会把平时的动态投给它；这次的动态已投进 bob 处理它的会话",
        am(Reach(one, Handling.Worked(bob), Some(List(bob -> Delivery.Failed("已归档"))))) == "bob 在处理；没能投给 bob：已归档",
        am(Reach(one, Handling.WithUser, Some(Nil)), told = true,
          List(Reach(two, Handling.Waiting(carol, List(one -> IssueStatus.InReview)), None))) ==
          "在用户手上；这次的动态没投给任何 agent，只留在时间线上；已推送通知给用户\n下游 #2：指派给 carol，等上游 #1（in_review）都结束（done 或 cancelled）才会把动态投给它",
        r.halted(Halted(Nil, Aftermath(Reach(one, Handling.Closed(IssueStatus.Cancelled), Some(Nil)), false, Nil))) ==
          "没有在跑的会话，什么都没停。现在：已 cancelled；这次的动态没投给任何 agent，只留在时间线上"
      )
    }
  )
