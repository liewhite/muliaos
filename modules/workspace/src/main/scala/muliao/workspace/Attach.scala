package muliao.workspace

import muliao.platform.AppError
import muliao.sessions.{Files, RunContext}
import muliao.sessions.store.UploadRow
import zio.*

/** 把 agent 工作目录里的文件存成附件：按它的读权限取字节、按内容定类型、存进附件库。share_file 与 issue 评论带文件共用。 */
final case class Attach(access: FileAccess, files: Files):
  /** `raw`：相对路径按本次运行的工作目录解析。 */
  def apply(ctx: RunContext, raw: String): IO[AppError, UploadRow] =
    val path = FileAccess.resolve(ctx.workspace, raw)
    for
      bytes <- access.bytes(ctx.agent, path)
      name   = Option(path.getFileName).map(_.toString).getOrElse(raw)
      row   <- files.upload(name, FileContent.mediaTypeOf(name, bytes), Chunk.fromArray(bytes))
    yield row
