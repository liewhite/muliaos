package muliao.workspace

import muliao.platform.AppError
import muliao.sessions.{Files, RunContext}
import muliao.sessions.store.UploadRow
import zio.*

import java.nio.file.Files as JFiles
import scala.util.Using

/** 把 agent 工作目录里的文件存成附件：按它的读权限找到文件、按文件头和名字定类型，由附件库边读边存（多大以内只由附件库定）。
  * share_file 与 issue 评论带文件共用。
  */
final case class Attach(access: FileAccess, files: Files):
  /** `raw`：相对路径按本次运行的工作目录解析。 */
  def apply(ctx: RunContext, raw: String): IO[AppError, UploadRow] =
    val path = FileAccess.resolve(ctx.workspace, raw)
    val name = Option(path.getFileName).map(_.toString).getOrElse(raw)
    for
      real <- access.file(ctx.agent, path)
      head <- ZIO
                .attemptBlocking(Using.resource(JFiles.newInputStream(real))(_.readNBytes(Attach.HeadBytes)))
                .mapError(e => AppError.internal(s"读 $path 失败：${e.getMessage}", e))
      row <- files.upload(name, FileContent.mediaTypeOf(name, head), Files.Content.File(real))
    yield row

object Attach:
  /** 认类型只看文件头（`Media.sniff` 最多看前 12 字节）。 */
  private val HeadBytes = 64
