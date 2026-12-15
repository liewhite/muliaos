package muliao.sessions

import muliao.contract.*
import muliao.models.llm.ModelRef
import muliao.platform.AppError
import muliao.platform.db.Tx
import muliao.resources.agents.{AgentRecord, Agents}
import muliao.sessions.store.*
import zio.*
import zio.json.*

/** 要交回结局的委派怎么交回：作为事件交回发起方（`report_back`），或作为发起方等着的调用的结果（`ask_agent`）。
  * 回答推给用户的委派（`delegate_task` 默认）不用交回，也就不记委派。
  */
enum TrackedMode(val label: String) extends Labeled:
  case Report extends TrackedMode("report")
  case Ask    extends TrackedMode("ask")

object TrackedMode extends Labels[TrackedMode]("委派方式", TrackedMode.values)

/** 开出的要交回结局的委派：做它的 thread 会话与委派编号。 */
final case class Tracked(thread: SessionId, delegation: DelegationId)

/** `list_threads` 的一行。 */
final case class ThreadView(thread: ThreadName, agent: String, session: SessionId, state: WorkState, failure: Option[String], answer: Option[String])
    derives JsonEncoder

/** 委派与 thread：交给某 agent 的 thread（同名续聊）；thread 回到空闲、失败或被停止时把结局交回（[[settleTx]]）。 */
private[sessions] final case class Delegations(kernel: Kernel, mailbox: Mailbox, waits: Waits, states: States, doorbell: Doorbell, agents: Agents):
  import kernel.*

  private def address(requester: RunContext, target: AgentRecord, name: ThreadName, model: Option[ModelRef]): Address =
    Address.ThreadOf(requester.session, target.id, name, model)

  private def source(requester: RunContext): Source = Source.Delegation(requester.session, requester.agentName)

  /** 交给 `target` 的 thread `name`，回答推送给用户、不回给发起方。`model` 只在新开 thread 时定死。返回 thread 会话。 */
  def notifyUser(requester: RunContext, target: AgentRecord, name: ThreadName, task: String, model: Option[ModelRef]): IO[AppError, SessionId] =
    for
      _ <- agents.requireActive(target.id)
      t <- now
      d <- db.write(
             mailbox
               .deliverTx(address(requester, target, name, model), Letter(source(requester), task, replyTo = Some(ReplyTo.User)), None, t)
               .someOrFail(AppError.Internal("投递委派失败"))
           )
      _ <- doorbell.ring(d.session)
    yield d.session

  /** 交给 `target` 的 thread `name`，结局按 `mode` 交回发起方；`Report` 时发起会话因此等待中（`heartbeat` 给出时定期投检查）。`model` 同 [[notifyUser]]。 */
  def track(
      requester: RunContext,
      target: AgentRecord,
      name: ThreadName,
      task: String,
      mode: TrackedMode,
      heartbeat: Option[Duration],
      model: Option[ModelRef]
  ): IO[AppError, Tracked] =
    for
      _ <- agents.requireActive(target.id)
      t <- now
      tracked <- db.write(
                   for
                     at <- mailbox.locateTx(address(requester, target, name, model), source(requester), t)
                     d  <- Repo.insertDelegation(DelegationRow(DelegationId.wrap(0L), requester.session, at.row.id, mode, None, None, false, None, t))
                     _  <- mailbox.enqueueTx(at.row, Letter(source(requester), task, replyTo = Some(ReplyTo.Delegation(d))), None, t)
                     _ <- mode match
                            case TrackedMode.Report =>
                              waits.openTx(requester.session, WaitRef.Delegation(d), s"委派给 ${target.name.value} 的 thread「${name.value}」", heartbeat, t).unit
                            case TrackedMode.Ask => ZIO.unit
                   yield Tracked(at.row.id, d)
                 )
      _ <- doorbell.ring(tracked.thread)
    yield tracked

  /** 一段工作有了结局（收尾）：在调用方的事务里取走回答去向、把结局交回等着的委派方、把 `Settled` 交给订阅方（看板请表态、
    * 通知领域发通知）、清掉「待收尾」。都在同一个事务里，服务重启不会留下半截；没提交的由启动时补收尾重做。
    */
  def settleTx(i: SessionInfo, outcome: Outcome, t: Long): Tx[Unit] =
    for
      pending <- mailbox.takePendingReply(i.id)
      _       <- finishTx(pending.collect { case ReplyTo.Delegation(d) => d }, i, outcome, t)
      _       <- ports.emit(SessionEvent.Settled(i.id, i.agent, i.origin, outcome, pending.contains(ReplyTo.User)))
      _       <- Repo.setSettleDue(i.id, false)
    yield ()

  /** thread 被删除（在删除它的事务里调）：交给它的未完成委派以失败交回发起方。 */
  def threadGoneTx(thread: SessionInfo, t: Long): Tx[Unit] =
    Repo.openDelegationsTo(thread.id).flatMap(ds => finishTx(ds.map(_.id), thread, Outcome.Failed("这个 thread 被删除了"), t))

  /** 交回发起方（作为事件，或作为它等着的调用的结果），提交后按它的门铃。已交回过的不再交。 */
  private def finishTx(ds: List[DelegationId], thread: SessionInfo, outcome: Outcome, t: Long): Tx[Unit] =
    if ds.isEmpty then ZIO.unit
    else
      for
        agent <- agents.names(List(thread.agent)).map(_(thread.agent))
        name   = threadName(thread)
        result = outcome match
                   case Outcome.Answered(a) => CallResult.ok(if a.isEmpty then "（没有文字回答）" else a)
                   case Outcome.Failed(e)   => CallResult.error(s"[agent $agent 的 thread「$name」最终失败：$e]")
                   case Outcome.Stopped(p)  => CallResult.error(s"[agent $agent 的 thread「$name」被停止了。停止前的输出：\n$p]")
        rows <- Repo.delegationsOf(ds)
        _ <- ZIO.foreachDiscard(rows) { r =>
               Repo
                 .finishDelegation(r.id, result.toJson)
                 .flatMap {
                   case 0 => ZIO.none
                   case _ =>
                     r.mode match
                       case TrackedMode.Report =>
                         waits.closeTx(WaitKey.delegation(r.id), Some(Letter(Source.Event(EventKind.Delegation), reportText(agent, name, outcome))), t)
                       case TrackedMode.Ask => resolveAsk(r, result, t)
                 }
                 .flatMap(ZIO.foreachDiscard(_)(s => afterCommit(doorbell.ring(s))))
             }
      yield ()

  private def reportText(agent: String, name: String, o: Outcome): String = o match
    case Outcome.Answered(a) => s"[委派回报] agent $agent 的 thread「$name」做完了，回答：\n$a"
    case Outcome.Failed(e)   => s"[委派回报] agent $agent 的 thread「$name」最终失败：$e"
    case Outcome.Stopped(p)  => s"[委派回报] agent $agent 的 thread「$name」被停止了。停止前的输出：\n$p"

  private def threadName(i: SessionInfo): String = i.origin match
    case Origin.Thread(_, n) => n.value
    case _                   => i.title

  /** `ask_agent`：发起方挂起的调用拿到结果。调用还没挂上（thread 先做完了）就留着，挂上时取。 */
  private def resolveAsk(r: DelegationRow, result: CallResult, t: Long): Tx[Option[SessionId]] =
    (r.callEntry, r.callId) match
      case (Some(e), Some(c)) =>
        Repo.call(e, c).flatMap(ZIO.foreach(_)(Decode.call)).flatMap {
          case Some(call @ Call(_, _, _, _, _, CallStatus.Suspended(_, _))) =>
            CallTx.finish(call, result, t) *> touched(r.requesterId, t).as(Some(r.requesterId))
          case _ => ZIO.none
        }
      case _ => ZIO.none

  /** 发起方的 `ask_agent` 调用挂起时挂上委派；thread 已经做完了就直接拿结果。 */
  def linkTx(d: DelegationId, call: CallKey, t: Long): Tx[Unit] =
    Repo.delegation(d).flatMap {
      case Some(r) if r.done =>
        for
          row <- Repo.call(call.entry, call.call).flatMap(ZIO.foreach(_)(Decode.call))
          res <- ZIO.foreach(r.result)(Decode.callResult).map(_.getOrElse(CallResult.error("[没有结果]")))
          _   <- ZIO.foreachDiscard(row)(CallTx.finish(_, res, t))
        yield ()
      case Some(_) => Repo.setDelegationCall(d, call.entry, call.call)
      case None    => ZIO.unit
    }

  /** 发起会话被停止：它在等的委派都标成已交回（不再交回给它），返回这些委派。它开出的 thread 由停止方逐层停下。 */
  def abandonTx(requester: SessionId): Tx[List[DelegationRow]] =
    for
      asked <- Repo.openDelegationsFrom(requester)
      _     <- ZIO.foreachDiscard(asked)(d => Repo.finishDelegation(d.id, CallResult.error("[发起方被停止了]").toJson))
    yield asked

  /** 心跳检查里写的 thread 现状。 */
  def status(d: DelegationId): IO[AppError, String] =
    db.read(Repo.delegation(d)).someOrFail(AppError.notFound(s"委派 ${d.value} 不存在")).flatMap { r =>
      for
        st     <- states.state(r.threadId)
        answer <- lastAnswer(r.threadId)
      yield
        val tail = if answer.isEmpty then "" else s"；最新回复：${answer.take(300)}"
        s"thread 现在${st.text}$tail"
    }

  /** 这些委派做它们的 thread 会话。 */
  def threadsOf(ds: List[DelegationId]): IO[AppError, Map[DelegationId, SessionId]] =
    db.read(Repo.delegationsOf(ds)).map(_.map(d => d.id -> d.threadId).toMap)

  /** 发起会话开出的 thread。 */
  def threads(requester: SessionId): IO[AppError, List[ThreadView]] =
    for
      rows <- db.read(Repo.threadsOf(requester))
      st   <- states.states(rows.map(_.id))
      ns   <- agents.names(rows.map(_.agentId))
      out <- ZIO.foreach(rows) { r =>
               for
                 i      <- SessionInfo.decode(r)
                 agent   = ns(r.agentId)
                 run    <- db.read(Repo.lastRun(r.id))
                 answer <- lastAnswer(r.id)
               yield ThreadView(
                 thread = ThreadName.wrap(threadName(i)),
                 agent = agent,
                 session = r.id,
                 state = st.getOrElse(r.id, WorkState.Idle),
                 failure = run.filter(_.state == RunState.Failed).flatMap(_.error),
                 answer = Option(answer).filter(_.nonEmpty)
               )
             }
    yield out

  /** 发起会话下的某个 thread（不给 agent 时按名字找，重名要指明 agent）。 */
  def findThread(requester: SessionId, name: ThreadName, agent: Option[AgentRecord]): IO[AppError, SessionRow] =
    db.read(Repo.threadsOf(requester)).flatMap { rows =>
      rows.filter(r => r.originRef.contains(name.value) && agent.forall(_.id == r.agentId)) match
        case List(one) => ZIO.succeed(one)
        case Nil       => ZIO.fail(AppError.notFound(s"这个会话没有开过叫「${name.value}」的 thread（list_threads 看有哪些）"))
        case _         => ZIO.fail(AppError.invalid(s"有好几个 agent 的 thread 都叫「${name.value}」，用 agent 参数指明是哪个"))
    }

private[sessions] object Delegations:
  val layer: URLayer[Kernel & Mailbox & Waits & States & Doorbell & Agents, Delegations] = ZLayer.derive[Delegations]
