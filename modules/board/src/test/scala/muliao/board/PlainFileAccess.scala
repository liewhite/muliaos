package muliao.board

import muliao.contract.{AgentId, RunId}
import muliao.platform.AppError
import muliao.workspace.{FileAccess, FileContent, FileWrite, WriteMode}
import zio.*

import java.nio.file.{Files, Path}

/** 看板测试里的文件读取：不查权限（按 agent 权限检查是工作区领域的事，在它的测试里测）。只用到找文件。 */
object PlainFileAccess extends FileAccess:
  def load(agent: AgentId, run: Option[RunId], path: Path): IO[AppError, FileContent] = ZIO.dieMessage("看板测试不读文本")
  def file(agent: AgentId, path: Path): IO[AppError, Path] =
    if Files.isRegularFile(path) then ZIO.succeed(path) else ZIO.fail(AppError.invalid(s"$path 不存在"))
  def store(agent: AgentId, run: RunId, files: List[FileWrite], mode: WriteMode): IO[AppError, List[String]] = ZIO.dieMessage("看板测试不写文件")
