package muliao.sessions

import muliao.contract.*
import muliao.models.llm.{ReplyPart, ShownPart, Usage}
import muliao.platform.AppError
import muliao.platform.db.Tx
import muliao.resources.agents.Agents
import muliao.resources.tree.Owner
import muliao.resources.vault.{SecretInput, Vault}
import muliao.sessions.store.*
import zio.*

/** 用户与别的领域对会话的控制：停止、重试、答复挂起的调用、手动压缩、删除，以及 agent 删除时的忙碌判断与清理。 */
private[sessions] final case class Control(
    kernel: Kernel,
    slots: Slots,
    states: States,
    doorbell: Doorbell,
    mailbox: Mailbox,
    waits: Waits,
    delegations: Delegations,
    requests: Requests,
    compaction: Compaction,
    vault: Vault,
    agents: Agents
):
  import kernel.*

  /** 有排队的信就按门铃（停止、独占结束后）。 */
  private def ringIfMail(id: SessionId): IO[AppError, Unit] =
    doorbell.ring(id).whenZIO(db.read(Repo.queued(id)).map(_.nonEmpty)).unit

  // ---- 停止 ----

  /** 停止这些会话连同它们开出的、没空闲的 thread（逐层）：先挡住它们的驱动，再在一个事务里记下全部停止的现场（保存已生成的部分，
    * 没结果的调用补上说明，丢弃排队的信，放弃等待中的工作，交回「被停止」），提交后结束等待中的后台任务。
    * 一个事务记下全部，服务在中间重启也不会留下「上面停了、thread 还在跑」。
    * 会话自己空闲、但开出的 thread（或更下层）还在跑时也停（它放弃委派，下面停下的结果就不再交回把它唤醒，#2486）；整棵都空闲的不停。
    * `also`：调用方要和停止一起提交的改动（看板叫停 issue：改状态、投叫停留言），写在停止之后，所以投给这些会话的信不会被丢弃；没什么可停时单独提交。
    * 返回停下了哪些会话（先上后下；空：没什么可停）与 `also` 的结果。
    */
  def stop[A](ids: List[SessionId], also: Tx[A]): IO[AppError, (List[SessionId], A)] =
    ZIO.filter(ids.distinct)(busy).flatMap {
      case Nil => db.write(also).map(Nil -> _)
      case roots =>
        for
          held <- Ref.make(List.empty[SessionId])
          (tree, a) <- ZIO.foreach(roots)(haltTree(_, held)).map(_.flatten).flatMap(t => stopped(t, also).map(t -> _))
                         .ensuring(held.get.flatMap(ZIO.foreachDiscard(_)(slots.release)))
          _    <- ZIO.foreachDiscard(tree)((s, _) => ringIfMail(s))
        yield (tree.map(_._1), a)
    }

  /** 会话自己没空闲，或它开出的 thread（逐层）有没空闲的。 */
  private def busy(id: SessionId): IO[AppError, Boolean] =
    states.state(id).flatMap {
      case WorkState.Idle => db.read(Repo.threadsOf(id)).flatMap(ks => ZIO.exists(ks.map(_.id))(busy))
      case _              => ZIO.succeed(true)
    }

  /** 挡住会话的驱动，再逐层挡住它开出的、要停的 thread（见 [[busy]]），按先上后下返回。挡之前先把编号记进 `held`（调用方据此放开，挡到一半被打断也不漏）。 */
  private def haltTree(id: SessionId, held: Ref[List[SessionId]]): IO[AppError, List[(SessionId, Slot)]] =
    for
      // 记编号与挡住不可分：只记不挡时被打断，放开的会是正在跑的驱动自己的槽，可能再起一个驱动
      slot <- (held.update(id :: _) *> slots.halt(id)).uninterruptible
      kids <- db.read(Repo.threadsOf(id)).map(_.map(_.id))
      rest <- ZIO.foreach(kids)(k => ZIO.ifZIO(busy(k))(haltTree(k, held), ZIO.succeed(Nil)))
    yield (id, slot) :: rest.flatten

  /** 一个要停的会话：挡住时的槽，停止前读好的基本信息和交回的文字。 */
  private final case class Halting(info: SessionInfo, slot: Slot, partial: Option[Partial], text: String)

  private def stopped[A](tree: List[(SessionId, Slot)], also: Tx[A]): IO[AppError, A] =
    for
      hs <- ZIO.foreach(tree) { (id, slot) =>
              for
                partial <- slot.partial.get
                i       <- info(id)
                text    <- ZIO.succeed(partial.map(p => ModelView.answerText(p.builder.parts)).filter(_.nonEmpty)).someOrElseZIO(lastAnswer(id))
              yield Halting(i, slot, partial, text)
            }
      t <- now
      // 上层先停：它放弃的委派先记成结束，下层 thread 的「被停止」就不再交回给它
      (dropped, a) <- db.write(ZIO.foreach(hs)(stoppedTx(_, t)) <*> also)
      _ <- ZIO.foreachDiscard(hs)(h => h.slot.partial.set(None) *> live.done(h.info.id))
      // 放弃等待中的工作：后台任务结束；委派的 thread 已一并停下
      _ <- ZIO.foreachDiscard(dropped.flatten.map(_.ref)) {
             case WaitRef.Job(job)                       => ports.jobs.flatMap(_.cancel(job))
             case WaitRef.Wake(_) | WaitRef.Delegation(_) => ZIO.unit
           }
      _ <- ZIO.logInfo(s"已停止 ${hs.map(_.info.id.value).mkString("、")}（放弃 ${dropped.flatten.size} 项等待）")
    yield a

  /** 在停止的事务里记下一个会话的停止现场，返回放弃的等待。 */
  private def stoppedTx(h: Halting, t: Long): Tx[List[Wait]] =
    val id = h.info.id
    for
      _    <- ZIO.foreachDiscard(h.partial.filter(_.builder.parts.exists(visible)))(p => savePartial(id, p, t))
      open <- Repo.openCalls(id).flatMap(Decode.calls)
      _    <- ZIO.foreachDiscard(open)(c => CallTx.finish(c, CallResult.error(stoppedNote(c.status)), t))
      run  <- Repo.lastRun(id).flatMap(ZIO.foreach(_)(Decode.run))
      _    <- ZIO.foreachDiscard(run.flatMap(_.active))(r => RunTx.save(r.id, RunStatus.Stopped(t)))
      _    <- Repo.dropQueued(id)
      ws   <- waits.dropTx(id)
      _    <- delegations.abandonTx(id)
      _    <- noticeTx(id, run.map(_.id), NoticeKind.Stopped, "已停止", t)
      _    <- delegations.settleTx(h.info, Outcome.Stopped(h.text), t)
      _    <- touched(id, t)
    yield ws

  private def visible(p: ShownPart): Boolean = p match
    case ReplyPart.Text(t, _)  => t.nonEmpty
    case _: ReplyPart.ToolCall => false

  /** 被打断的回复：只存文字（半截的工具调用不存，也就不会发回模型）。 */
  private def savePartial(id: SessionId, p: Partial, t: Long) =
    val parts = p.builder.parts.filter(visible)
    Repo.insertEntry(
      EntryRow(0L, id, Some(p.run), EntryKind.Reply, EntryBody.Reply(parts, p.model, Usage.zero, None, interrupted = true).encode, ModelView.searchText(parts), p.startedAt, t)
    )

  private def stoppedNote(s: CallStatus): String = s match
    case CallStatus.Running(_)      => Interrupted.stoppedWhileRunning
    case CallStatus.Suspended(_, _) => Interrupted.stoppedWhileWaiting
    case _                          => Interrupted.stoppedBeforeStart

  // ---- 重试 ----

  /** 最终失败的运行从失败处接着跑。 */
  def retry(id: SessionId): IO[AppError, Unit] =
    for
      _ <- states.requireIdle(id, "不用重试")
      run <- db.read(Repo.lastRun(id)).flatMap(ZIO.foreach(_)(Decode.run)).flatMap {
               case Some(r @ Run(_, _, RunStatus.Failed(_, _), _)) => ZIO.succeed(r)
               case _                                              => ZIO.fail(AppError.conflict("最近一次运行没有失败，没什么可重试的"))
             }
      t <- now
      _ <- db.write(
             RunTx.save(run.id, RunStatus.Running(None)) *> noticeTx(id, Some(run.id), NoticeKind.Info, "重试", t) *>
               mailbox.addPendingReply(id, List(ReplyTo.User)) *> touched(id, t)
           )
      _ <- doorbell.ring(id)
    yield ()

  // ---- 答复挂起的调用 ----

  /** 答复挂起的调用。填写的 secret 先存进 vault（文件，事务外），再在事务里把调用结成「已存」：值不进会话记录。 */
  def answer(id: SessionId, key: CallKey, a: AnswerIn): IO[AppError, Unit] =
    for
      _ <- a match
             case AnswerIn.Secret(v) => store(id, key, v)
             case _                  => ZIO.unit
      t <- now
      _ <- db.write(
             for
               c <- waitingCall(id, key)
               _ <- (c.status, a) match
                      case (CallStatus.Suspended(Pause.AskUser(qs), _), AnswerIn.Answers(as)) =>
                        if as.size != qs.size then ZIO.fail(AppError.invalid(s"要回答 ${qs.size} 个问题，收到 ${as.size} 个"))
                        else CallTx.finish(c, CallResult.ok(answersText(qs, as)), t)
                      case (CallStatus.Suspended(p: Pause.Approval, t0), AnswerIn.Decision(true, always)) =>
                        CallTx.save(c.key, CallStatus.Approved(p, always, t0))
                      case (CallStatus.Suspended(_: Pause.Approval, _), AnswerIn.Decision(false, _)) =>
                        CallTx.finish(c, CallResult.error("[用户没有批准，没有执行。]"), t)
                      case (CallStatus.Suspended(p: Pause.Secret, _), AnswerIn.Secret(_)) =>
                        CallTx.finish(c, CallResult.ok(stored(p)), t)
                      case (CallStatus.Suspended(p: Pause.Secret, _), AnswerIn.Decision(false, _)) =>
                        CallTx.finish(c, CallResult.error(s"[用户选择不提供 secret ${p.key}，没有存值。]"), t)
                      case (CallStatus.Suspended(_, _), _) => ZIO.fail(AppError.invalid("答复的种类和这个调用在等的不一致"))
                      case _                               => ZIO.fail(AppError.conflict("这个调用已经不在等答复了"))
               _ <- touched(id, t)
             yield ()
           )
      _ <- doorbell.ring(id)
    yield ()

  /** 这个会话里的这次调用（不属于它的当作没有）。 */
  private def waitingCall(id: SessionId, key: CallKey) =
    for
      row <- Repo.call(key.entry, key.call).someOrFail(AppError.notFound("没有这个调用"))
      c   <- Decode.call(row)
      _   <- ZIO.when(row.sessionId != id)(ZIO.fail(AppError.notFound("没有这个调用")))
    yield c

  /** 把用户填的值存进 vault：调用要正在等填写这个 secret，值要是它要的那种（口令、要的明文范围；不收明文保存）。
    * 新建的归发起的 agent，已有的归属与说明不变。存好之后调用已不在等（期间被停止、来了新信），值照样留在 vault 里，答复报冲突。
    */
  private def store(id: SessionId, key: CallKey, v: SecretValue): IO[AppError, Unit] =
    for
      c <- db.read(waitingCall(id, key))
      p <- c.status match
             case CallStatus.Suspended(p: Pause.Secret, _) => ZIO.succeed(p)
             case CallStatus.Suspended(_, _)               => ZIO.fail(AppError.invalid("答复的种类和这个调用在等的不一致"))
             case _                                        => ZIO.fail(AppError.conflict("这个调用已经不在等答复了"))
      _ <- v match
             case SecretValue.Server(_, SecretShape.Opaque(s)) if s == p.scope     => ZIO.unit
             case SecretValue.Passkey(_, SecretContent.Opaque(s)) if s == p.scope  => ZIO.unit
             case _ => ZIO.fail(AppError.invalid(s"填写卡只收加密保存的口令（明文范围 ${p.scope.label}）"))
      i     <- info(id)
      agent <- agents.get(i.agent)
      _     <- vault.set(p.key, SecretInput.ByUser(v, Owner.Agent(agent.name)), Option.unless(p.replaces)(p.description))
    yield ()

  private def stored(p: Pause.Secret): String =
    val use = p.scope match
      case RevealScope.Shell   => s"run_shell(secrets=[${p.key}])、skill_run 或 MCP 配置里的 $${vault:${p.key}}"
      case RevealScope.Scripts => s"skill_run(secrets=[${p.key}]) 或 MCP 配置里的 $${vault:${p.key}}"
    s"用户已在填写卡里填好，值已存进 vault 的 secret ${p.key}（值不经过这里）；用 $use 按名字引用。"

  private def answersText(qs: List[Question], as: List[String]): String =
    ("用户的回答：" :: qs.zip(as).map((q, a) => s"- ${q.header}（${q.question}）：$a")).mkString("\n")

  // ---- 手动压缩 ----

  /** 独占会话（必须空闲且没有驱动）压缩一次，做完照常看一遍有没有新信。 */
  def compactNow(id: SessionId): IO[AppError, Boolean] =
    for
      _    <- states.requireIdle(id, "等它空闲再做")
      done <- ZIO.acquireReleaseWith(slots.reserve(id))(_ => slots.release(id) *> ringIfMail(id).ignore)(_ =>
                ZIO.scoped(requests.prepareKit(id).flatMap(k => compaction.compact(k, None)))
              )
    yield done

  // ---- 换下 issue 会话 ----

  /** 把 agent 处理 issue 的会话换下（来源改成换下的 issue 会话），`after` 与它同一事务提交（看板：记动态、投递，投递时开出新会话）。
    * 要求空闲：先占住驱动槽挡住新运行，再在写事务里判空闲（投信也是写事务，所以判过之后到提交前投不进信）。
    * 结束后放开槽；判空闲失败而期间有信排进来的，照常叫醒。
    */
  def replaceIssue[A](agent: AgentId, issue: IssueId, after: SessionId => Tx[A]): IO[AppError, A] =
    val doing = "先叫停再换"
    for
      row <- db.read(Repo.issueSession(agent, issue)).someOrFail(AppError.notFound(s"这个 agent 没有处理 #${issue.value} 的会话"))
      _   <- states.requireIdle(row.id, doing)
      // 它开出的 thread 也要空闲：换下后叫停 issue 只停处理它的会话，挂在旧会话下的 thread 就停不到了
      _   <- ZIO.fail(AppError.conflict(s"它开出的 thread 还在跑或在等，$doing")).whenZIO(busy(row.id))
      out <- ZIO.acquireReleaseWith(slots.reserve(row.id))(_ => slots.release(row.id) *> ringIfMail(row.id).ignore) { _ =>
               db.write(
                 for
                   cur <- Repo.issueSession(agent, issue)
                   _   <- ZIO.fail(AppError.conflict(s"处理 #${issue.value} 的会话刚变了（换下或删除），刷新后再看")).unless(cur.exists(_.id == row.id))
                   _   <- states.requireIdleIn(row.id, doing)
                   t   <- kernel.now
                   _   <- Repo.markReplaced(row.id) *> touched(row.id, t)
                   a   <- after(row.id)
                 yield a
               )
             }
    yield out

  // ---- 删除 ----

  /** 删除会话：忙时拒绝；它开出的 thread 保留；交给它的未完成委派以「被删除」回给发起方。 */
  def delete(id: SessionId): IO[AppError, Unit] = states.requireIdle(id, "先停止再删除") *> remove(id)

  /** 删掉（不查忙不忙）。 */
  private def remove(id: SessionId): IO[AppError, Unit] =
    for
      i <- info(id)
      // touch 对删掉的行无效，这里只借它发通知（列表去掉它，开着的会话页重拉得到「不存在」）
      t <- now
      _ <- db.write(
             delegations.threadGoneTx(i, t) *> Repo.orphanThreads(id) *> touched(id, t) *> Repo.deleteSession(id) *>
               ports.emit(SessionEvent.Deleted(id, i.agent, i.origin))
           )
      _ <- live.done(id)
    yield ()

  // ---- agent 的忙碌与清理 ----

  def agentBusy(agent: AgentId): IO[AppError, Option[String]] =
    for
      ss <- db.read(Repo.sessionsOfAgent(agent))
      st <- states.states(ss.map(_.id))
    yield
      val busy = ss.filter(s => st.get(s.id).exists(_ != WorkState.Idle))
      Option.when(busy.nonEmpty)(s"有 ${busy.size} 个会话在运行或等待（${busy.take(3).map(_.title).mkString("、")}）")

  /** 删 agent 时删掉它的全部会话（可重复执行）。 */
  def agentCleanup(agent: AgentId): IO[AppError, Unit] =
    db.read(Repo.sessionsOfAgent(agent)).flatMap(ZIO.foreachDiscard(_)(s => stop(List(s.id), ZIO.unit).unit *> remove(s.id)))

private[sessions] object Control:
  val layer: URLayer[Kernel & Slots & States & Doorbell & Mailbox & Waits & Delegations & Requests & Compaction & Vault & Agents, Control] =
    ZLayer.derive[Control]
