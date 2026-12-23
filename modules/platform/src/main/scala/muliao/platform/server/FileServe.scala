package muliao.platform.server

import muliao.contract.{FileOut, Media, MediaKind}
import muliao.platform.AppError
import sttp.model.StatusCode
import zio.*

import java.io.RandomAccessFile
import java.net.URLEncoder
import java.nio.charset.StandardCharsets
import java.nio.file.{Files, NoSuchFileException, Path}

/** 把磁盘上的一个文件作为下载回应：能直接展示的（[[Media]]）给真实类型并内联，其余一律下载；带单段 `Range` 时只读那一段回 206。 */
object FileServe:
  /** 读开头几个字节（认文件头用）。 */
  def head(path: Path, n: Int): IO[AppError, Array[Byte]] =
    attempt(path)(scala.util.Using.resource(Files.newInputStream(path))(_.readNBytes(n)))

  /** 不带结尾的 Range（`bytes=N-`，Chrome 播放、拖进度都这么发）一次最多给多少：浏览器拿到短的 206 会接着要下一段，免得每拖一次就把剩下整份读进内存。 */
  val OpenEndedChunk: Long = 8L * 1024 * 1024

  /** 回应里的一段：[起, 止]（含两端）与文件总长。 */
  final case class Part(start: Long, end: Long, total: Long)

  def respond(path: Path, name: String, media: Option[Media], range: Option[String]): IO[AppError, FileOut] =
    attempt(path) {
      scala.util.Using.resource(RandomAccessFile(path.toFile, "r")) { f =>
        val size  = f.length
        val part  = span(range, size)
        val (start, end) = part.fold((0L, size - 1))(p => (p.start, p.end))
        val bytes = new Array[Byte]((end - start + 1).toInt)
        f.seek(start)
        f.readFully(bytes)
        reply(name, media, part, bytes)
      }
    }

  /** 能直接展示的给真实类型并内联，其余一律 `application/octet-stream` 下载；一律在沙箱里打开（`CSP: sandbox`，不在本站跑脚本），
    * PDF 除外：Safari 把 PDF 当插件显示，沙箱会挡掉插件（Chrome 实测不受影响）；PDF 里的脚本由浏览器自己的查看器隔离。
    */
  private def reply(name: String, media: Option[Media], part: Option[Part], bytes: Array[Byte]): FileOut =
    val encoded  = URLEncoder.encode(name, StandardCharsets.UTF_8).replace("+", "%20")
    val status   = part.fold(StatusCode.Ok)(_ => StatusCode.PartialContent)
    val range    = part.map(p => s"bytes ${p.start}-${p.end}/${p.total}")
    media match
      case Some(m) => FileOut(status, m.mediaType, s"inline; filename*=UTF-8''$encoded", range, Option.unless(m.kind == MediaKind.Pdf)("sandbox"), bytes)
      case None    => FileOut(status, "application/octet-stream", s"attachment; filename*=UTF-8''$encoded", range, Some("sandbox"), bytes)

  private val Spec = """(?i)\s*bytes\s*=\s*(\d*)\s*-\s*(\d*)\s*""".r

  /** 单段 `bytes=a-b`、`bytes=a-`、`bytes=-n` 落在文件里的 [起, 止]（含两端；`bytes=a-` 最多 [[OpenEndedChunk]]）；
    * 多段、写错、越界的返回空，按整份回（RFC 9110 允许忽略 Range）。
    */
  def span(range: Option[String], size: Long): Option[Part] =
    range.flatMap {
      case Spec("", b) => b.toLongOption.filter(n => n > 0 && size > 0).map(n => ((size - n).max(0L), size - 1))
      case Spec(a, "") => a.toLongOption.filter(_ < size).map(s => (s, (s + OpenEndedChunk - 1).min(size - 1)))
      case Spec(a, b)  => for s <- a.toLongOption; e <- b.toLongOption if s <= e && s < size yield (s, e.min(size - 1))
      case _           => None
    }.map((s, e) => Part(s, e, size))

  private def attempt[A](path: Path)(f: => A): IO[AppError, A] =
    ZIO.attemptBlocking(f).mapError {
      case _: NoSuchFileException => AppError.notFound(s"文件不存在：${path.getFileName}")
      case e                      => AppError.internal(s"读文件失败：${e.getMessage}", e)
    }
