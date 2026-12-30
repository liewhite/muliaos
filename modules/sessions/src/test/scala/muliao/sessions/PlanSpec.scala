package muliao.sessions

import muliao.contract.*
import zio.test.*

/** 驱动下一步与「会话在做什么」的纯函数。 */
object PlanSpec extends ZIOSpecDefault:
  private val sid = SessionId.wrap("s")
  private def run(s: RunStatus) = Some(Run(RunId.wrap(1L), sid, s, 0L))
  private def call(id: String, s: CallStatus) = Call(1L, CallId.wrap(id), 0, "t", "{}", s)
  private val none = Authorizing(session = false, calls = Set.empty)
  private def facts(last: Option[Run], open: List[Call] = Nil, queued: Boolean = false, waits: Boolean = false, driving: Boolean = false, auth: Authorizing = none) =
    Facts(last, open, queued, waits, driving, auth)
  private val thread = Pause.AwaitThread(DelegationId.wrap(1L), ThreadName.wrap("x"), AgentName.wrap("bob"))
  private val question = Pause.AskUser(Nil)

  def spec = suite("Plan")(
    test("收到信：先开运行（准备中），准备是单独一步；两步期间都显示准备中") {
      assertTrue(
        Plan.next(None, Nil, queued = true) == Next.Start,
        Plan.status(facts(None, queued = true)) == SessionStatus.Preparing,
        Plan.next(run(RunStatus.Preparing).flatMap(_.active), Nil, queued = true) == Next.Prepare(ActiveRun(RunId.wrap(1L), Stage.Preparing)),
        Plan.status(facts(run(RunStatus.Preparing))) == SessionStatus.Preparing,
        // 上一次失败了、新信在准备：不再显示失败
        Plan.status(facts(run(RunStatus.Failed("坏了", 1L)), queued = true)) == SessionStatus.Preparing
      )
    },
    test("挂起等 thread 时来了信：驱动不动，状态是等待中（不是运行中）；等用户时来了信就是接着跑") {
      val waitingThread = call("a", CallStatus.Suspended(thread, 1L))
      val waitingUser   = call("q", CallStatus.Suspended(question, 1L))
      val r             = run(RunStatus.Suspended)
      assertTrue(
        Plan.next(r.flatMap(_.active), List(waitingThread), queued = true) == Next.Pause(ActiveRun(RunId.wrap(1L), Stage.Suspended)),
        Plan.status(facts(r, List(waitingThread), queued = true)) == SessionStatus.Waiting,
        Plan.status(facts(r, List(waitingUser))) == SessionStatus.NeedsUser,
        Plan.status(facts(r, List(waitingUser), queued = true)) == SessionStatus.Running(None)
      )
    },
    test("执行中的调用都在等 passkey 授权就是等用户；还有别的在执行就是运行中；准备时连 MCP 等授权也是等用户") {
      val a = call("a", CallStatus.Running(1L))
      val b = call("b", CallStatus.Running(1L))
      val r = run(RunStatus.Running(None))
      assertTrue(
        Plan.status(facts(r, List(a), auth = Authorizing(false, Set(CallId.wrap("a"))))) == SessionStatus.NeedsUser,
        Plan.status(facts(r, List(a, b), auth = Authorizing(false, Set(CallId.wrap("a"))))) == SessionStatus.Running(None),
        Plan.status(facts(run(RunStatus.Preparing), auth = Authorizing(true, Set.empty))) == SessionStatus.NeedsUser
      )
    },
    test("空闲时：失败带原因，有等待项是等待中，驱动占着是运行中；请求模型重试时带原因") {
      assertTrue(
        Plan.status(facts(run(RunStatus.Failed("坏了", 7L)))) == SessionStatus.Failed("坏了", 7L),
        Plan.status(facts(run(RunStatus.Finished(7L)), waits = true)) == SessionStatus.Waiting,
        Plan.status(facts(run(RunStatus.Finished(7L)), driving = true)) == SessionStatus.Running(None),
        Plan.status(facts(run(RunStatus.Stopped(7L)))) == SessionStatus.Idle,
        Plan.status(facts(run(RunStatus.Running(Some("503"))))) == SessionStatus.Running(Some("503"))
      )
    }
  )
