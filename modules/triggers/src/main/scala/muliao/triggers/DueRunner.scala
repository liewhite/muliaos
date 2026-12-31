package muliao.triggers

import muliao.platform.AppError
import muliao.triggers.store.Repo
import zio.*

/** 定时与一次性：一个循环扫描到期的，先提交「消耗这次到期」（定时推进到下一次、一次性结束）再触发。前置检查不能占着事务，
  * 所以进程死在两者之间时跳过这一次（至多一次）。下一次到期总是从「现在」往后算，所以停机期间错过的只补一次；停用的不扫，
  * 重新启用时从那一刻重算，所以停用期间的不补。触发在 `scope` 里并发跑，不挡扫描。
  */
private[triggers] final case class DueRunner(core: Core, scope: Scope):
  import core.*

  def run: UIO[Nothing] =
    (round.catchAllCause(c => ZIO.logErrorCause("触发器到期扫描出错", c).as(None)).flatMap(wait)).forever

  /** 一轮：触发到期的，返回之后最早的到期时间。 */
  private def round: IO[AppError, Option[Long]] =
    for
      t0   <- now
      due  <- active.map(_.filter(_.mode.nextAt.exists(_ <= t0)))
      _    <- ZIO.foreachDiscard(due)(t => consume(t, t0).flatMap(ZIO.foreachDiscard(_)((t, c) => fireDue(t, c).forkIn(scope))))
      rest <- active
    yield rest.flatMap(_.mode.nextAt).minOption

  private def wait(next: Option[Long]): UIO[Unit] =
    next match
      case None => signal.dueWake
      case Some(at) =>
        now.flatMap(t => signal.dueWake.race(Clock.sleep((at - t).max(0).millis)))

  /** 在事务里消耗这次到期，连同这次触发的原因：消耗后结束了（一次性）是最后一次，否则（定时推进到下一次）是普通到期；
    * 行已被改动（停用、删除、到期时间变了）就不消耗，返回 None。
    */
  private def consume(t: Trigger, at: Long): IO[AppError, Option[(Trigger, DueRunner.Cause)]] =
    db.write(
      Repo.get(t.id).flatMap(ZIO.foreach(_)(decode)).flatMap {
        case Some(cur) if cur.mode.nextAt == t.mode.nextAt =>
          ZIO.foreach(cur.mode.consumed(at, zone).map(m => cur.copy(mode = m))) { next =>
            val cause: DueRunner.Cause = if next.mode.finished then Occasion.Final else Occasion.Due
            Repo.save(encode(next)) *> changed.as(next -> cause)
          }
        case _ => ZIO.none
      }
    )

  /** 被挡住按原因的 [[OnBusy]]（定时已计入连续跳过，一次性等上一次做完再触发）。失败：定时记日志，一次性（错过就没有下一次）告诉用户。 */
  private def fireDue(t: Trigger, cause: DueRunner.Cause): UIO[Unit] =
    def failed(why: String): UIO[Unit] = cause match
      case Occasion.Due   => ZIO.logWarning(s"触发器 ${t.name.value} 这次没触发：$why")
      case Occasion.Final => notDone(t, why)
    fire(t, cause)
      .flatMap {
        case Fired.Started(_) | Fired.Quiet(_) => ZIO.unit
        case Fired.Missed(Miss.Failed(why))    => failed(why)
        case Fired.Missed(Miss.Busy(_)) =>
          cause.onBusy match
            case OnBusy.Wait                 => Clock.sleep(tuning.busyPoll) *> load(t.id).flatMap(ZIO.foreachDiscard(_)(fireDue(_, cause)))
            case OnBusy.Skip | OnBusy.Report => ZIO.unit
      }
      .catchAll(e => ZIO.logError(s"触发器 ${t.name.value} 触发失败：${e.message}") *> failed(s"触发出错（${e.message}）"))

private[triggers] object DueRunner:
  /** 到期扫描只会产生的两种触发原因。 */
  type Cause = Occasion.Due.type | Occasion.Final.type
