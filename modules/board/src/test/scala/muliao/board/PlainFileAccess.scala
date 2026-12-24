package muliao.board

import muliao.contract.{AgentId, RunId}
import muliao.platform.AppError
import muliao.workspace.{FileAccess, FileContent, FileWrite, WriteMode}
import zio.*

import java.nio.file.{Files, Path}

/** 看板测试里的文件读取：直接读（按 agent 权限检查是工作区领域的事，在它的测试里测）。只用到取字节。 */
object PlainFileAccess extends FileAccess:
  def load(agent: AgentId, run: Option[RunId], path: Path): IO[AppError, FileContent] = ZIO.dieMessage("看板测试不读文本")
  def bytes(agent: AgentId, path: Path): IO[AppError, Array[Byte]] =
    ZIO.attemptBlocking(Files.readAllBytes(path)).mapError(e => AppError.notFound(s"读不了 $path：${e.getMessage}"))
  def store(agent: AgentId, run: RunId, files: List[FileWrite], mode: WriteMode): IO[AppError, List[String]] = ZIO.dieMessage("看板测试不写文件")
