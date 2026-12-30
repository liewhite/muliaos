package muliao.web.pages.sessions

import muliao.contract.*
import muliao.web.core.{Format, MathText}
import zio.test.*

import Model.*

object SessionModelSpec extends ZIOSpecDefault:
  private def call(id: String, name: String = "run_shell", phase: CallPhase = CallPhase.Done(ResultView("ok", Nil, false), Some(1000L), 2000L)) =
    CallView(CallId.wrap(id), name, "{}", Display.Plain, phase)
  private def reply(id: Long, parts: PartView*) = TimelineItem(id, Some(1L), 0, 0, EntryView.Reply(parts.toList, "m", UsageView(0, 0, 0, 0), interrupted = false))
  private def tool(c: CallView)                 = PartView.Call(c)
  private def text(t: String)                   = PartView.Text(t)
  private def checkIn(at: Long)                 = TimelineItem(at, None, at, at, EntryView.Letter(SourceView.Event(EventKind.Job), s"c$at", Nil, checkIn = true))
  private val noThreads: CallView => Option[SessionSummary] = _ => None

  private def agent(n: String, state: AgentState = AgentState.Active) =
    AgentSummary(AgentId.wrap(n), AgentName.wrap(n), None, None, None, state, false, None)
  private def session(id: String, a: String, at: Long, state: WorkState = WorkState.Idle, unread: Boolean = false) =
    SessionSummary(SessionId.wrap(id), AgentId.wrap(a), a, id, Origin.User, state, unread, at, at)

  def spec = suite("会话页的纯逻辑")(
    test("头像网格：要注意的在前、其余按最近活动、没会话的保持列表顺序；归档的只在有会话时出现；状态取最忙的") {
      val as = List(agent("a"), agent("b"), agent("c"), agent("d"), agent("old", AgentState.Archived), agent("arch2", AgentState.Archived))
      val ss = List(
        session("1", "b", 50),
        session("2", "c", 10, WorkState.Waiting),
        session("3", "c", 5, WorkState.Running),
        session("4", "d", 40, unread = true),
        session("5", "d", 30, unread = true),
        session("6", "arch2", 60)
      )
      val ts = tiles(as, ss)
      assertTrue(
        ts.map(_.agent.name.value) == List("d", "c", "arch2", "b", "a"),
        ts.find(_.agent.name.value == "c").map(_.work).contains(WorkState.Running),
        ts.find(_.agent.name.value == "d").map(_.unread).contains(2)
      )
    },
    test("公式：\\( \\) 与 \\[ \\] 换成 $，价格里的 $ 转义，代码不动") {
      assertTrue(
        MathText.normalize("面积 \\(a^2\\) 元") == "面积 $a^2$ 元",
        MathText.normalize("$20,000 和 $30,000") == "\\$20,000 和 \\$30,000",
        MathText.normalize("引用 \\[1\\]") == "引用 \\[1\\]",
        MathText.normalize("```\n$x$ \\(y\\)\n```") == "```\n$x$ \\(y\\)\n```",
        MathText.normalize("`$a$` 与 $b$") == "`$a$` 与 $b$"
      )
    },
    test("连续的工具调用合成一组，回答把组断开") {
      val items = List(reply(1, tool(call("a")), tool(call("b"))), reply(2, text("好了")), reply(3, tool(call("c"))))
      val bs    = groupSteps(items.flatMap(blocks), noThreads)
      assertTrue(
        bs.map(_.productPrefix) == List("Process", "Assistant", "Process"),
        bs.head.asInstanceOf[Block.Process].steps.size == 2,
        stepsLabel(bs.head.asInstanceOf[Block.Process].steps) == "2 次工具调用"
      )
    },
    test("同一来源连续的运行中检查合成一条，占位答复一并收起") {
      val items = List(checkIn(1), reply(2, text("…")), checkIn(3), reply(4, text("做完了")))
      val bs    = foldCheckIns(groupSteps(items.flatMap(blocks), noThreads))
      assertTrue(
        bs.size == 2,
        bs.head == Block.CheckIns(EventKind.Job, List("c1" -> 1L, "c3" -> 3L)),
        bs(1) == Block.Assistant("做完了")
      )
    },
    test("工具状态照后端给的阶段：写参数不算运行、不计时；退回、完成") {
      val writing = call("w", phase = CallPhase.Writing)
      assertTrue(
        toolStatus(call("a", phase = CallPhase.Done(ResultView("x", Nil, true), Some(1L), 2L))) == ToolStatus.Rejected,
        toolStatus(call("a")) == ToolStatus.Done,
        toolStatus(call("a", phase = CallPhase.Running(1L))) == ToolStatus.Running,
        toolStatus(writing) == ToolStatus.Writing,
        stepsStatus(List(Step(writing, 1))) == (true, "写参数中：run_shell"),
        spanLabel(List(writing), 60000).isEmpty
      )
    },
    test("等 thread 回答的算等待中，不算未完成；等授权的不转圈、不计「已运行」（#2593）") {
      val asking  = call("t", "ask_agent", CallPhase.Suspended(PendingView.Agent(ThreadName.wrap("x"), AgentName.wrap("bob")), 1L))
      val waiting = call("a", phase = CallPhase.Authorizing(0L))
      val other   = call("b", phase = CallPhase.Running(0L))
      assertTrue(
        stepsStatus(List(Step(call("d"), 1), Step(asking, 1))) == (false, "等待中：ask_agent"),
        stepsStatus(List(Step(waiting, 1))) == (false, "等你授权：run_shell"),
        stepsStatus(List(Step(waiting, 1), Step(other, 1))) == (true, "运行中：run_shell"),
        !spanLabel(List(waiting), 60000).exists(_.startsWith("已运行"))
      )
    },
    test("在等用户的调用画成待办，批准了的画成决定，其余是过程步骤") {
      val ask = UserAsk.Approval("删文件")
      val bs  = replyBlocks(List(tool(call("a", phase = CallPhase.Suspended(PendingView.User(ask), 5L))), tool(call("b", phase = CallPhase.Approved(true, 5L))), tool(call("c"))), 1)
      assertTrue(bs.map(_.productPrefix) == List("Asking", "Approved", "Process"), bs.head == Block.Asking(call("a", phase = CallPhase.Suspended(PendingView.User(ask), 5L)), 1, ask, 5L))
    },
    test("实时回复：开始清空、分段增长；时间线已包含时算存进库了") {
      val r = List(
        LiveView.Begin,
        LiveView.Part(0, text("")),
        LiveView.Grew(0, Growth.Text, "你好"),
        LiveView.Grew(0, Growth.Text, "，世界")
      ).foldLeft(LiveReply(Vector(text("旧的")), covered = false))(LiveReply.step)
      assertTrue(
        r.parts == Vector(text("你好，世界")),
        LiveReply.coveredBy(r, List(reply(9, text("你好，世界。")))),
        !LiveReply.coveredBy(r, List(reply(9, text("别的"))))
      )
    },
    test("token 缩写与转写拼接") {
      assertTrue(
        Format.tokens(999) == "999",
        Format.tokens(1500) == "1.5K",
        Format.tokens(23456) == "23K",
        Format.tokens(2300000) == "2.3M",
        appendTranscript("你好  ", "世界") == "你好 世界",
        appendTranscript("", "世界") == "世界"
      )
    }
  )
