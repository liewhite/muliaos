package muliao.sessions

import muliao.contract.*
import muliao.models.llm.Models
import muliao.platform.AppError
import muliao.platform.server.{Endpoints, FileServe, Route}
import muliao.resources.agents.Agents
import zio.*
import zio.stream.*

/** 本领域的 HTTP 接口：会话列表与搜索、详情、时间线、实时事件、发消息、上传下载附件、停止、重试、压缩、删除、已读、答复、用量。 */
final case class SessionsHttp(sessions: Sessions, console: SessionConsole, files: Files, agents: Agents, models: Models):
  import Endpoints.*

  private def view(e: LiveEvent, d: Timeline.Shows): LiveView = e match
    case LiveEvent.Begin         => LiveView.Begin
    case LiveEvent.Part(i, p)    => LiveView.Part(i, Timeline.live(p, d))
    case LiveEvent.Grew(i, g, t) => LiveView.Grew(i, g, t)
    case LiveEvent.Changed       => LiveView.Changed

  /** 会话页的实时事件：先给正在生成的部分，再给之后的事件。 */
  private def live: Route =
    SessionsApi.live.securedFeed { id =>
      (sessions.info(id) *> console.display).map { d =>
        console.subscribe(id).map { (snap, stream) =>
          ZStream.fromIterable(snap.map(ps => LiveView.Snapshot(ps.toList.map(Timeline.live(_, d))))) ++ stream.map(view(_, d))
        }
      }
    }

  private def create(req: NewSession): IO[AppError, Created] =
    for
      _     <- agents.requireActive(req.agent)
      model <- Requests.pin(models, req.model)
      d <- sessions
             .deliver(Address.Fresh(req.agent, Origin.User, Titles.of(req.text), model), Letter(Source.User, req.text, Chunk.fromIterable(req.files), Some(ReplyTo.User)))
             .someOrFail(AppError.Internal("新建会话失败"))
    yield Created(d.session)

  private def send(id: SessionId, m: MessageIn): IO[AppError, Unit] =
    ZIO.when(m.text.isBlank && m.files.isEmpty)(ZIO.fail(AppError.invalid("消息不能为空"))) *>
      sessions.deliver(Address.To(id), Letter(Source.User, m.text, Chunk.fromIterable(m.files), Some(ReplyTo.User))).unit

  private def answer(in: CallAnswer): IO[AppError, Unit] =
    val key = CallKey(in.entry, in.call)
    (in.answer.answers, in.answer.approved) match
      case (Some(as), None) => console.answer(in.session, key, Answer.Answers(as))
      case (None, Some(ok)) => console.answer(in.session, key, Answer.Decision(ok, in.answer.always))
      case _                => ZIO.fail(AppError.invalid("answers 与 approved 给且只给一个"))

  private def compact(id: SessionId): IO[AppError, Unit] =
    console.compact(id).flatMap(done => ZIO.unless(done)(ZIO.fail(AppError.conflict("上次压缩之后不到两步，没什么可压缩的"))).unit)

  /** 附件按不可信内容处理：记下的类型或文件名是能直接展示的（[[Media]]）才内联，其余一律作为下载。 */
  private def download(id: FileId, range: Option[String]): IO[AppError, FileOut] =
    files.find(List(id)).map(_.head).mapError(_ => AppError.notFound("没有这个附件")).flatMap(u =>
      FileServe.respond(files.path(u.sha256), u.name, Media.of(u.mediaType, u.name), range)
    )

  /** 工具结果里的图片：按文件头认。 */
  private def blob(sha: String, range: Option[String]): IO[AppError, FileOut] =
    for
      _    <- ZIO.unless(sha.matches("^[0-9a-f]{64}$"))(ZIO.fail(AppError.notFound("没有这个内容")))
      p     = files.path(sha)
      head <- FileServe.head(p, Media.SniffBytes)
      out  <- FileServe.respond(p, sha, Media.sniff(head), range)
    yield out

  def routes: List[Route] =
    List(
      SessionsApi.list.secured(q => console.list(q.agent, q.q, q.before, q.limit.getOrElse(50))),
      SessionsApi.create.secured(create),
      SessionsApi.get.secured(console.detail),
      SessionsApi.awaiting.secured(_ => console.awaiting),
      SessionsApi.timeline.secured(sessions.timeline),
      live,
      SessionsApi.send.secured((id, m) => send(id, m)),
      SessionsApi.stop.secured(id => sessions.stop(List(id)).unit),
      SessionsApi.retry.secured(console.retry),
      SessionsApi.compact.secured(compact),
      SessionsApi.read.secured(console.markRead),
      SessionsApi.delete.secured(console.delete),
      SessionsApi.answer.secured(answer),
      SessionsApi.upload.secured(u => files.upload(u.name, u.mediaType, Files.Content.Bytes(Chunk.fromArray(u.bytes))).map(Timeline.file)),
      SessionsApi.download.secured((id, range) => download(id, range)),
      SessionsApi.blob.secured((sha, range) => blob(sha, range)),
      SessionsApi.usage.secured(r => console.usage(r.from, r.to))
    )

