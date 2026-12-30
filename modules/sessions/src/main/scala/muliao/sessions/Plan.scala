package muliao.sessions

import muliao.contract.{SessionStatus, CallId, RunId}

/** 进行中的运行：编号与处在哪一段。 */
private[sessions] final case class ActiveRun(id: RunId, stage: Stage):
  def suspended: Boolean = stage == Stage.Suspended

/** 运行驱动下一步做什么。由会话现状纯函数算出（[[Plan.next]]），驱动只照做，每做完一步重新算。 */
private[sessions] enum Next:
  /** 没事可做 */
  case Rest
  /** 有排队的来信、没有进行中的运行：开一次新运行（准备中） */
  case Start
  /** 运行刚开：准备（读资源、连 MCP），写本次运行上下文、取进排队的信 */
  case Prepare(run: ActiveRun)
  /** 有还没执行（或批准后待执行）的调用 */
  case Execute(run: ActiveRun, calls: List[Call])
  /** 有调用在等用户、又来了新信：那些提问和批准当作没答复，接着跑 */
  case Decline(run: ActiveRun, calls: List[Call])
  /** 有调用在等（用户或别的 agent），没有别的可做 */
  case Pause(run: ActiveRun)
  /** 请求模型 */
  case Request(run: ActiveRun)

/** vault 里这个会话在等用户用 passkey 授权的请求：运行本身的（准备时连 MCP）与哪些调用的。 */
private[sessions] final case class Authorizing(session: Boolean, calls: Set[CallId])

/** 算会话在做什么要的现状。
  * @param last    最近一次运行
  * @param open    还没有结果的调用
  * @param queued  有排队的来信
  * @param waits   有进行中的异步工作（后台任务、唤醒、带回报的委派）
  * @param driving 驱动槽被占着（驱动在收尾、手动压缩独占、正在停止）
  */
private[sessions] final case class Facts(last: Option[Run], open: List[Call], queued: Boolean, waits: Boolean, driving: Boolean, authorizing: Authorizing)

private[sessions] object Plan:

  /** @param run    进行中的运行（最近一次已结束则为 None）
    * @param open   还没有结果的调用
    * @param queued 有排队的来信
    */
  def next(run: Option[ActiveRun], open: List[Call], queued: Boolean): Next =
    run match
      case None => if queued then Next.Start else Next.Rest
      case Some(r) if r.stage == Stage.Preparing => Next.Prepare(r)
      case Some(r) =>
        val runnable   = open.filter(_.status.runnable)
        val suspended  = open.collect { case c @ Call(_, _, _, _, _, CallStatus.Suspended(p, _)) => c -> p }
        val declinable = suspended.collect { case (c, p) if p.waitsForUser => c }
        if runnable.nonEmpty then Next.Execute(r, runnable)
        else if queued && declinable.nonEmpty then Next.Decline(r, declinable)
        else if suspended.nonEmpty then Next.Pause(r)
        else Next.Request(r)

  /** 会话在做什么：全系统唯一的判断。执行中的调用（都在等授权就是等用户）优先；否则就是驱动下一步要做的事（[[next]]），
    * 所以「挂起等 thread 时来了信」与驱动一样是在等，不是在跑。
    */
  def status(f: Facts): SessionStatus =
    val run      = f.last.flatMap(_.active)
    val retrying = f.last.map(_.status).collect { case RunStatus.Running(n) => n }.flatten
    val running  = f.open.collect { case Call(_, id, _, _, _, CallStatus.Running(_)) => id }
    if run.isDefined && (f.authorizing.session || (running.nonEmpty && running.forall(f.authorizing.calls))) then SessionStatus.NeedsUser
    else if running.nonEmpty then SessionStatus.Running(retrying)
    else
      next(run, f.open, f.queued) match
        case Next.Rest =>
          if f.driving then SessionStatus.Running(None)
          else if f.waits then SessionStatus.Waiting
          else
            f.last.map(_.status) match
              case Some(RunStatus.Failed(e, t)) => SessionStatus.Failed(e, t)
              case _                            => SessionStatus.Idle
        case Next.Start | Next.Prepare(_)                              => SessionStatus.Preparing
        case Next.Execute(_, _) | Next.Decline(_, _) | Next.Request(_) => SessionStatus.Running(retrying)
        case Next.Pause(_) =>
          if f.open.exists(_.status.waitingOn.exists(_.waitsForUser)) then SessionStatus.NeedsUser else SessionStatus.Waiting
